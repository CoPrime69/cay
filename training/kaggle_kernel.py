"""The Kaggle side of a router LoRA run: unpack the private dataset, install the tools and run every step.

Holds no key of any kind. docs/training.md has the upload commands. The run needs a GPU and the internet (for the pinned
base model, the pinned llama.cpp build and the Python packages). Outputs land in /kaggle/working/run. Weights that can be
downloaded again are deleted at the end, so the output is the adapter, the Q4_K_M GGUF, the record and the metrics.
"""

import shutil
import subprocess
import sys
import tarfile
from pathlib import Path

INPUT = Path("/kaggle/input")
WORK = Path("/kaggle/working")
RUN = WORK / "run"
BASE = WORK / "base"
SOURCE = WORK / "source"
STOPPED = 3  # router_lora.py stopped early and can resume
MAX_MINUTES = 600  # stop in good order inside a Kaggle session's 12 hours


def find_sources():
    """The unpacked sources: Kaggle may or may not have unpacked the archive on upload."""
    unpacked = next(INPUT.rglob("training/router_lora.py"), None)
    if unpacked is not None:
        return unpacked.parent.parent
    archive = next(INPUT.rglob("cay-training.tgz"))
    with tarfile.open(archive) as tar:
        tar.extractall(SOURCE, filter="data")
    return SOURCE


def restore_checkpoints(input_dir, run_dir):
    """Copies the checkpoints of an attached earlier run into this run's folder, so a stopped run resumes."""
    for state in Path(input_dir).rglob("checkpoint-*/state.json"):
        target = Path(run_dir) / state.parent.name
        if not target.exists():
            shutil.copytree(state.parent, target)


def run(*command, stopped_ok=False):
    print("+", " ".join(str(c) for c in command), flush=True)
    code = subprocess.run([str(c) for c in command], check=False).returncode
    if code and not (stopped_ok and code == STOPPED):
        raise SystemExit(code)
    return code


def main():
    source = find_sources()
    run("nvidia-smi")
    run(sys.executable, "-m", "pip", "install", "-q", "-r", source / "training" / "requirements-lora.txt")
    tool = source / "training" / "router_lora.py"
    restore_checkpoints(INPUT, RUN)
    code = run(
        sys.executable,
        tool,
        "train",
        "--profile",
        "kaggle",
        "--run",
        RUN,
        "--base",
        BASE,
        "--max-minutes",
        MAX_MINUTES,
        stopped_ok=True,
    )
    shutil.rmtree(BASE, ignore_errors=True)
    shutil.rmtree(RUN / "llama", ignore_errors=True)
    if code == STOPPED:
        print("stopped at the time limit: the checkpoints stay in the output; attach them and run again", flush=True)
        return
    # Merging and converting took 2 minutes on the laptop, and run 1 died in them on Kaggle with an empty log.
    print("trained: merge, convert and score on the laptop (docs/training.md)", flush=True)


if __name__ == "__main__":
    main()
