"""Fail if VERSION changed against a base commit and CHANGELOG.md lacks `## [X.Y.Z] - YYYY-MM-DD` for it.

Usage: changelog.py <base-commit> (a commit or ref present in the local clone).
"""

import datetime
import re
import subprocess
import sys
from pathlib import Path


def check(old_version, new_version, changelog):
    # No VERSION at the base means the file is being introduced, not a release being cut.
    if old_version is None or old_version == new_version:
        return []
    heading = re.search(rf"^## \[{re.escape(new_version)}\] - (\S+)[ \t]*$", changelog, re.MULTILINE)
    if heading is None:
        return [f"VERSION changed to {new_version} but CHANGELOG.md has no '## [{new_version}] - YYYY-MM-DD' heading"]
    date = heading.group(1)
    try:
        if not re.fullmatch(r"\d{4}-\d{2}-\d{2}", date):
            raise ValueError
        datetime.date.fromisoformat(date)
    except ValueError:
        return [f"CHANGELOG.md heading for {new_version} has an invalid date: {date}"]
    return []


def resolve_commit(ref, cwd=None):
    """The full SHA of `ref`. Raises if `ref` is empty or not a commit, so a bad range fails the gate."""
    return subprocess.run(["git", "-C", cwd or ".", "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}"],
                          check=True, capture_output=True, text=True).stdout.strip()


def base_version(base, cwd=None):
    """VERSION at `base`, or None if that commit has no VERSION. Raises if `base` is not a commit."""
    commit = resolve_commit(base, cwd)
    shown = subprocess.run(["git", "-C", cwd or ".", "show", f"{commit}:VERSION"], capture_output=True, text=True)
    return shown.stdout.strip() if shown.returncode == 0 else None


def main():
    old = base_version(sys.argv[1])
    new = Path("VERSION").read_text(encoding="utf-8").strip()
    errors = check(old, new, Path("CHANGELOG.md").read_text(encoding="utf-8"))
    for line in errors:
        print(f"::error::{line}")
    if not errors:
        print(f"changelog: VERSION {old} -> {new}, ok")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
