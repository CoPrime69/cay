"""Fail unless VERSION equals [workspace.package] version in Cargo.toml.

VERSION is the only place the version is written; Cargo cannot read a file, so CI enforces the copy.
"""

import sys
import tomllib
from pathlib import Path


def check(version_text, cargo_toml_text):
    version = version_text.strip()
    cargo = tomllib.loads(cargo_toml_text).get("workspace", {}).get("package", {}).get("version")
    if cargo is None:
        return ["Cargo.toml has no [workspace.package] version"]
    if cargo != version:
        return [f"VERSION is {version} but [workspace.package] version is {cargo}"]
    return []


def main():
    errors = check(Path("VERSION").read_text(encoding="utf-8"), Path("Cargo.toml").read_text(encoding="utf-8"))
    for line in errors:
        print(f"::error::{line}")
    if not errors:
        print("versioncheck: VERSION matches Cargo.toml")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
