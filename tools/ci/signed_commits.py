"""Fail if any commit in base...head is not reported as verified by GitHub.

Usage: signed_commits.py <base> <head>, with GITHUB_REPOSITORY and GITHUB_TOKEN in the environment.
Uses the compare API, which lists the commits reachable from head and not from base.
"""

import json
import os
import sys
import urllib.request

PER_PAGE = 100


def unverified(commits):
    bad = []
    for c in commits:
        v = c["commit"].get("verification")
        if v is None:
            bad.append(f"{c['sha'][:7]} (no verification data)")
        elif not v["verified"]:
            bad.append(f"{c['sha'][:7]} ({v['reason']})")
    return bad


def fetch_commits(repo, base, head, get_json):
    commits, page = [], 1
    while True:
        url = f"https://api.github.com/repos/{repo}/compare/{base}...{head}?per_page={PER_PAGE}&page={page}"
        batch = get_json(url)["commits"]
        commits.extend(batch)
        if len(batch) < PER_PAGE:
            return commits
        page += 1


def github_get_json(url):
    req = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.load(resp)


def main():
    base, head = sys.argv[1], sys.argv[2]
    commits = fetch_commits(os.environ["GITHUB_REPOSITORY"], base, head, github_get_json)
    bad = unverified(commits)
    for line in bad:
        print(f"::error::commit {line} is not verified; sign it on the maintainer's laptop")
    if not bad:
        print(f"signed_commits: {len(commits)} commit(s) in {base[:12]}...{head[:12]}, all verified")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
