"""The Kaggle side of a Srota fine-tune: unpack the private dataset, install the tools and run every step.

Holds no key of any kind. docs/training.md has the upload commands. The run needs a GPU and the internet (for the pinned
base model, the public datasets and the Python packages). Audio stays in /tmp. /kaggle/working/run is the output: the
lists, the checkpoints, the adapters, the metrics and the scores. A session stops itself well inside Kaggle's limit;
attaching this kernel's last output to a new version continues the run (`package --resume`).
"""

import shutil
import subprocess
import sys
import tarfile
import time
from pathlib import Path

PROFILE = "kaggle"
INPUT = Path("/kaggle/input")
WORK = Path("/kaggle/working")
RUN = WORK / "run"
SOURCE = WORK / "source"
BASE = Path("/tmp/srota-base")
AUDIO = Path("/tmp/srota-audio")
STOPPED = 3  # srota_finetune.py stopped early and can resume
SESSION_MINUTES = 510  # kernels end after 9-12 hours, and only a kernel that ends by itself is sure to keep its output
SCORE_MINUTES = 45  # kept back for decoding the test sets
STARTED = time.monotonic()


def find_sources():
    """The unpacked sources: Kaggle may or may not have unpacked the archive on upload."""
    unpacked = next(INPUT.rglob("training/srota_finetune.py"), None)
    if unpacked is not None:
        return unpacked.parent.parent
    archive = next(INPUT.rglob("cay-training.tgz"))
    with tarfile.open(archive) as tar:
        tar.extractall(SOURCE, filter="data")
    return SOURCE


def restore_last_run():
    """Copies the output of the kernel's last version, if it is attached."""
    state = next(INPUT.rglob("run/train.jsonl"), None)
    if state is not None and not RUN.exists():
        print(f"resuming from {state.parent}", flush=True)
        shutil.copytree(state.parent, RUN)


def run(*command, stopped_ok=False):
    print("+", " ".join(str(c) for c in command), flush=True)
    code = subprocess.run([str(c) for c in command], check=False).returncode
    if code and not (stopped_ok and code == STOPPED):
        raise SystemExit(code)
    return code


def minutes_left():
    return max(1, SESSION_MINUTES - SCORE_MINUTES - (time.monotonic() - STARTED) / 60)


def main():
    source = find_sources()
    restore_last_run()
    run("nvidia-smi")
    run("df", "-h", "/tmp", "/kaggle/working")
    pip = (sys.executable, "-m", "pip", "install", "-q")
    run(*pip, "-r", source / "training" / "requirements-srota.txt")
    run(*pip, "--no-deps", "qwen-asr==0.0.6")
    # The image's old torchao stops peft on a model that isn't quantised, and nothing here uses it.
    run(sys.executable, "-m", "pip", "uninstall", "-q", "-y", "torchao")
    tool = source / "training" / "srota_finetune.py"
    step = (sys.executable, tool)
    place = ("--profile", PROFILE, "--run", RUN, "--work", AUDIO, "--base", BASE)
    run(*step, "data", *place)
    print(f"the data took {(time.monotonic() - STARTED) / 60:.0f} minutes", flush=True)
    if PROFILE == "smoke":
        run(*step, "train", *place, "--max-steps", 6, stopped_ok=True)  # stops, then the next command resumes from the checkpoint
    code = run(*step, "train", *place, "--max-minutes", f"{minutes_left():.0f}", stopped_ok=True)
    run(*step, "score", *place)
    shutil.rmtree(SOURCE, ignore_errors=True)
    if code == STOPPED:
        print("stopped at the time limit: attach this output and run the kernel again to go on", flush=True)
        return
    for checkpoint in RUN.glob("checkpoint-*"):
        shutil.rmtree(checkpoint)


if __name__ == "__main__":
    main()
