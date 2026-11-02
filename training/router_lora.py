"""Train the router's LoRA on the synthetic train split, merge it, convert it to GGUF and quantise it.

Steps, each its own subcommand, `all` runs them in order:
  data    regenerate the splits, check them against evals/router/commands.lock.json, keep only train.jsonl
  train   train the LoRA; stops cleanly on Ctrl-C, a STOP file in the run folder or --max-minutes, and the
          same command resumes from the newest checkpoint
  merge   merge the adapter into the bf16 base model
  gguf    convert with the pinned llama.cpp build's converter and quantise to Q4_K_M with its llama-quantize
  record  write the run's hashes, data lock and metrics to evals/router/lora.lock.json
package writes what a Kaggle run needs to upload. docs/training.md has the exact commands.

The router's prefix is the same for every row, so it is read once under no_grad, its KV cache is kept and reused by
every step, and only the suffix and the line carry gradients. A step therefore costs about 80 tokens, not 2,400. The
cache is rebuilt every `refresh_every` steps, as the adapter's weights move. A check at the start of a run compares the
cached forward pass with a full one and stops the run if they disagree.

Only torch, transformers and peft need installing (training/requirements-lora.txt), and they are imported only inside
the steps that use them, so the tests run on the standard library.
"""

import argparse
import contextlib
import hashlib
import json
import math
import os
import random
import shutil
import signal
import subprocess
import sys
import tarfile
import time
import tomllib
import urllib.request
from pathlib import Path

import gen_commands

ROOT = Path(__file__).resolve().parent.parent
CONFIG = ROOT / "training" / "router_lora.toml"
PREFIX = ROOT / "evals" / "router" / "prefix.txt"
COMMANDS_LOCK = ROOT / "evals" / "router" / "commands.lock.json"
LORA_LOCK = ROOT / "evals" / "router" / "lora.lock.json"
KERNEL_SCRIPT = ROOT / "training" / "kaggle_kernel.py"
# What a remote run needs from the repository: the generator's inputs, the prefix and these tools.
PACKAGE = ("skills", "training", "evals/lexicon.tsv", "evals/router")
STOPPED = 3  # the exit code of a train step that stopped early and can resume
CACHE_TOLERANCE = 0.5  # mean negative log-likelihood of a line, cached pass against full pass


class LoraError(Exception):
    """Input the pipeline must not go on with: other data than the lock names, a changed run, a bad file."""


# --- The prompt (crates/cay-core/src/prompt.rs builds the same bytes) ------------------------------------------


def suffix(words, elements):
    """What one router call adds after the prefix. evals/router/suffix_cases.json holds both sides to the same bytes."""
    out = f"context: app=- window=- list={len(elements)} | "
    if elements:
        out += "elements: " + "; ".join(f"{e['id']} {e['role']} {e['name']}" for e in elements) + " | "
    return out + "transcript: " + " ".join(f"{i}:{w}" for i, w in enumerate(words, 1))


def head_text(prefix):
    """The part of the chat template every row shares: `llama-server -rea off` renders this first."""
    return f"<|im_start|>system\n{prefix}<|im_end|>\n<|im_start|>user\n"


def rest_text(row):
    """The row's own prompt, up to where the model starts writing. The empty think block is `-rea off`'s."""
    return f"{suffix(row['words'], row['elements'])}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"


def target_text(row):
    return f"{row['expected_line']}<|im_end|>"


# --- Data ------------------------------------------------------------------------------------------------------


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as f:
        while chunk := f.read(1 << 20):
            digest.update(chunk)
    return digest.hexdigest()


EXTRA_TEMPLATES = Path(__file__).with_name("templates_extra.toml")


