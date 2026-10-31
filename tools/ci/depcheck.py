"""Fail if a workspace package other than cay-platform-windows depends directly on windows or windows-sys.

Reads `cargo metadata --no-deps`, so only direct dependencies (of any kind) count.
"""

import json
import subprocess
import sys

ALLOWED = "cay-platform-windows"
WINDOWS_CRATES = {"windows", "windows-sys"}


def violations(metadata):
    members = set(metadata["workspace_members"])
    found = []
    for pkg in metadata["packages"]:
        if pkg["id"] not in members or pkg["name"] == ALLOWED:
            continue
        for dep in pkg["dependencies"]:
            if dep["name"] in WINDOWS_CRATES:
                kind = f" ({dep['kind']})" if dep["kind"] else ""
                found.append(f"{pkg['name']} depends directly on {dep['name']}{kind}")
    return found


def main():
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    found = violations(json.loads(out))
    for line in found:
        print(f"::error::{line}; windows-rs belongs only in {ALLOWED}")
    if not found:
        print(f"depcheck: only {ALLOWED} depends on windows / windows-sys")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
