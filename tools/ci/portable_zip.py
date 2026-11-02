"""Builds Cay's portable test-release zip. Cuts no release and uploads nothing.

    python tools/ci/portable_zip.py --version 0.1.0 --out <folder>

The zip holds a release `cay.exe`, the script that fetches the models, the notes on what to try and the
licence files. The browser extension stays out: it is optional and not merged yet. `cay-stt.exe` goes in
only with `--with-stt`, once it has a speech engine; this build answers every request with "no engine".
"""

import argparse
import os
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
EXTRAS = Path(__file__).resolve().parent / "portable"


def members(exe_dir, with_stt):
    """(path inside the zip's folder, file on disk), for each file of the zip."""
    out = [
        ("cay.exe", exe_dir / "cay.exe"),
        ("fetch-models.cmd", EXTRAS / "fetch-models.cmd"),
        ("WHAT-TO-TRY.txt", EXTRAS / "WHAT-TO-TRY.txt"),
        ("LICENSE", ROOT / "LICENSE"),
        ("THIRD_PARTY_NOTICES.md", ROOT / "THIRD_PARTY_NOTICES.md"),
    ]
    if with_stt:
        out.append(("cay-stt.exe", exe_dir / "cay-stt.exe"))
    return out


def write_zip(version, exe_dir, out_dir, with_stt):
    """Writes the zip and returns its path. A missing file stops it, so no zip is ever partial."""
    files = members(exe_dir, with_stt)
    missing = [str(path) for _, path in files if not path.is_file()]
    if missing:
        raise FileNotFoundError(", ".join(missing))
    out_dir.mkdir(parents=True, exist_ok=True)
    name = f"cay-{version}-windows-x64-portable"
    path = out_dir / f"{name}.zip"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for inside, source in files:
            z.write(source, f"{name}/{inside}")
    return path


def build(with_stt):
    """A release build; the target folder is wherever CARGO_TARGET_DIR says."""
    args = ["cargo", "build", "--release", "--locked", "-p", "cay-app", "--bin", "cay"]
    if with_stt:
        args += ["-p", "cay-stt"]
    subprocess.run(args, check=True, cwd=ROOT)
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    return target / "release"


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--version", required=True)
    p.add_argument("--out", type=Path, default=ROOT / "dist")
    p.add_argument("--with-stt", action="store_true")
    p.add_argument("--exe-dir", type=Path, help="use binaries already built here")
    a = p.parse_args()
    exe_dir = a.exe_dir or build(a.with_stt)
    path = write_zip(a.version, exe_dir, a.out, a.with_stt)
    print(f"{path} ({path.stat().st_size / 1_000_000:.1f} MB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