def generate_train(out_dir, lock_path=COMMANDS_LOCK):
    """Regenerates the splits, stops if they are not what the lock records, and keeps only train.jsonl.

    dev and test are deleted before anything else runs, so training cannot reach them.
    """
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    fresh_lock = out_dir / "commands.lock.json"
    if gen_commands.main(["--out", str(out_dir), "--lock", str(fresh_lock)]):
        raise LoraError("the generator failed")
    if json.loads(fresh_lock.read_text(encoding="utf-8")) != json.loads(Path(lock_path).read_text(encoding="utf-8")):
        raise LoraError("the generated data differs from the committed lock")
    inputs = gen_commands.load_inputs()
    extra = tomllib.loads(EXTRA_TEMPLATES.read_text(encoding="utf-8"))
    for name in ("templates_extra2.toml", "templates_extra3.toml"):
        more = tomllib.loads(EXTRA_TEMPLATES.with_name(name).read_text(encoding="utf-8"))
        extra.setdefault("pools", {}).update(more.get("pools", {}))
        for skill, by_lang in more["templates"].items():
            for lang, entries in by_lang.items():
                extra["templates"].setdefault(skill, {}).setdefault(lang, []).extend(entries)
    rows = gen_commands.generate_extra(inputs, 2 * inputs.settings.rows["train"], extra)
    (out_dir / "extra.jsonl").write_bytes(gen_commands.serialise(rows))
    for split in ("dev", "test"):
        (out_dir / f"{split}.jsonl").unlink()
    return out_dir / "train.jsonl"


def load_train(path, lock_path=COMMANDS_LOCK):
    """The train rows, if the file is the one the lock names and every row belongs to train."""
    lock = json.loads(Path(lock_path).read_text(encoding="utf-8"))
    expected = lock["files"]["train.jsonl"]["sha256"]
    actual = sha256_file(path)
    if actual != expected:
        raise LoraError(f"{path} is not the locked train split: {actual} against {expected}")
    rows = [json.loads(line) for line in Path(path).read_text(encoding="utf-8").splitlines()]
    extra = Path(path).with_name("extra.jsonl")
    if extra.is_file():
        rows += [json.loads(line) for line in extra.read_text(encoding="utf-8").splitlines()]
    refuse_other_splits(rows)
    return rows


def refuse_other_splits(rows):
    for row in rows:
        if row["split"] != "train":
            raise LoraError(f"a {row['split']} row reached training: {row['template_id']}")


def order_of(seed, epoch, n):
    """The row indexes of one epoch: a shuffle that depends only on the seed and the epoch."""
    order = list(range(n))
    random.Random(f"{seed}/{epoch}").shuffle(order)
    return order


def batch_at(seed, step, batch, n):
    """The row indexes of micro-step `step`, so a resumed run continues exactly where it stopped."""
    epoch, start = (step * batch) // n, (step * batch) % n
    order = order_of(seed, epoch, n)
    picked = order[start : start + batch]
    if len(picked) < batch:
        picked += order_of(seed, epoch + 1, n)[: batch - len(picked)]
    return picked


def total_steps(rows, epochs, batch, max_steps=0):
    steps = math.ceil(rows * epochs / batch)
    return min(steps, max_steps) if max_steps else steps


def learning_rate(update, updates, warmup, peak):
    """A linear warmup, then a cosine down to zero, by optimizer update."""
    if update < warmup:
        return peak * (update + 1) / warmup
    progress = (update - warmup) / max(1, updates - warmup)
    return peak * 0.5 * (1 + math.cos(math.pi * min(progress, 1.0)))


# --- Run folders and checkpoints -------------------------------------------------------------------------------


def fingerprint(settings, train_sha, prefix_sha, revision):
    """What a checkpoint must match to be resumed. Another data set or setting is another run."""
    text = json.dumps([settings, train_sha, prefix_sha, revision], sort_keys=True)
    return hashlib.sha256(text.encode()).hexdigest()


def update_shape(profile_cfg):
    """What a profile changes about the training itself. Batch alone is the machine's, so a checkpoint can move between
    machines as long as each update still sees as many rows."""
    return {"rows_per_update": profile_cfg["batch"] * profile_cfg["accumulate"], "rows": profile_cfg.get("rows", 0)}


def step_here(state, batch, accumulate):
    """The step to carry on from. From a machine with another batch size: the same rows seen, back to a whole update."""
    if state.get("batch", batch) == batch:
        return state["step"]
    return state["step"] * state["batch"] // (batch * accumulate) * accumulate


