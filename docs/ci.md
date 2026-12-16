# Continuous integration

One workflow, `.github/workflows/ci.yml`, runs on every pull request (and again when its title or description
is edited), on every push to `main` and on manual dispatch. It runs only the stages that have something to
check today; the rest are listed under [Deferred](#deferred) with what adds each one. Target: a PR's required
checks finish in 8 min wall clock or less (est.).

## Jobs

| Job (check name) | Runner | What it runs |
| --- | --- | --- |
| `lint-linux` | `ubuntu-24.04` | `cargo fmt --all --check`; `cargo clippy --all-targets --all-features -- -D warnings` on the platform-free crates (`cay-core`, `cay-skill-api`, `cay-platform`, `cay-bench`) for the Linux target |
| `test-portable` | `ubuntu-24.04` | `cargo test --all-features` on the same four crates and `cay-skills`, against `cay-platform`'s fakes. It proves they build and pass without Windows; it is not Linux support. `cay-bench`'s tests run the data generators, so they need Python (`python` or `python3`) |
| `clippy-windows` | `windows-2025` | `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `test-windows` | `windows-2025` | `cargo nextest run --workspace --all-features`, then `cargo test --workspace --all-features --doc`, because nextest does not run doctests |
| `gates` | `ubuntu-24.04` | the unit tests of `tools/ci` and of `tools/scrub` (docs/fixtures.md), then the data generators' tests (`training/`, which fail when `evals/router/commands.lock.json` or `evals/personal/personal.lock.json` does not match the inputs), then the gates below |

Every Cargo job passes `--all-features`: the `fakes` feature gates test targets (`required-features`), which
Cargo otherwise skips without a word. `nextest` fails a run that finds no tests.

`gates`, in order:

| Gate | Script | Fails when |
| --- | --- | --- |
| version | `tools/ci/versioncheck.py` | `VERSION` differs from `[workspace.package] version` |
| changelog | `tools/ci/changelog.py <base>` | `VERSION` differs from the base commit's and `CHANGELOG.md` has no `## [X.Y.Z] - YYYY-MM-DD` heading for it (a base without `VERSION` is not a release) |
| forbidden words | `tools/ci/forbidden_words.py <base> <head>` | a banned word (below) is in the PR title or description, a commit message, an added line or a changed path; the PR title, the `[Unreleased]` section or the section for `VERSION` contains a term from the `FORBIDDEN_WORDS` secret; or a commit message in `base..head` or the PR description contains `Co-Authored-By` or `Generated with` (only these two there; prose naming a tool is allowed) |
| signed commits | `tools/ci/signed_commits.py <base> <head>` | any commit in `base...head` is not reported verified by the compare API |
| windows-rs | `tools/ci/depcheck.py` | a workspace package other than `cay-platform-windows` depends directly (any kind) on `windows` or `windows-sys` |
| one `windows` | `cargo tree -d --depth 0 --target all` | two versions of the `windows` crate are in the tree |
| deny | `cargo deny check` | `deny.toml`: advisories, licences, bans, sources |

The commit range is the PR's base and head SHAs; on a push it is `before...after`, or the default branch
for a new branch or a manual run. `base..head` in `git log` and `base...head` in the compare API are the same
commits: those reachable from the head and not from the base.

**Banned words.** `tools/ci/banned_words.sha256` holds one salted SHA-256 per word that must never enter the repo, so the list needs no secret and doesn't name the words. The check covers the PR title and description, every commit message, every added line and every changed path. To add a word, add its `forbidden_words.banned_hash` value.

**Forbidden words.** `FORBIDDEN_WORDS` is an Actions secret holding one term per line (internal names, the
maintainer's personal email addresses, tool names). The terms are private: a hit names the source, never the
term. Matching is case-insensitive on whole words or phrases, and a term joined to a word by `_` or `.` (as in
`acme_web.compose`, `ACME.md` or `acme.ai`) is part of an identifier, file name or domain and does not match.
When the secret is unset (a fork PR, or not configured yet) the word list is skipped with a warning annotation;
the attribution patterns are not secret, live in the script and are always checked.

The scripts are Python 3.12, standard library only. Run them locally from the repo root:
`python -m unittest discover -s tools/ci -p "test_*.py"`, then each script as in the table (set
`FORBIDDEN_WORDS`, `PR_TITLE` and `PR_BODY` in the environment to check those).

## Website-only changes

The `changes` job looks at the changed files. When all of them are under `website/`, `lint-linux`, `test-portable`, `clippy-windows`, `test-windows` and the Cargo steps of `gates` are skipped. The rest of `gates` still runs. A skipped job counts as passing for a required check, so website PRs don't get stuck.

PRs that qualify then merge by themselves: `website-automerge` runs after `ci` passes and squash-merges an open, non-draft PR from this repo by `CoPrime69` if every changed file is under `website/`, no commits landed since that CI run, and every other check on the commit passed. Otherwise it logs why and leaves the PR alone. A merge made with `GITHUB_TOKEN` doesn't start workflows on `main`, so `ci` doesn't run for that commit. Vercel still deploys it through its GitHub app.

## The `package` workflow

`package.yml` builds the installer and the zip, checks their size and tries the installer on the runner
([release.md](release.md)). It runs by hand, and on a pull request that changes the packaging or `VERSION`.
It is not a required check.

## Required checks

The `main` ruleset matches checks by name, so these five job ids are the required checks:

- `lint-linux`
- `test-portable`
- `clippy-windows`
- `test-windows`
- `gates`

Renaming, adding or removing one is a Tier A PR whose description includes the ruleset change: add
`test-portable` to the ruleset when this workflow lands, or no PR waits for it.

## Timings

Wall clock is the run's creation to its last job's end (GitHub's `run_duration_ms`), so it includes queueing.
Measured on five consecutive manual-dispatch runs on 31 Oct 2026, on a scratch branch holding this workflow and
these scripts on top of the `cay-platform` traits and fakes (one dependency, `crossbeam-channel`; 66 tests, all in
memory). They are a floor, not a real test of the budget above.

| Run | Wall clock | `lint-linux` | `test-portable` | `clippy-windows` | `test-windows` | `gates` |
| --- | --- | --- | --- | --- | --- | --- |
| [41188593342](https://github.com/CoPrime69/cay/actions/runs/41188593342) | 51 s | 24 s | 20 s | 46 s | 43 s | 21 s |
| [41188659119](https://github.com/CoPrime69/cay/actions/runs/41188659119) | 53 s | 18 s | 22 s | 36 s | 49 s | 20 s |
| [41188724166](https://github.com/CoPrime69/cay/actions/runs/41188724166) | 52 s | 22 s | 21 s | 36 s | 47 s | 21 s |
| [41188785799](https://github.com/CoPrime69/cay/actions/runs/41188785799) | 67 s | 24 s | 26 s | 39 s | 52 s | 22 s |
| [41188861221](https://github.com/CoPrime69/cay/actions/runs/41188861221) | 83 s | 17 s | 20 s | 79 s | 50 s | 19 s |

## Pinned actions

Every action is pinned to a full commit SHA with its tag in a comment, and a pin moves only to a release that is
at least 14 days old. Bump pins by hand in their own PR: resolve the tag with
`gh api repos/<owner>/<repo>/git/ref/tags/<tag>` (and `git/tags/<sha>` for an annotated tag).

| Action | Pin | Why it is trusted |
| --- | --- | --- |
| `actions/checkout` | v7.0.1 | GitHub's own; `persist-credentials: false` everywhere |
| `Swatinem/rust-cache` | v2.9.2 | the standard Rust cache (registry and target); sees no secrets |
| `taiki-e/install-action` | v2.87.29 (immutable release) | installs `cargo-nextest@0.9.148` and `cargo-deny@0.20.2` as prebuilt binaries checked against the SHA-256 in the pinned commit's manifests; sees no secrets |

The Rust toolchain comes from `rust-toolchain.toml` through the runner's own `rustup`
(`rustup toolchain install --no-self-update`), with no third-party action.

## Deferred

| Stage | Added with | Why not now |
| --- | --- | --- |
| `cargo xwin check` of the Windows crates from Linux | not added while `windows-2025` builds them directly | the Windows jobs already compile them |
| `ext-test` (Playwright), path-filtered | `extension/` | no extension yet. It must always start and exit green in seconds when its paths are unchanged, so it can be required |
| `eval-router` (100 dev utterances through the model router), path-filtered | the model router's fine-tune and a CPU `llama-server` | `cay-bench eval-router` (docs/evals.md) scores it on a machine with a model, but CI has no merged model to download yet. Same always-report rule as `ext-test` |
| Size gate job (`cay-bench size`, docs/evals.md; `size-ok` label) | the first real code in `cay.exe` | the command and its baseline exist, but an empty `main` has no size to guard. The job must read the baseline from the base commit, or a PR could raise it and skip the label |
| Import-table check on `cay-stt.exe` and `cay-bridge.exe` (no `ws2_32`, `winhttp`, `wininet`, `dnsapi`, `secur32`, `schannel`) and the `ureq`-only-in-`net` check | the first code in each binary | both binaries are empty |
| Sharded nextest (`build-windows` + `nextest archive` + 3 `--partition` shards) | `test-windows` passing 4 min (est.) | nothing to shard; one job is cheaper |
| `cache.yml` (refill `main`'s cache) | the first `windows-rs` build | the only dependency is `crossbeam-channel`; the push-to-`main` run saves a cache meanwhile |
| Tested-tree reuse on `main` (`tested-tree-<tree SHA>` artifact) | `cache.yml` | `main` runs take about a minute today (see [Timings](#timings)) |
| `nightly.yml` (full router evaluation, `cargo audit`, speech clips, `release-dbg`) | the first models | nothing to run nightly; `cargo deny` checks advisories on every PR |
| `release.yml` (tag, notes, `--latest`) | enough releases to be worth it | releases are cut by hand from `package`'s files ([release.md](release.md)) |
| Re-run guard (refuse a third attempt on one SHA), flake marking | the first tests that touch the OS | the only tests run in memory against `cay-platform`'s fakes, and nothing in them waits on a timer or another thread |
| Log-content check, duplicate-figure docs check, `docs` stage, dependency counts, micro-benchmarks | the code each one checks | no logs, figures in `docs/` tables or benchmarks to check yet |

## Troubleshooting

- **A run is stuck "running" or "queued".** Cancel it in the Actions tab; if it stays, a new commit on `main`
  clears it.
- **Superseded runs.** A new push to a PR, or an edit of its title or description, cancels that PR's older run;
  every other run has its own concurrency group, so runs on `main` are never cancelled.
- **`signed commits` failed.** The commit was made off the maintainer's laptop or without its SSH signing key.
  Force-pushing is forbidden, so re-create the branch from signed commits and open a new PR.
- **`forbidden words` names a commit.** Its message has a `Co-Authored-By` or `Generated with` line. Force-pushing
  is forbidden, so re-create the branch with a clean message (as for an unsigned commit) and open a new PR.
- **`forbidden words` names a source but no term.** The term is in the private `FORBIDDEN_WORDS` secret; check
  that source (the PR title or the changelog section) against it.
- **`changelog` failed on a release PR.** Rename `## [Unreleased]` to `## [X.Y.Z] - YYYY-MM-DD` with the new
  `VERSION`, and add a new empty `## [Unreleased]` above it.
- **Never re-run a failed job to green**; fix or quarantine the test in its own PR.
