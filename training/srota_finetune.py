"""Fine-tune Srota so that it writes romanised Hinglish itself: a LoRA on the decoder, with the audio encoder frozen.

Steps, each its own subcommand:
  commands write what the TTS should say (srota_tts.py speaks it, in its own environment)
  data     download the public sources where the run happens, romanise the targets, drop what matches a test set
  train    train; stops cleanly on a STOP file in the run folder, Ctrl-C or --max-minutes, and the same command resumes
           from the newest checkpoint
  score    decode the test sets with Srota as published and with the best adapter, and compare with the bars
  package  write what a Kaggle run needs to upload

docs/training.md has the commands. torch, transformers, peft and qwen-asr are imported only inside the steps that use
them, so the tests run on the standard library.
"""

import argparse
import json
import math
import shutil
import signal
import sys
import tarfile
import time
import tomllib
import types
from pathlib import Path

import router_lora as rl
import srota_data as sd

ROOT = Path(__file__).resolve().parent.parent
CONFIG = ROOT / "training" / "srota_finetune.toml"
LEXICON = ROOT / "evals" / "lexicon.tsv"
OVERRIDES = ROOT / "training" / "romanise_overrides.tsv"
KERNEL_SCRIPT = ROOT / "training" / "srota_kaggle_kernel.py"
PACKAGE = ("training", "skills", "evals/lexicon.tsv", "evals/router/generator.toml", "evals/router/commands.lock.json")
TARGET_PREFIX = "language None<asr_text>"
STOPPED = rl.STOPPED
MAX_OOM = 20  # batches that may be skipped for lack of memory before the run stops
BARS = {"hiacc_wer": 0.14, "latin_share": 0.98, "commands_wer": 0.10, "svarah_over_published": 0.005}
TOKEN_FILE = Path.home() / ".cache" / "huggingface" / "read_token"
SHORT_WORDS = 4  # a command this short is also reported alone


class FineTuneError(Exception):
    """The run cannot go on, and why."""


# --- Plain logic -----------------------------------------------------------------------------------------------


def expand_rows(rows, mix):
    """The rows of one epoch, with the repeats of the mix."""
    return [row for row in rows for _ in range(sd.repeats_of(row, mix))]


class Schedule:
    """Which rows micro-step `step` uses. Depends only on the seed, so a resumed run continues where it stopped."""

    def __init__(self, seconds, batch, seed):
        self.seconds, self.batch, self.seed = seconds, batch, seed
        self.per_epoch = math.ceil(len(seconds) / batch)
        self.cached = (None, None)

    def at(self, step):
        epoch, index = divmod(step, self.per_epoch)
        if self.cached[0] != epoch:
            self.cached = (epoch, sd.batches_of_epoch(self.seconds, self.batch, self.seed, epoch))
        return self.cached[1][index]


def total_steps(per_epoch, epochs, max_steps=0):
    steps = per_epoch * epochs
    return min(steps, max_steps) if max_steps else steps


def target_of(row):
    return TARGET_PREFIX + row["text"]


def spoken_text(decoded):
    """What the model said: the text after the language tag."""
    return decoded.rsplit("<asr_text>", 1)[-1].strip()


def label_positions(attention, target_lengths):
    """For each right-padded row, the slice of its last tokens that are the target."""
    spans = []
    for used, target in zip(attention, target_lengths):
        if target >= used:
            raise FineTuneError("a target fills its whole row, so the prompt was lost")
        spans.append((used - target, used))
    return spans


def judge(scores):
    """Compares what the kernel can measure with the bars. A bar it cannot measure stays open."""
    tuned = scores.get("tuned", {})
    held_out = tuned.get("hiacc_held_out")
    if not held_out:
        return {}
    bars = {
        "hiacc_held_out_wer_at_most_14_percent": held_out["wer"] <= BARS["hiacc_wer"],
        "latin_share_at_least_98_percent_on_hiacc": tuned["hiacc_all"]["latin_share"] >= BARS["latin_share"],
    }
    still_open = ["contact-name recall with the alias prompt", "final-transcript block on the laptop"]
    commands = tuned.get("commands_all")
    if commands:
        bars["commands_wer_at_most_10_percent"] = commands["wer"] <= BARS["commands_wer"]
        bars["commands_latin_share_at_least_98_percent"] = commands["latin_share"] >= BARS["latin_share"]
    else:
        still_open.insert(0, "synthetic commands WER and Latin share")
    svarah, published = tuned.get("svarah_all"), scores.get("published", {}).get("svarah_all")
    if svarah and published:
        bars["svarah_wer_within_half_a_point_of_published"] = svarah["wer"] <= published["wer"] + BARS["svarah_over_published"]
    else:
        still_open.insert(0, "Svarah WER against Srota as published")
    return bars | {"open": still_open}