def latest_checkpoint(run_dir):
    """The newest whole checkpoint. One is whole once its folder has the final name, because it is renamed last."""
    found = []
    for path in Path(run_dir).glob("checkpoint-*"):
        if (path / "state.json").is_file() and path.name.removeprefix("checkpoint-").isdigit():
            found.append((int(path.name.removeprefix("checkpoint-")), path))
    return max(found)[1] if found else None


def check_resume(state, expected):
    if state["fingerprint"] != expected:
        raise LoraError("the checkpoint is from another run: other data, prefix or settings. Use a new run folder")


def prune_checkpoints(run_dir, keep=2):
    found = sorted(int(p.name.removeprefix("checkpoint-")) for p in Path(run_dir).glob("checkpoint-*"))
    for step in found[:-keep]:
        shutil.rmtree(Path(run_dir) / f"checkpoint-{step}")


def should_stop(run_dir, started, max_minutes, interrupted):
    if interrupted or (Path(run_dir) / "STOP").exists():
        return True
    return bool(max_minutes) and time.monotonic() - started >= max_minutes * 60


# --- Pinned downloads ------------------------------------------------------------------------------------------


def fetch(url, dest, sha256):
    """Downloads `url` to `dest` unless it is already there with this hash. A wrong hash leaves nothing behind."""
    dest = Path(dest)
    if dest.is_file() and sha256_file(dest) == sha256:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = dest.with_name(dest.name + ".part")
    with urllib.request.urlopen(url) as response, part.open("wb") as out:
        shutil.copyfileobj(response, out, 1 << 20)
    actual = sha256_file(part)
    if actual != sha256:
        part.unlink()
        raise LoraError(f"{url}: got {actual}, expected {sha256}")
    part.replace(dest)
    return dest


def fetch_base(config, base_dir):
    """The pinned base model's files. The weights and tokenizer are checked against the Hub's own hashes."""
    base = config["base"]
    root = f"https://huggingface.co/{base['repo']}/resolve/{base['revision']}"
    for name, sha in base["files"].items():
        fetch(f"{root}/{name}", Path(base_dir) / name, sha)
    for name in base["small_files"]:
        path = Path(base_dir) / name
        if not path.is_file():
            with urllib.request.urlopen(f"{root}/{name}") as response:
                path.write_bytes(response.read())


def check_base(config, base_dir):
    for name, sha in config["base"]["files"].items():
        path = Path(base_dir) / name
        if not path.is_file() or sha256_file(path) != sha:
            raise LoraError(f"{path} is missing or is not the pinned file")


def fetch_llama(config, folder):
    """The pinned llama.cpp build for Linux: (source folder, folder with llama-quantize)."""
    llama = config["llama"]
    folder = Path(folder)
    source = fetch(llama["source_url"], folder / "source.tar.gz", llama["source_sha256"])
    binary = fetch(llama["linux_url"], folder / "linux.tar.gz", llama["linux_sha256"])
    for archive, name in ((source, "src"), (binary, "bin")):
        if not (folder / name).is_dir():
            with tarfile.open(archive) as tar:
                tar.extractall(folder / name, filter="tar")
    src = next(p.parent for p in (folder / "src").rglob("convert_hf_to_gguf.py"))
    quantize = next((folder / "bin").rglob("llama-quantize"))
    quantize.chmod(0o755)
    return src, quantize.parent


# --- Training --------------------------------------------------------------------------------------------------


def settings_of(config, profile):
    return {"lora": config["lora"], "train": config["train"], "profile": config["profile"][profile]}


def tokenize_rows(tokenizer, prefix, rows):
    """Each row as (prompt ids, target ids). The server tokenizes the whole prompt, so the parts must add up to it."""
    encode = lambda text: tokenizer(text, add_special_tokens=False).input_ids
    head = encode(head_text(prefix))
    encoded = []
    for row in rows:
        prompt, target = encode(rest_text(row)), encode(target_text(row))
        if head + prompt + target != encode(head_text(prefix) + rest_text(row) + target_text(row)):
            raise LoraError(f"{row['template_id']}: the prompt's parts tokenize differently from the whole")
        encoded.append((prompt, target))
    return head, encoded


