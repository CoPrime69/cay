"""Fail on a forbidden word in the PR title or changelog, or on an attribution line in commits or the PR body.

Usage: forbidden_words.py <base> <head> (commits present in the local clone).

Word list: the FORBIDDEN_WORDS secret (one term per line), checked in PR_TITLE (env, empty outside pull requests),
the [Unreleased] section and the section for VERSION. The terms are private and never printed; when the secret
is unset (a fork PR, or not configured) this check is skipped with a warning.
Attribution: only ATTRIBUTION, checked in every commit message in base..head and in PR_BODY (env).
Matching is case-insensitive on whole words or phrases. A term joined to a word by `_` or `.` is part of an
identifier, file name or domain (`acme_web.compose`, `ACME.md`, `acme.ai`) and does not match.
"""

import os
import re
import subprocess
import sys
from pathlib import Path

from changelog import resolve_commit

ATTRIBUTION = ["co-authored-by", "generated with"]


def load_terms(text):
    terms = []
    for line in text.splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            terms.append(" ".join(line.lower().split()))
    return terms


def find(terms, text):
    hits = []
    for term in terms:
        pattern = r"\s+".join(re.escape(word) for word in term.split())
        if re.search(rf"(?<!\w)(?<!\w\.){pattern}(?!\w|\.\w)", text, re.IGNORECASE):
            hits.append(term)
    return hits


def changelog_sections(changelog, version):
    sections = re.split(r"^(?=## )", changelog, flags=re.MULTILINE)
    wanted = ("## [Unreleased]", f"## [{version}]")
    return "".join(s for s in sections if s.startswith(wanted))


def commit_messages(base, head):
    """{"commit <short sha>": message} for every commit reachable from head and not from base."""
    commits = f"{resolve_commit(base)}..{resolve_commit(head)}"
    log = subprocess.run(["git", "log", "-z", "--format=%h%n%B", commits],
                         check=True, capture_output=True, encoding="utf-8").stdout
    entries = (entry.partition("\n") for entry in log.split("\0") if entry)
    return {f"commit {sha}": message for sha, _, message in entries}


def main():
    terms = load_terms(os.environ.get("FORBIDDEN_WORDS", ""))
    attribution = {"PR body": os.environ.get("PR_BODY", ""), **commit_messages(sys.argv[1], sys.argv[2])}
    failed = False
    if terms:
        version = Path("VERSION").read_text(encoding="utf-8").strip()
        sources = {
            "PR title": os.environ.get("PR_TITLE", ""),
            "CHANGELOG.md": changelog_sections(Path("CHANGELOG.md").read_text(encoding="utf-8"), version),
        }
        for name, text in sources.items():
            if find(terms, text):
                print(f"::error::{name} contains a term from the FORBIDDEN_WORDS secret")
                failed = True
    else:
        print("::warning::FORBIDDEN_WORDS is empty (fork PR or secret not set); the word list was not checked")
    for name, text in attribution.items():
        for term in find(ATTRIBUTION, text):
            print(f"::error::{name} contains '{term}'; attribution lines are not allowed")
            failed = True
    if not failed:
        print(f"forbidden_words: clean ({len(terms)} terms; {len(attribution) - 1} commit(s) and the PR body "
              "checked for attribution)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
