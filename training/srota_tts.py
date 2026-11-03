"""Speaks the fine-tune's commands with Indic Parler-TTS. The kernel runs it in its own environment (parler-tts pins an
older transformers than Srota needs), from srota_finetune.py's list of requests. Each finished clip goes into the manifest
at once, so what is done when the minutes run out stays.
"""

import argparse
import json
import os
import random
import time
from pathlib import Path

os.environ.setdefault("USE_TF", "0")

import srota_data as sd

CHUNK = 640  # requests that are sorted by length together, which keeps a batch's clips about equally long
MAX_SECONDS = 12.0
SECONDS_PER_WORD = (0.12, 1.5)  # outside this, the model did not say the words


def generate(torch, model, tokenizers, part):
    prompt_tokenizer, description_tokenizer = tokenizers
    descriptions = description_tokenizer([r["description"] for r in part], return_tensors="pt", padding=True).to(model.device)
    prompts = prompt_tokenizer([r["speak"] for r in part], return_tensors="pt", padding=True).to(model.device)
    with torch.inference_mode():
        out = model.generate(
            input_ids=descriptions.input_ids,
            attention_mask=descriptions.attention_mask,
            prompt_input_ids=prompts.input_ids,
            prompt_attention_mask=prompts.attention_mask,
            do_sample=True,
            max_new_tokens=int(MAX_SECONDS * 86) + 40,
            return_dict_in_generate=True,
        )
    return [out.sequences[i, : out.audios_length[i]].float().cpu().numpy().squeeze() for i in range(len(part))]


def load_model(torch, repo, revision):
    """float16 where a trial batch works, as it is the fastest on a T4."""
    from parler_tts import ParlerTTSForConditionalGeneration
    from transformers import AutoTokenizer

    prompt_tokenizer = AutoTokenizer.from_pretrained(repo, revision=revision, padding_side="left")
    trial = [{"speak": "नमस्ते", "description": "Divya's voice is calm."},
             {"speak": "open Notion", "description": "Mary's voice is calm."}]
    for dtype in (torch.float16, torch.float32):
        model = ParlerTTSForConditionalGeneration.from_pretrained(repo, revision=revision, torch_dtype=dtype).to("cuda")
        description_tokenizer = AutoTokenizer.from_pretrained(model.config.text_encoder._name_or_path)
        tokenizers = (prompt_tokenizer, description_tokenizer)
        try:
            lengths = [len(audio) for audio in generate(torch, model, tokenizers, trial)]
            print(f"the TTS runs in {dtype}, trial lengths {lengths}", flush=True)
            return model, tokenizers
        except RuntimeError as error:
            print(f"the TTS fails in {dtype}: {error}", flush=True)
            del model
            torch.cuda.empty_cache()
    raise SystemExit("the TTS runs in no precision")


def fits(seconds, words):
    return seconds <= MAX_SECONDS and SECONDS_PER_WORD[0] <= seconds / max(1, words) <= SECONDS_PER_WORD[1]


def speak(torch, model, tokenizers, requests, args, manifest, started):
    """Writes clips until the requests or the minutes run out. Returns how many were kept and how many were rejected."""
    rate = model.config.sampling_rate
    done = rejected = 0
    for first in range(0, len(requests), CHUNK):
        chunk = sorted(requests[first : first + CHUNK], key=lambda r: len(r["speak"]))
        batches = [chunk[i : i + args.batch] for i in range(0, len(chunk), args.batch)]
        random.Random(first).shuffle(batches)  # a time limit should not cut only the long ones
        for part in batches:
            if (time.monotonic() - started) / 60 > args.minutes:
                print(f"the {args.minutes} minutes are up", flush=True)
                return done, rejected
            try:
                audios = generate(torch, model, tokenizers, part)
            except torch.cuda.OutOfMemoryError:
                print("out of memory, batch skipped", flush=True)
                torch.cuda.empty_cache()
                continue
            for row, audio in zip(part, audios):
                relative = f"clips/tts/{row['id']}.wav"
                # The model can give back a single value for a row; that row is no clip.
                written = sd.write_clip(audio, rate, args.work / relative) if getattr(audio, "ndim", 1) == 1 and len(audio) else None
                if not written or not fits(written[1], len(row["text"].split())):
                    (args.work / relative).unlink(missing_ok=True)
                    rejected += 1
                    continue
                clip = sd.make_clip(row["id"], sd.COMMAND_SOURCE, relative, row["text"], row["description"].split(" ")[0], written)
                clip |= {"split": row["split"], "lang": row["lang"], "form": row["form"], "speak": row["speak"]}
                manifest.write(json.dumps(clip, ensure_ascii=False) + "\n")
                manifest.flush()
                done += 1
            print(f"{done} clips kept, {rejected} rejected, {(time.monotonic() - started) / 60:.1f} minutes", flush=True)
    return done, rejected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--requests", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--minutes", type=float, required=True)
    parser.add_argument("--batch", type=int, required=True)
    args = parser.parse_args()

    import torch

    started = time.monotonic()
    torch.manual_seed(20261103)
    model, tokenizers = load_model(torch, args.repo, args.revision)
    requests = sd.read_jsonl(args.requests)
    with args.manifest.open("w", encoding="utf-8", newline="\n") as manifest:
        done, rejected = speak(torch, model, tokenizers, requests, args, manifest, started)
    print(f"spoke {done} of {len(requests)} ({rejected} rejected) in {(time.monotonic() - started) / 60:.1f} minutes", flush=True)
    if not done:
        raise SystemExit("the TTS kept no clip")


if __name__ == "__main__":
    main()