def collate(torch, encoded, pad_id, device):
    """Right-padded ids and labels; only the line and its end token carry a label."""
    longest = max(len(p) + len(t) for p, t in encoded)
    ids = torch.full((len(encoded), longest), pad_id, dtype=torch.long)
    labels = torch.full((len(encoded), longest), -100, dtype=torch.long)
    mask = torch.zeros((len(encoded), longest), dtype=torch.long)
    for i, (prompt, target) in enumerate(encoded):
        whole = prompt + target
        ids[i, : len(whole)] = torch.tensor(whole)
        labels[i, len(prompt) : len(whole)] = torch.tensor(target)
        mask[i, : len(whole)] = 1
    return ids.to(device), labels.to(device), mask.to(device)


def forward_cached(torch, model, stored, ids, mask, prefix_len):
    """A forward pass over the rows' own tokens on top of the kept prefix."""
    from transformers import DynamicCache

    cache = DynamicCache()
    batch = ids.shape[0]
    for layer, (keys, values) in enumerate(stored):
        cache.update(keys.expand(batch, -1, -1, -1), values.expand(batch, -1, -1, -1), layer)
    full_mask = torch.cat([torch.ones((batch, prefix_len), dtype=torch.long, device=ids.device), mask], dim=1)
    position = torch.arange(prefix_len, prefix_len + ids.shape[1], device=ids.device)
    return model(
        input_ids=ids, attention_mask=full_mask, past_key_values=cache, cache_position=position, use_cache=True
    )


def read_prefix(torch, model, head_ids, autocast):
    """The prefix's KV cache, with no gradients and no dropout. Only the last position's logits are computed: all of
    them would be 2,300 x 151,669 values, more than the rest of the step together."""
    model.eval()
    with torch.no_grad(), autocast():
        out = model(input_ids=head_ids, use_cache=True, logits_to_keep=1)
    model.train()
    return [(k.detach(), v.detach()) for k, v in out.past_key_values.to_legacy_cache()]


def cache_agrees(cached_nll, full_nll):
    """Whether the kept prefix scores the target like a full pass. In float32 the two match to 0.0004; in bf16 rounding
    alone moved the mean by up to 0.25 and flips near-tied top tokens, so top tokens cannot be the test."""
    return abs(cached_nll - full_nll) <= CACHE_TOLERANCE


def check_cache(torch, model, stored, head_ids, encoded, pad_id, autocast):
    """Stops the run if the cached pass scores a row's line differently from a full pass. Returns the gap."""
    prompt, target = encoded
    ids, _, mask = collate(torch, [(prompt, target)], pad_id, head_ids.device)
    positions = torch.arange(len(prompt) - 1, len(prompt) + len(target) - 1, device=head_ids.device)
    wanted = ids[0, len(prompt) :]
    model.eval()
    with torch.no_grad(), autocast():
        cached = forward_cached(torch, model, stored, ids, mask, head_ids.shape[1]).logits[0]
        whole = torch.cat([head_ids, ids], dim=1)
        full = model(input_ids=whole, use_cache=False, logits_to_keep=ids.shape[1]).logits[0]
    model.train()
    nll = lambda logits: float(-logits.float().log_softmax(-1)[positions, wanted].mean())
    if not cache_agrees(nll(cached), nll(full)):
        raise LoraError(f"the kept prefix scores a line {nll(cached):.3f} against a full pass's {nll(full):.3f}")
    return abs(nll(cached) - nll(full))