# --- The model -------------------------------------------------------------------------------------------------


def load_base(config, profile_cfg, base_dir):
    """Srota and its processor. The forced aligner, which qwen-asr imports at the top, is not used, so its Japanese
    tokeniser need not be installed."""
    import torch

    sys.modules.setdefault("nagisa", types.ModuleType("nagisa"))
    from qwen_asr.core.transformers_backend import Qwen3ASRForConditionalGeneration, Qwen3ASRProcessor

    on_gpu = profile_cfg["device"] == "cuda"
    if on_gpu and not torch.cuda.is_available():
        raise FineTuneError("this profile needs a GPU and torch sees none")
    dtype = torch.bfloat16
    if on_gpu and torch.cuda.get_device_capability(0)[0] < 8:
        dtype = torch.float16  # a T4 has no native bf16
    model = Qwen3ASRForConditionalGeneration.from_pretrained(base_dir, dtype=dtype, attn_implementation="sdpa")
    model.to(profile_cfg["device"])
    processor = Qwen3ASRProcessor.from_pretrained(base_dir)
    return model, processor, dtype


def add_adapter(config, thinker, adapter=None, trainable=True):
    """The LoRA on the decoder's attention. peft changes the layers in place, so the outer model's generate uses it."""
    from peft import LoraConfig, PeftModel, get_peft_model

    for parameter in thinker.parameters():
        parameter.requires_grad_(False)
    if adapter:
        return PeftModel.from_pretrained(thinker, adapter, is_trainable=trainable)
    lora = config["lora"]
    return get_peft_model(
        thinker, LoraConfig(r=lora["r"], lora_alpha=lora["alpha"], lora_dropout=lora["dropout"], target_modules=lora["targets"])
    )


def prefix_text(processor, prompt):
    messages = [
        {"role": "system", "content": prompt or ""},
        {"role": "user", "content": [{"type": "audio", "audio": None}]},
    ]
    return processor.apply_chat_template([messages], add_generation_prompt=True, tokenize=False)[0]


def read_clip(work, row):
    import soundfile

    return soundfile.read(Path(work) / row["audio"], dtype="float32")[0]


def to_device(inputs, device, dtype):
    inputs = inputs.to(device)
    inputs["input_features"] = inputs["input_features"].to(dtype)
    return inputs


def collate(torch, processor, rows, wavs, device, dtype):
    """Right-padded inputs. Only the target and the end token are scored."""
    tokenizer = processor.tokenizer
    eos = tokenizer.eos_token
    targets = [target_of(row) + eos for row in rows]
    texts = [prefix_text(processor, row.get("prompt", "")) + target for row, target in zip(rows, targets)]
    inputs = processor(text=texts, audio=wavs, return_tensors="pt", padding=True, padding_side="right", truncation=False)
    lengths = [len(tokenizer(target, add_special_tokens=False)["input_ids"]) for target in targets]
    labels = torch.full_like(inputs["input_ids"], -100)
    for i, (start, end) in enumerate(label_positions(inputs["attention_mask"].sum(1).tolist(), lengths)):
        labels[i, start:end] = inputs["input_ids"][i, start:end]
    inputs["labels"] = labels
    return to_device(inputs, device, dtype)


class Prefetch:
    """Reads the next batches' audio on a thread, so the GPU does not wait for the disk."""

    def __init__(self, work, schedule, rows, start, end, ahead=8):
        import concurrent.futures

        self.work, self.schedule, self.rows, self.end, self.ahead = work, schedule, rows, end, ahead
        self.pool = concurrent.futures.ThreadPoolExecutor(2)
        self.pending = {}
        self.top = start

    def _read(self, step):
        picked = [self.rows[i] for i in self.schedule.at(step)]
        return picked, [read_clip(self.work, row) for row in picked]

    def get(self, step):
        while self.top < min(step + self.ahead, self.end):
            self.pending[self.top] = self.pool.submit(self._read, self.top)
            self.top += 1
        return self.pending.pop(step).result()

    def close(self):
        self.pool.shutdown(wait=False, cancel_futures=True)


