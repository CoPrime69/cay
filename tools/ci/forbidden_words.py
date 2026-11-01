"""Fail on a forbidden word in the PR title or changelog, or on an attribution line in commits or the PR body.

Usage: forbidden_words.py <base> <head> (commits present in the local clone).

Word list: the FORBIDDEN_WORDS secret (one term per line), checked in PR_TITLE (env, empty outside pull requests),
the [Unreleased] section and the section for VERSION. The terms are private and never printed; when the secret
is unset (a fork PR, or not configured) this check is skipped with a warning.
Attribution: only ATTRIBUTION, checked in every commit message in base..head and in PR_BODY (env).
Banned words: tools/ci/banned_words.sha256 holds one salted SHA-256 per word, so the words stay out of the repo and
need no secret. They are checked in PR_TITLE, PR_BODY, every commit message, every added line and every changed path
in base..head, as whole lowercase runs of letters and digits, alone and with the next run joined on.
Matching is case-insensitive on whole words or phrases. A term joined to a word by `_` or `.` is part of an
identifier, file name or domain (`acme_web.compose`, `ACME.md`, `acme.ai`) and does not match.
"""

import hashlib
import os
import re
import subprocess
import sys
from pathlib import Path

from changelog import resolve_commit

ATTRIBUTION = ["co-authored-by", "generated with"]
BANNED_SALT = "cay-banned:"
BANNED_FILE = Path(__file__).with_name("banned_words.sha256")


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


def banned_hash(word):
    return hashlib.sha256((BANNED_SALT + word.lower()).encode()).hexdigest()


def load_banned():
    path = Path(os.environ.get("BANNED_FILE", BANNED_FILE))
    return {line.strip() for line in path.read_text(encoding="utf-8").splitlines() if line.strip()}


def has_banned(banned, text):
    """Whether text holds a banned word, in any case, inside identifiers and domains, or split as two words."""
    runs = re.findall(r"[a-z0-9]+", text.lower())
    words = runs + [a + b for a, b in zip(runs, runs[1:])]
    return any(banned_hash(word) in banned for word in words)


def added_text(base, head):
    """Every added line and changed path in base..head."""
    diff = subprocess.run(["git", "diff", "--unified=0", "--no-color", resolve_commit(base), resolve_commit(head)],
                          check=True, capture_output=True, encoding="utf-8", errors="replace").stdout
    keep = ("+", "rename to ", "copy to ", "diff --git")
    return "\n".join(line for line in diff.splitlines() if line.startswith(keep))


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
    banned = load_banned()
    scanned = {"PR title": os.environ.get("PR_TITLE", ""), **attribution,
               "the diff": added_text(sys.argv[1], sys.argv[2])}
    for name, text in scanned.items():
        if has_banned(banned, text):
            print(f"::error::{name} contains a banned word (tools/ci/banned_words.sha256)")
            failed = True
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
