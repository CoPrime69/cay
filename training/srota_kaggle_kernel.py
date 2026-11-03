"""The Kaggle side of a Srota fine-tune: unpack the private dataset, install the tools and run every step.

Holds no key of any kind: the read-only Hugging Face token comes from the private dataset into HF_TOKEN, is never copied
to /kaggle/working, and `scrub` checks that before the session ends. docs/training.md has the upload commands. The run needs a GPU and the internet (for the pinned
base model, the public datasets and the Python packages). Audio stays in /tmp. /kaggle/working/run is the output: the
lists, the checkpoints, the adapters, the metrics and the scores. A session stops itself well inside Kaggle's limit;
attaching this kernel's last output to a new version continues the run (`package --resume`).
"""

import os
import shutil
import subprocess
import sys
import tarfile
import threading
import time
import tomllib
from pathlib import Path

PROFILE = "kaggle"
INPUT = Path("/kaggle/input")
WORK = Path("/kaggle/working")
RUN = WORK / "run"
SOURCE = WORK / "source"
BASE = Path("/tmp/srota-base")
AUDIO = Path("/tmp/srota-audio")
STOPPED = 3  # srota_finetune.py stopped early and can resume
TTS_ENV = Path("/tmp/srota-tts-env")
SESSION_MINUTES = 225  # the week's GPU quota; only a kernel that ends by itself is sure to keep its output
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


def minutes_left(kept_back=SCORE_MINUTES):
    return max(1, SESSION_MINUTES - kept_back - (time.monotonic() - STARTED) / 60)


def read_token():
    os.environ["HF_TOKEN"] = next(INPUT.rglob("hf_token")).read_text(encoding="utf-8").strip()


def scrub():
    """Kernel output is kept: no file under /kaggle/working may hold the token, whatever a step did."""
    token = os.environ.get("HF_TOKEN", "").encode()
    for path in WORK.rglob("*"):
        if path.is_file() and (path.name == "hf_token" or (token and path.stat().st_size < 1 << 26 and token in path.read_bytes())):
            path.unlink()
            print("removed a file that held the token", flush=True)


def speak_commands(source, place):
    """Makes the spoken commands, then writes the exit code to tts_done, which the data step waits for."""
    code = 1
    try:
        archive = RUN / "tts_clips.tar"
        if archive.is_file():
            with tarfile.open(archive) as tar:
                tar.extractall(AUDIO, filter="data")
            code = 0
            return
        with (source / "training" / "srota_finetune.toml").open("rb") as f:
            config = tomllib.load(f)
        parler, cfg = config["sources"]["parler"], config["profile"][PROFILE]
        run(sys.executable, "-m", "venv", "--system-site-packages", "--without-pip", TTS_ENV)
        python = TTS_ENV / "bin" / "python"
        run(sys.executable, "-m", "pip", "--python", python, "install", "-q", parler["code"])
        run(sys.executable, source / "training" / "srota_finetune.py", "commands", *place)
        started = time.monotonic()
        run(
            python, source / "training" / "srota_tts.py", "--requests", RUN / "tts_requests.jsonl",
            "--manifest", RUN / "tts_clips.jsonl", "--work", AUDIO, "--repo", parler["repo"], "--revision", parler["revision"],
            "--minutes", cfg["tts_minutes"], "--batch", cfg["tts_batch"],
        )
        print(f"the spoken commands took {(time.monotonic() - started) / 60:.0f} minutes", flush=True)
        with tarfile.open(archive, "w") as tar:
            tar.add(AUDIO / "clips" / "tts", arcname="clips/tts")
        code = 0
    except SystemExit as stop:
        code = stop.code or 1
    finally:
        (RUN / "tts_done").write_text(str(code), encoding="utf-8")


def main():
    try:
        read_token()
        session()
    finally:
        scrub()


def session():
    source = find_sources()
    restore_last_run()
    RUN.mkdir(parents=True, exist_ok=True)
    AUDIO.mkdir(parents=True, exist_ok=True)
    (RUN / "tts_done").unlink(missing_ok=True)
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
    # Beside the slow downloads in a run, to save GPU hours. A smoke run does it first, so a TTS that fails costs little.
    speaker = threading.Thread(target=speak_commands, args=(source, place))
    speaker.start()
    if PROFILE == "smoke":
        speaker.join()
        if (RUN / "tts_done").read_text(encoding="utf-8") != "0":
            raise SystemExit("the spoken commands failed")
    run(*step, "data", *place)
    speaker.join()
    print(f"the data took {(time.monotonic() - STARTED) / 60:.0f} minutes", flush=True)
    if PROFILE == "smoke":
        run(*step, "train", *place, "--max-steps", 6, stopped_ok=True)  # stops, then the next command resumes from the checkpoint
    code = run(*step, "train", *place, "--max-minutes", f"{minutes_left():.0f}", stopped_ok=True)
    run(*step, "score", *place, "--max-minutes", f"{minutes_left(0):.0f}")
    shutil.rmtree(SOURCE, ignore_errors=True)
    if code == STOPPED:
        print("stopped at the time limit: attach this output and run the kernel again to go on", flush=True)
        return
    for checkpoint in RUN.glob("checkpoint-*"):
        shutil.rmtree(checkpoint)


if __name__ == "__main__":
    main()