def dev_loss(torch, model, processor, rows, work, batch, device, dtype):
    """The mean loss over the dev clips, by length, with the adapter's dropout off."""
    model.eval()
    ordered = sorted(rows, key=lambda row: row["seconds"])
    total, count = 0.0, 0
    with torch.inference_mode(), torch.autocast(device.type, dtype=dtype):
        for start in range(0, len(ordered), batch):
            part = ordered[start : start + batch]
            inputs = collate(torch, processor, part, [read_clip(work, row) for row in part], device, dtype)
            total += model(**inputs).loss.item() * len(part)
            count += len(part)
    model.train()
    return total / max(1, count)


def save_best(run_dir, model, step, loss):
    temporary = Path(run_dir) / "best-partial"
    shutil.rmtree(temporary, ignore_errors=True)
    model.save_pretrained(temporary)
    (temporary / "dev.json").write_text(json.dumps({"step": step, "dev_loss": loss}), encoding="utf-8")
    shutil.rmtree(Path(run_dir) / "best-adapter", ignore_errors=True)
    temporary.rename(Path(run_dir) / "best-adapter")


def best_loss(run_dir):
    path = Path(run_dir) / "best-adapter" / "dev.json"
    return json.loads(path.read_text(encoding="utf-8"))["dev_loss"] if path.is_file() else math.inf


def preflight(torch, model, processor, rows, work, batch, device, dtype):
    """One step on the longest clips, so a run that cannot fit stops now, not hours in."""
    longest = sorted(rows, key=lambda row: row["seconds"])[-batch:]
    inputs = collate(torch, processor, longest, [read_clip(work, row) for row in longest], device, dtype)
    with torch.autocast(device.type, dtype=dtype):
        loss = model(**inputs).loss
    loss.backward()
    model.zero_grad(set_to_none=True)
    peak = round(torch.cuda.max_memory_reserved() / 2**20) if torch.cuda.is_available() else 0
    print(f"longest batch of {longest[-1]['seconds']} s: loss {loss.item():.3f}, peak memory {peak} MiB", flush=True)


def settings_of(config, profile):
    return {name: config[name] for name in ("lora", "mix", "train")} | rl.update_shape(config["profile"][profile])