def load_model(config, profile_cfg, base_dir, adapter):
    """The base model (4-bit on the GPU, bf16 on the CPU) with a new adapter, or with `adapter` to continue from."""
    import torch
    from peft import LoraConfig, PeftModel, get_peft_model
    from transformers import AutoModelForCausalLM, BitsAndBytesConfig

    on_gpu = profile_cfg["device"] == "cuda"
    if on_gpu and not torch.cuda.is_available():
        raise LoraError("this profile needs a GPU and torch sees none")
    if on_gpu:
        dtype = torch.bfloat16 if torch.cuda.is_bf16_supported() else torch.float16
        quant = BitsAndBytesConfig(
            load_in_4bit=True, bnb_4bit_quant_type="nf4", bnb_4bit_use_double_quant=True, bnb_4bit_compute_dtype=dtype
        )
        # Not prepare_model_for_kbit_training: it would widen the shared 151,669 x 2,048 embedding table to float32,
        # which takes 0.6 GB more of a 6 GB card, and only gradient checkpointing needs its other changes.
        model = AutoModelForCausalLM.from_pretrained(
            base_dir, quantization_config=quant, dtype=dtype, device_map={"": 0}, attn_implementation="sdpa"
        )
    else:
        dtype = torch.bfloat16
        model = AutoModelForCausalLM.from_pretrained(base_dir, dtype=dtype, attn_implementation="sdpa")
    if adapter:
        model = PeftModel.from_pretrained(model, adapter, is_trainable=True)
    else:
        lora = config["lora"]
        model = get_peft_model(
            model,
            LoraConfig(
                r=lora["r"],
                lora_alpha=lora["alpha"],
                lora_dropout=lora["dropout"],
                target_modules=lora["targets"],
                task_type="CAUSAL_LM",
            ),
        )
    return model, dtype


def train(config, profile, run_dir, base_dir, train_jsonl, max_minutes=0):
    """Trains until the steps are done or a stop is asked for. Returns whether it finished."""
    import torch
    from transformers import AutoTokenizer, set_seed

    run_dir = Path(run_dir)
    run_dir.mkdir(parents=True, exist_ok=True)
    profile_cfg = config["profile"][profile]
    rows = load_train(train_jsonl)
    if profile_cfg.get("rows"):
        rows = rows[: profile_cfg["rows"]]
    prefix = PREFIX.read_text(encoding="utf-8")
    shape = {"lora": config["lora"], "train": config["train"], **update_shape(profile_cfg)}
    finger = fingerprint(shape, sha256_file(train_jsonl), sha256_file(PREFIX), config["base"]["revision"])
    set_seed(config["train"]["seed"])

    checkpoint = latest_checkpoint(run_dir)
    state = {"step": 0, "fingerprint": finger}
    if checkpoint:
        state = json.loads((checkpoint / "state.json").read_text(encoding="utf-8"))
        check_resume(state, finger)
    tokenizer = AutoTokenizer.from_pretrained(base_dir)
    model, dtype = load_model(config, profile_cfg, base_dir, checkpoint / "adapter" if checkpoint else None)
    device = next(p.device for p in model.parameters() if p.requires_grad)
    autocast = lambda: torch.autocast(device.type, dtype=dtype)
    trainable = [p for p in model.parameters() if p.requires_grad]
    train_cfg = config["train"]
    optimizer = torch.optim.AdamW(trainable, lr=train_cfg["lr"], weight_decay=0.0)
    scaler = torch.amp.GradScaler(device.type, enabled=dtype == torch.float16)
    if checkpoint:
        optimizer.load_state_dict(torch.load(checkpoint / "optimizer.pt", map_location=device))
        scaler.load_state_dict(torch.load(checkpoint / "scaler.pt"))

    head, encoded = tokenize_rows(tokenizer, prefix, rows)
    head_ids = torch.tensor([head], device=device)
    batch, accumulate = profile_cfg["batch"], profile_cfg["accumulate"]
    steps = total_steps(len(rows), train_cfg["epochs"], batch, profile_cfg.get("max_steps", 0))
    updates = steps // accumulate
    pad_id = tokenizer.pad_token_id

    stored = read_prefix(torch, model, head_ids, autocast)
    gap = check_cache(torch, model, stored, head_ids, encoded[0], pad_id, autocast)
    print(f"prefix {head_ids.shape[1]} tokens, cached and full passes agree (line score gap {gap:.4f})", flush=True)

    interrupted = []
    previous = signal.signal(signal.SIGINT, lambda *_: interrupted.append(True))
    log = (run_dir / "metrics.jsonl").open("a", encoding="utf-8")
    started = time.monotonic()
    state["step"] = step = step_here(state, batch, accumulate)
    losses = []
    try:
        while step < steps and not should_stop(run_dir, started, max_minutes, interrupted):
            if step % train_cfg["refresh_every"] == 0 and step != state["step"]:
                stored = read_prefix(torch, model, head_ids, autocast)
            picked = [encoded[i] for i in batch_at(train_cfg["seed"], step, batch, len(encoded))]
            ids, labels, mask = collate(torch, picked, pad_id, device)
            with autocast():
                logits = forward_cached(torch, model, stored, ids, mask, head_ids.shape[1]).logits
                loss = torch.nn.functional.cross_entropy(
                    logits[:, :-1].reshape(-1, logits.shape[-1]), labels[:, 1:].reshape(-1), ignore_index=-100
                )
            scaler.scale(loss / accumulate).backward()
            losses.append(loss.item())
            if not math.isfinite(losses[-1]):
                raise LoraError(f"the loss is {losses[-1]} at step {step}")
            step += 1
            if step % accumulate == 0:
                update = step // accumulate - 1
                for group in optimizer.param_groups:
                    group["lr"] = learning_rate(update, updates, train_cfg["warmup_updates"], train_cfg["lr"])
                scaler.unscale_(optimizer)
                torch.nn.utils.clip_grad_norm_(trainable, train_cfg["clip"])
                scaler.step(optimizer)
                scaler.update()
                optimizer.zero_grad(set_to_none=True)
            if step % profile_cfg["log_every"] == 0 or step == steps:
                write_metrics(torch, log, step, steps, losses, started, state["step"], gap)
                losses = []
            if step % profile_cfg["checkpoint_every"] == 0:
                save_checkpoint(torch, run_dir, step, batch, finger, model, optimizer, scaler)
        if losses:
            write_metrics(torch, log, step, steps, losses, started, state["step"], gap)
    finally:
        signal.signal(signal.SIGINT, previous)
        log.close()
    save_checkpoint(torch, run_dir, step, batch, finger, model, optimizer, scaler)
    model.save_pretrained(run_dir / "adapter")
    return step >= steps


