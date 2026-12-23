"""Builds Cay's portable zip, which is also what the installer packs. Uploads nothing.

    python tools/ci/portable_zip.py [--version 0.1.0] [--out <folder>]

The zip holds release builds of `cay.exe` and its speech worker, the Visual C++ runtime the models'
programs need, the notes on what to try and the licences. The models are not in it: Cay fetches them when
it is first set up. Needs Visual Studio's C++ tools, for the runtime.
"""

import argparse
import os
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
EXTRAS = Path(__file__).resolve().parent / "portable"
PROGRAMS = ["cay.exe", "cay-stt.exe"]
# The same names as `RUNTIME` in crates/cay-app/src/doctor.rs, which copies them to the models' programs.
RUNTIME = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"]


def members(exe_dir, runtime_dir, licences):
    """(path inside the zip's folder, file on disk), for each file of the zip."""
    return [
        *((name, exe_dir / name) for name in PROGRAMS),
        *((name, runtime_dir / name) for name in RUNTIME),
        ("WHAT-TO-TRY.txt", EXTRAS / "WHAT-TO-TRY.txt"),
        ("LICENSE", ROOT / "LICENSE"),
        ("THIRD_PARTY_NOTICES.md", ROOT / "THIRD_PARTY_NOTICES.md"),
        ("THIRD_PARTY_LICENCES.txt", licences),
        ("OFL.txt", ROOT / "website" / "assets" / "fonts" / "OFL.txt"),
    ]


def write_zip(version, exe_dir, runtime_dir, licences, out_dir):
    """Writes the zip and returns its path. A missing file stops it, so no zip is ever partial."""
    files = members(exe_dir, runtime_dir, licences)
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


def find_runtime():
    """The newest x64 runtime Visual Studio has for putting beside a program."""
    vswhere = Path(os.environ["ProgramFiles(x86)"], "Microsoft Visual Studio", "Installer", "vswhere.exe")
    args = [vswhere, "-products", "*", "-find", r"VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT\vcruntime140_1.dll"]
    found = []
    if vswhere.is_file():
        found = subprocess.run(args, check=True, capture_output=True, text=True).stdout.split("\n")
    folders = [Path(f.strip()).parent for f in found if f.strip()]
    if not folders:
        sys.exit("portable_zip: Visual Studio's C++ runtime isn't here; install its C++ build tools")
    return max(folders, key=lambda f: [int(n) for n in f.parents[1].name.split(".")])


def build(cli_planner=False):
    """A release build; the target folder is wherever CARGO_TARGET_DIR says."""
    features = ["--features", "cay-app/cli-planner"] if cli_planner else []
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "cay-app", "-p", "cay-stt",
                    "--bin", "cay", "--bin", "cay-stt", *features], check=True, cwd=ROOT)
    return Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "release"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--version", default=(ROOT / "VERSION").read_text(encoding="utf8").strip())
    p.add_argument("--out", type=Path, default=ROOT / "dist")
    p.add_argument("--exe-dir", type=Path, help="use programs already built here")
    p.add_argument("--cli-planner", action="store_true",
                   help="let a command-line program plan; only for the developer's own builds (ADR-0027)")
    a = p.parse_args()
    runtime = find_runtime()
    exe_dir = a.exe_dir or build(a.cli_planner)
    with tempfile.TemporaryDirectory() as tmp:
        licences = Path(tmp) / "licences.txt"
        subprocess.run([sys.executable, ROOT / "tools" / "ci" / "licences.py", licences], check=True, cwd=ROOT)
        path = write_zip(a.version, exe_dir, runtime, licences, a.out)
    print(f"{path} ({path.stat().st_size / 1_000_000:.1f} MB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