def train(config, profile, run_dir, base_dir, work, max_minutes=0, max_steps=0):
    """Trains until the steps are done or a stop is asked for. Returns whether it finished."""
    import torch
    from transformers import set_seed

    run_dir = Path(run_dir)
    profile_cfg = config["profile"][profile]
    train_cfg = config["train"]
    train_path = run_dir / "train.jsonl"
    rows = sd.read_jsonl(train_path)
    if profile_cfg.get("rows"):
        rows = rows[:: max(1, len(rows) // profile_cfg["rows"])][: profile_cfg["rows"]]  # some of every source
    rows = expand_rows(rows, config["mix"])
    dev = sd.read_jsonl(run_dir / "dev.jsonl")[: profile_cfg["dev_rows"]]
    finger = rl.fingerprint(settings_of(config, profile), rl.sha256_file(train_path), "", config["base"]["revision"])
    set_seed(train_cfg["seed"])

    checkpoint = rl.latest_checkpoint(run_dir)
    state = {"step": 0, "fingerprint": finger}
    if checkpoint:
        state = json.loads((checkpoint / "state.json").read_text(encoding="utf-8"))
        rl.check_resume(state, finger)
    outer, processor, dtype = load_base(config, profile_cfg, base_dir)
    device = next(outer.parameters()).device
    model = add_adapter(config, outer.thinker, checkpoint / "adapter" if checkpoint else None)
    model.train()
    trainable = [p for p in model.parameters() if p.requires_grad]
    print(f"{sum(p.numel() for p in trainable):,} trainable parameters, {len(rows):,} rows per epoch", flush=True)
    optimizer = torch.optim.AdamW(trainable, lr=train_cfg["lr"], weight_decay=0.0)
    scaler = torch.amp.GradScaler(device.type, enabled=dtype == torch.float16)
    if checkpoint:
        optimizer.load_state_dict(torch.load(checkpoint / "optimizer.pt", map_location=device))
        scaler.load_state_dict(torch.load(checkpoint / "scaler.pt"))

    batch, accumulate = profile_cfg["batch"], profile_cfg["accumulate"]
    schedule = Schedule([row["seconds"] for row in rows], batch, train_cfg["seed"])
    steps = total_steps(schedule.per_epoch, train_cfg["epochs"], profile_cfg.get("max_steps", 0))
    updates = steps // accumulate
    end = min(steps, max_steps) if max_steps else steps
    preflight(torch, model, processor, rows, work, batch, device, dtype)

    interrupted = []
    previous = signal.signal(signal.SIGINT, lambda *_: interrupted.append(True))
    log = (run_dir / "metrics.jsonl").open("a", encoding="utf-8")
    started = time.monotonic()
    state["step"] = step = rl.step_here(state, batch, accumulate)
    losses, out_of_memory = [], 0
    prefetch = Prefetch(work, schedule, rows, step, end)
    try:
        while step < end and not rl.should_stop(run_dir, started, max_minutes, interrupted):
            picked, wavs = prefetch.get(step)
            try:
                inputs = collate(torch, processor, picked, wavs, device, dtype)
                with torch.autocast(device.type, dtype=dtype):
                    loss = model(**inputs).loss
                scaler.scale(loss / accumulate).backward()
                losses.append(loss.item())
                if not math.isfinite(losses[-1]):
                    raise FineTuneError(f"the loss is {losses[-1]} at step {step}")
            except torch.cuda.OutOfMemoryError:
                out_of_memory += 1
                print(f"out of memory at step {step}, batch skipped ({out_of_memory})", flush=True)
                if out_of_memory > MAX_OOM:
                    raise
                del inputs
                optimizer.zero_grad(set_to_none=True)
                torch.cuda.empty_cache()
            step += 1
            if step % accumulate == 0:
                update = step // accumulate - 1
                for group in optimizer.param_groups:
                    group["lr"] = rl.learning_rate(update, updates, train_cfg["warmup_updates"], train_cfg["lr"])
                scaler.unscale_(optimizer)
                torch.nn.utils.clip_grad_norm_(trainable, train_cfg["clip"])
                scaler.step(optimizer)
                scaler.update()
                optimizer.zero_grad(set_to_none=True)
            if step % profile_cfg["log_every"] == 0 or step == steps:
                rl.write_metrics(torch, log, step, steps, losses, started, state["step"], 0.0)
                losses = []
            if step % profile_cfg["dev_every"] == 0 or step == steps:
                loss_now = dev_loss(torch, model, processor, dev, work, profile_cfg["score_batch"], device, dtype)
                log.write(json.dumps({"step": step, "dev_loss": loss_now}) + "\n")
                log.flush()
                print(f"step {step}: dev loss {loss_now:.4f}", flush=True)
                if loss_now < best_loss(run_dir):
                    save_best(run_dir, model, step, loss_now)
            if step % profile_cfg["checkpoint_every"] == 0:
                rl.save_checkpoint(torch, run_dir, step, batch, finger, model, optimizer, scaler)
    finally:
        prefetch.close()
        signal.signal(signal.SIGINT, previous)
        log.close()
    rl.save_checkpoint(torch, run_dir, step, batch, finger, model, optimizer, scaler)
    model.save_pretrained(run_dir / "adapter")
    return step >= steps


# --- Scoring ---------------------------------------------------------------------------------------------------


def transcribe(torch, outer, processor, rows, work, batch, max_new_tokens, device, dtype):
    """What the model writes for each row, in order, with no names in its prompt."""
    outer.eval()
    order = sorted(range(len(rows)), key=lambda i: rows[i]["seconds"])
    found = [""] * len(rows)
    prefix = prefix_text(processor, "")
    with torch.inference_mode(), torch.autocast(device.type, dtype=dtype):
        for start in range(0, len(order), batch):
            part = order[start : start + batch]
            wavs = [read_clip(work, rows[i]) for i in part]
            inputs = processor(text=[prefix] * len(part), audio=wavs, return_tensors="pt", padding=True)
            inputs = to_device(inputs, device, dtype)
            output = outer.generate(**inputs, max_new_tokens=max_new_tokens, do_sample=False)
            sequences = getattr(output, "sequences", output)[:, inputs["input_ids"].shape[1] :]
            decoded = processor.batch_decode(sequences, skip_special_tokens=True, clean_up_tokenization_spaces=False)
            for i, text in zip(part, decoded):
                found[i] = spoken_text(text)
    return found


def score_sets(rows_by_set, hypotheses_by_set, romaniser, overrides, table, lexicon):
    """Rates per test group. The romaniser fills in the Devanagari words the model wrote that no reference had."""
    all_hypotheses = [text for texts in hypotheses_by_set.values() for text in texts]
    table.update(sd.romanise_all([t for t in all_hypotheses if sd.devanagari_words(t)], romaniser, overrides))
    report = {}
    for name, rows in rows_by_set.items():
        if name not in hypotheses_by_set:
            continue
        tallies = {name + "_all": sd.Tally()}
        for row, raw in zip(rows, hypotheses_by_set[name]):
            hypothesis = sd.romanise_text(raw, table)
            groups = [name + "_all"]
            if name == "hiacc" and row["held_out"]:
                groups.append("hiacc_held_out")
            if name == "commands":
                groups += [f"commands_{row['lang']}", f"commands_form_{row['form']}"]
                if len(row["text"].split()) <= SHORT_WORDS:
                    groups.append("commands_short")
            for group in groups:
                tallies.setdefault(group, sd.Tally()).add(row["text"], hypothesis, raw, lexicon)
        report.update({key: tally.report() for key, tally in tallies.items()})
    return report


def thin(rows, count):
    """About `count` rows spread over the list, so a set in recording order keeps its speakers."""
    return rows[:: max(1, len(rows) // count)] if count else rows


def score(config, profile, run_dir, base_dir, work, max_minutes=0):
    """Scores Srota as published once, then the best adapter, into scores.json. The sets run in order of what the bars
    need; with `max_minutes` a pass that has used its share of the time leaves the remaining sets out, and says so."""
    import torch

    run_dir = Path(run_dir)
    profile_cfg = config["profile"][profile]
    sets = {}
    for name in ("hiacc", "commands", "svarah", "openslr"):
        if (run_dir / f"test_{name}.jsonl").is_file():
            sets[name] = sd.read_jsonl(run_dir / f"test_{name}.jsonl")
    if profile_cfg.get("score_rows"):
        sets = {name: rows if name == "commands" else rows[: profile_cfg["score_rows"]] for name, rows in sets.items()}
    sets["openslr"] = thin(sets["openslr"], profile_cfg.get("openslr_score_rows", 0))
    adapter = next((p for p in (run_dir / "best-adapter", run_dir / "adapter") if p.is_dir()), None)
    if adapter is None:
        raise FineTuneError("there is no adapter to score")
    path = run_dir / "scores.json"
    scores = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}

    outer, processor, dtype = load_base(config, profile_cfg, base_dir)
    device = next(outer.parameters()).device
    lexicon, overrides = sd.read_table(LEXICON), sd.read_table(OVERRIDES)
    table = json.loads((run_dir / "romanised_words.json").read_text(encoding="utf-8"))
    romaniser = sd.fetch_romaniser(config, Path(work), profile_cfg["device"])
    decode = lambda rows: transcribe(
        torch, outer, processor, rows, work, profile_cfg["score_batch"], config["train"]["max_new_tokens"], device, dtype
    )

    started = time.monotonic()

    def run(label, deadline_minutes):
        hypotheses = {}
        for name, rows in sets.items():
            if deadline_minutes and (time.monotonic() - started) / 60 > deadline_minutes:
                scores.setdefault("left_out_for_time", []).append(f"{label}/{name}")
                print(f"{label}: {name} is left out, the time is up", flush=True)
                continue
            hypotheses[name] = decode(rows)
        sd.write_jsonl(
            run_dir / f"hypotheses_{label}.jsonl",
            [{"id": r["id"], "reference": r["text"], "hypothesis": h} for n, texts in hypotheses.items() for r, h in zip(sets[n], texts)],
        )
        scores[label] = score_sets(sets, hypotheses, romaniser, overrides, table, lexicon)

    if "published" not in scores:
        run("published", max_minutes / 2)
    add_adapter(config, outer.thinker, adapter, trainable=False)
    run("tuned", max_minutes)
    scores["adapter"] = adapter.name
    scores["bars"] = judge(scores)
    path.write_text(json.dumps(scores, indent=1), encoding="utf-8")
    print(json.dumps(scores, indent=1), flush=True)
    return scores


# --- Packaging -------------------------------------------------------------------------------------------------


def package_files(root=ROOT):
    files = []
    for entry in PACKAGE:
        path = Path(root) / entry
        for item in sorted(path.rglob("*")) if path.is_dir() else [path]:
            relative = item.relative_to(root).as_posix()
            if item.is_file() and "__pycache__" not in relative and not relative.startswith("training/data/"):
                files.append(relative)
    return files


def kernel_metadata(owner, slug, kernel, resume):
    """A private script kernel on the free T4. A resumed run reads its own last output."""
    identity = f"{owner}/{slug}-{kernel}"
    return {
        "id": identity,
        "title": f"{slug} {kernel}",
        "code_file": "srota_kaggle_kernel.py",
        "language": "python",
        "kernel_type": "script",
        "is_private": True,
        "enable_gpu": True,
        "enable_internet": True,
        "machine_shape": "NvidiaTeslaT4",
        "dataset_sources": [f"{owner}/{slug}"],
        "kernel_sources": [identity] if resume else [],
    }


def package(out_dir, owner, slug, resume=False, root=ROOT, token_file=None):
    """A private dataset of these tools, a smoke kernel and the run kernel. The token goes beside the archive in the
    private dataset only, never in the archive, a kernel's source or the repository."""
    out_dir = Path(out_dir)
    dataset = out_dir / "dataset"
    dataset.mkdir(parents=True, exist_ok=True)
    with tarfile.open(dataset / "cay-training.tgz", "w:gz") as tar:
        for relative in package_files(root):
            tar.add(Path(root) / relative, arcname=relative)
    if token_file:
        shutil.copyfile(token_file, dataset / "hf_token")
    (dataset / "dataset-metadata.json").write_text(
        json.dumps({"title": slug, "id": f"{owner}/{slug}", "licenses": [{"name": "other"}]}, indent=1), encoding="utf-8"
    )
    script = (Path(root) / "training" / KERNEL_SCRIPT.name).read_text(encoding="utf-8")
    for kernel, profile in (("smoke", "smoke"), ("run", "kaggle")):
        folder = out_dir / f"kernel-{kernel}"
        folder.mkdir(parents=True, exist_ok=True)
        marker = 'PROFILE = "kaggle"'
        if marker not in script:
            raise FineTuneError("the kernel script has lost its profile line")
        (folder / KERNEL_SCRIPT.name).write_text(script.replace(marker, f'PROFILE = "{profile}"'), encoding="utf-8")
        metadata = kernel_metadata(owner, slug, kernel, resume and kernel == "run")
        (folder / "kernel-metadata.json").write_text(json.dumps(metadata, indent=1), encoding="utf-8")
    return dataset


# --- Command line ----------------------------------------------------------------------------------------------


def load_config(path=CONFIG):
    with Path(path).open("rb") as f:
        return tomllib.load(f)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("step", choices=("commands", "data", "train", "score", "package"))
    parser.add_argument("--profile", default="kaggle", help="a [profile.*] of training/srota_finetune.toml")
    parser.add_argument("--run", type=Path, help="the run's folder: lists, checkpoints and scores; the same folder resumes")
    parser.add_argument("--work", type=Path, help="a scratch folder for the audio, never kept")
    parser.add_argument("--base", type=Path, help="the base model's folder (filled from the pinned URLs if empty)")
    parser.add_argument("--max-minutes", type=float, default=0, help="train: stop and checkpoint after this long; score: leave sets out")
    parser.add_argument("--max-steps", type=int, default=0, help="train: stop and checkpoint at this step")
    parser.add_argument("--out", type=Path, help="package: the folder to write")
    parser.add_argument("--owner", help="package: the Kaggle user name")
    parser.add_argument("--slug", default="cay-srota-finetune", help="package: the dataset's name")
    parser.add_argument("--resume", action="store_true", help="package: the run kernel reads its own last output")
    args = parser.parse_args(argv)
    config = load_config()
    try:
        if args.step == "package":
            package(args.out, args.owner, args.slug, args.resume, token_file=TOKEN_FILE)
        elif args.step == "commands":
            device = config["profile"][args.profile]["device"]
            requests = sd.make_requests(config, args.profile, args.run, args.work, device, LEXICON, OVERRIDES)
            print(f"{len(requests)} commands to speak", flush=True)
        elif args.step == "data":
            device = config["profile"][args.profile]["device"]
            report = sd.prepare(config, args.profile, args.run, args.work, device, LEXICON, OVERRIDES)
            print(json.dumps(report, indent=1), flush=True)
        elif args.step == "train":
            rl.fetch_base(config, args.base)
            finished = train(config, args.profile, args.run, args.base, args.work, args.max_minutes, args.max_steps)
            if not finished:
                return STOPPED
        elif args.step == "score":
            rl.fetch_base(config, args.base)
            score(config, args.profile, args.run, args.base, args.work, args.max_minutes)
    except (FineTuneError, rl.LoraError, sd.DataError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