def write_metrics(torch, log, step, steps, losses, started, first_step, gap):
    seconds = (time.monotonic() - started) / max(1, step - first_step)
    row = {
        "step": step,
        "steps": steps,
        "loss": sum(losses) / max(1, len(losses)),
        "seconds_per_step": round(seconds, 4),
        "peak_vram_mib": round(torch.cuda.max_memory_reserved() / 2**20) if torch.cuda.is_available() else 0,
        "cache_gap": round(gap, 4),
    }
    log.write(json.dumps(row) + "\n")
    log.flush()
    print(json.dumps(row), flush=True)


def save_checkpoint(torch, run_dir, step, batch, finger, model, optimizer, scaler):
    final = Path(run_dir) / f"checkpoint-{step}"
    if final.exists():
        return
    temporary = Path(run_dir) / f"partial-{step}"
    shutil.rmtree(temporary, ignore_errors=True)
    model.save_pretrained(temporary / "adapter")
    torch.save(optimizer.state_dict(), temporary / "optimizer.pt")
    torch.save(scaler.state_dict(), temporary / "scaler.pt")
    (temporary / "state.json").write_text(json.dumps({"step": step, "batch": batch, "fingerprint": finger}), encoding="utf-8")
    temporary.rename(final)
    prune_checkpoints(run_dir)


# --- Merge, convert, record ------------------------------------------------------------------------------------


def merge(run_dir, base_dir):
    """The adapter merged into the full bf16 base, on the CPU, with the base's tokenizer beside it."""
    import torch
    from peft import PeftModel
    from transformers import AutoModelForCausalLM, AutoTokenizer

    out = Path(run_dir) / "merged"
    model = AutoModelForCausalLM.from_pretrained(base_dir, dtype=torch.bfloat16, device_map={"": "cpu"})
    model = PeftModel.from_pretrained(model, Path(run_dir) / "adapter").merge_and_unload()
    model.save_pretrained(out, safe_serialization=True)
    AutoTokenizer.from_pretrained(base_dir).save_pretrained(out)
    return out


