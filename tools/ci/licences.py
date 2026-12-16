"""Writes the licence texts of every crate linked into the shipped programs, as their licences ask.

    python tools/ci/licences.py <out file>

Reads the texts from the crates' own sources, which a build has already fetched.
"""

import json
import subprocess
import sys
from pathlib import Path

SHIPPED = ["cay-app", "cay-stt"]
TARGET = "x86_64-pc-windows-msvc"
TEXTS = ("license", "licence", "copying", "notice", "unlicense")


def linked():
    """(name, version) of each crate the shipped programs link, Cay's own left out."""
    args = ["cargo", "tree", "--locked", "-e", "normal,no-proc-macro", "--target", TARGET, "--prefix", "none",
            "-f", "{p}"]
    for p in SHIPPED:
        args += ["-p", p]
    out = subprocess.run(args, check=True, capture_output=True, text=True, encoding="utf8").stdout
    crates = {tuple(line.split()[:2]) for line in out.splitlines() if line.strip()}
    return {(n, v.removeprefix("v")) for n, v in crates if not n.startswith("cay-")}


def section(package):
    """One crate's part: what it is, then each licence file it carries."""
    name = f"{package['name']} {package['version']}"
    lines = ["=" * 80, name, f"Licence: {package['license'] or 'see below'}", package["repository"] or "", ""]
    folder = Path(package["manifest_path"]).parent
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.lower().startswith(TEXTS))
    for f in files:
        lines += [f"--- {f.name}", f.read_text(encoding="utf8", errors="replace").strip(), ""]
    if not files:
        lines += ["The crate carries no licence file; its licence is the one named above.",
                  f"Authors: {', '.join(package['authors']) or 'not named'}", ""]
    return "\n".join(lines)


def main():
    wanted = linked()
    meta = subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1"], check=True,
                          capture_output=True, text=True, encoding="utf8").stdout
    packages = [p for p in json.loads(meta)["packages"] if (p["name"], p["version"]) in wanted]
    missing = wanted - {(p["name"], p["version"]) for p in packages}
    if missing:
        sys.exit(f"licences: not in cargo metadata: {sorted(missing)}")
    head = "Licences of the Rust crates linked into Cay's programs. Cay's own is in LICENSE.\n"
    text = head + "\n" + "\n".join(section(p) for p in sorted(packages, key=lambda p: (p["name"], p["version"])))
    Path(sys.argv[1]).write_text(text, encoding="utf8", newline="\n")
    print(f"licences: {len(packages)} crates")


if __name__ == "__main__":
    main()
