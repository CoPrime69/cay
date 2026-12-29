"""Merge the Srota fine-tune's adapter into the published weights, for conversion to GGUF.

  python training/srota_merge.py --base <published folder> --adapter <best-adapter> --out <folder>

Needs torch and safetensors only: each adapted weight gains (alpha / r) x B x A. The audio encoder has no adapter, so
the published mmproj still fits.
"""

import argparse
import json
import shutil
from pathlib import Path


def merged(base, lora, scale):
    """The base tensors with every LoRA pair added. Refuses a pair whose weight isn't in the base."""
    out = dict(base)
    for name in [k for k in lora if ".lora_A." in k]:
        target = name.replace("base_model.model.", "", 1).replace(".lora_A.weight", ".weight")
        key = next((k for k in (target, f"thinker.{target}") if k in out), None)
        if key is None:
            raise KeyError(target)
        delta = scale * lora[name.replace(".lora_A.", ".lora_B.")].float() @ lora[name].float()
        out[key] = (out[key].float() + delta).to(out[key].dtype)
    return out


def main():
    from safetensors.torch import load_file, save_file

    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", maxsplit=1)[0])
    parser.add_argument("--base", type=Path, required=True)
    parser.add_argument("--adapter", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    config = json.loads((args.adapter / "adapter_config.json").read_text(encoding="utf-8"))
    lora = load_file(args.adapter / "adapter_model.safetensors")
    base = load_file(args.base / "model.safetensors")
    save_file(merged(base, lora, config["lora_alpha"] / config["r"]), args.out / "model.safetensors", {"format": "pt"})
    for path in args.base.iterdir():
        if path.is_file() and path.name != "model.safetensors":
            shutil.copy(path, args.out / path.name)
    print(f"merged {sum('.lora_A.' in k for k in lora)} weights into {args.out}")


if __name__ == "__main__":
    main()