def to_gguf(run_dir, llama_src, llama_bin, threads=4):
    """The merged model as bf16 GGUF, then Q4_K_M made with the pinned llama-quantize."""
    run_dir = Path(run_dir).resolve()
    bf16 = run_dir / "router-bf16.gguf"
    q4 = run_dir / "router-Q4_K_M.gguf"
    subprocess.run(
        [sys.executable, "convert_hf_to_gguf.py", str(run_dir / "merged"), "--outtype", "bf16", "--outfile", str(bf16)],
        cwd=llama_src,
        check=True,
    )
    exe = next(p for p in Path(llama_bin).iterdir() if p.stem == "llama-quantize")
    env = dict(os.environ, LD_LIBRARY_PATH=str(exe.parent))  # the Linux build's libraries sit beside it
    subprocess.run([str(exe), str(bf16), str(q4), "Q4_K_M", str(threads)], check=True, env=env)
    bf16.unlink()
    return q4


def read_metrics(run_dir):
    path = Path(run_dir) / "metrics.jsonl"
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()] if path.is_file() else []
    if not rows:
        raise LoraError(f"{path} holds no training metrics")
    return rows


def build_record(config, profile, run_dir, train_sha, eval_report=None):
    """What is committed for a run: hashes, the data lock, settings and metrics. No data and no weights."""
    run_dir = Path(run_dir)
    q4 = run_dir / "router-Q4_K_M.gguf"
    if not q4.is_file():
        raise LoraError(f"{q4} does not exist: run the gguf step first")
    metrics = read_metrics(run_dir)
    return {
        "base": {"repo": config["base"]["repo"], "revision": config["base"]["revision"]},
        "llama_cpp": config["llama"]["build"],
        "data": {
            "commands_lock_sha256": sha256_file(COMMANDS_LOCK),
            "train_sha256": train_sha,
            "prefix_sha256": sha256_file(PREFIX),
        },
        "settings": settings_of(config, profile),
        "metrics": {
            "steps": metrics[-1]["step"],
            "last_loss": metrics[-1]["loss"],
            "seconds_per_step": metrics[-1]["seconds_per_step"],
            "peak_vram_mib": max(m["peak_vram_mib"] for m in metrics),
            "cache_gap": metrics[-1]["cache_gap"],
        },
        "adapter_sha256": sha256_file(run_dir / "adapter" / "adapter_model.safetensors"),
        "gguf": {"file": "Q4_K_M", "sha256": sha256_file(q4), "bytes": q4.stat().st_size},
        "eval_report": Path(eval_report).read_text(encoding="utf-8").splitlines() if eval_report else [],
    }


# --- Kaggle ----------------------------------------------------------------------------------------------------


def package_files(root=ROOT):
    """The files a remote run needs, tracked or not, and never generated data."""
    files = []
    for entry in PACKAGE:
        path = Path(root) / entry
        for item in sorted(path.rglob("*")) if path.is_dir() else [path]:
            relative = item.relative_to(root).as_posix()
            if item.is_file() and not relative.startswith("training/data/") and "__pycache__" not in relative:
                if item.suffix == ".jsonl":
                    raise LoraError(f"{relative}: generated data must not be packaged")
                files.append(relative)
    return files


def package(out_dir, owner, slug, root=ROOT):
    """A private dataset of the sources and a private GPU script kernel that trains from it."""
    out_dir = Path(out_dir)
    dataset, kernel = out_dir / "dataset", out_dir / "kernel"
    dataset.mkdir(parents=True, exist_ok=True)
    kernel.mkdir(parents=True, exist_ok=True)
    with tarfile.open(dataset / "cay-training.tgz", "w:gz") as tar:
        for relative in package_files(root):
            tar.add(Path(root) / relative, arcname=relative)
    (dataset / "dataset-metadata.json").write_text(
        json.dumps({"title": slug, "id": f"{owner}/{slug}", "licenses": [{"name": "other"}]}, indent=1),
        encoding="utf-8",
    )
    shutil.copy(KERNEL_SCRIPT, kernel / "kaggle_kernel.py")
    metadata = {
        "id": f"{owner}/{slug}-run",
        "title": f"{slug} run",
        "code_file": "kaggle_kernel.py",
        "language": "python",
        "kernel_type": "script",
        "is_private": True,
        "enable_gpu": True,
        "enable_internet": True,
        "machine_shape": "NvidiaTeslaT4",
        "dataset_sources": [f"{owner}/{slug}"],
    }
    (kernel / "kernel-metadata.json").write_text(json.dumps(metadata, indent=1), encoding="utf-8")
    return dataset, kernel


# --- Command line ----------------------------------------------------------------------------------------------


def load_config(path=CONFIG):
    with Path(path).open("rb") as f:
        return tomllib.load(f)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("step", choices=("data", "train", "merge", "gguf", "record", "all", "package"))
    parser.add_argument("--profile", default="laptop", help="a [profile.*] of training/router_lora.toml")
    parser.add_argument("--run", type=Path, help="the run's folder; the same folder resumes")
    parser.add_argument("--base", type=Path, help="the base model's folder (filled from the pinned URLs if empty)")
    parser.add_argument("--llama-src", type=Path, help="the pinned llama.cpp source folder (else downloaded)")
    parser.add_argument("--llama-bin", type=Path, help="the folder with the pinned llama-quantize (else downloaded)")
    parser.add_argument("--max-minutes", type=float, default=0, help="stop and checkpoint after this long")
    parser.add_argument("--eval-report", type=Path, help="record: a saved `cay-bench eval-router` report")
    parser.add_argument("--out", type=Path, help="package: the folder to write")
    parser.add_argument("--owner", help="package: the Kaggle user name")
    parser.add_argument("--slug", default="cay-router-lora", help="package: the dataset's name")
    args = parser.parse_args(argv)
    config = load_config()

    if args.step == "package":
        dataset, kernel = package(args.out, args.owner, args.slug)
        print(f"dataset folder {dataset}\nkernel folder {kernel}")
        return 0
    if args.profile not in config["profile"]:
        parser.error(f"no profile {args.profile}")
    if args.run is None:
        parser.error("--run is needed")
    config["base"] = config[config["profile"][args.profile].get("base", "base")]
    data_dir = args.run / "data"
    train_jsonl = data_dir / "train.jsonl"
    finished = True
    if args.step in ("data", "train", "all") and not train_jsonl.is_file():
        print(f"train split: {generate_train(data_dir)}", flush=True)
    if args.step in ("train", "all"):
        if args.base is None:
            parser.error("--base is needed")
        args.base.mkdir(parents=True, exist_ok=True)
        fetch_base(config, args.base)
        check_base(config, args.base)
        finished = train(config, args.profile, args.run, args.base, train_jsonl, args.max_minutes)
        if not finished:
            print(f"stopped; run the same command to resume from {latest_checkpoint(args.run)}", flush=True)
            return STOPPED
    if args.step in ("merge", "all"):
        print(f"merged: {merge(args.run, args.base)}", flush=True)
    if args.step in ("gguf", "all"):
        src, binary = args.llama_src, args.llama_bin
        if src is None or binary is None:
            fetched = fetch_llama(config, args.run / "llama")
            src, binary = src or fetched[0], binary or fetched[1]
        print(f"gguf: {to_gguf(args.run, src, binary)}", flush=True)
        shutil.rmtree(args.run / "merged")
    if args.step in ("record", "all"):
        record = build_record(config, args.profile, args.run, sha256_file(train_jsonl), args.eval_report)
        if args.step == "record":
            LORA_LOCK.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8", newline="\n")
        with contextlib.suppress(OSError):
            (args.run / "record.json").write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(record["metrics"]), json.dumps(record["gguf"]), flush=True)
    return 0


if __name__ == "__main__":
    os.environ.setdefault("TOKENIZERS_PARALLELISM", "false")
    # A hosted image may hold a TensorFlow that cannot import beside these packages, and transformers would try it.
    os.environ.setdefault("USE_TF", "0")
    os.environ.setdefault("USE_FLAX", "0")
    sys.exit(main())
