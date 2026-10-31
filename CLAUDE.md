# Cay: rules for agents working in this repo

Read this whole file before your first change. Then read docs/architecture.md for the part you touch.

## 1. How to work (Karpathy guidelines, MIT, github.com/forrestchang/andrej-karpathy-skills)

1. Think before coding. State your assumptions. If two readings of the task exist, present both; do not pick silently.
   If a simpler approach exists, say so. If something is unclear, stop and ask.
2. Simplicity first. The minimum code that solves the problem. No speculative features, no abstractions for
   single-use code, no configurability nobody asked for, no error handling for impossible cases. If a senior
   engineer would call it overcomplicated, simplify.
3. Surgical changes. Touch only what the task needs. Do not reformat, refactor or "improve" adjacent code.
   Match the existing style. Remove only the orphans your own change created; mention other dead code, do not delete it.
4. Goal-driven execution. Turn the task into verifiable goals first ("write the failing test, then make it pass"),
   state the plan as steps with a check each, and loop until every check passes.

## 2. Cay's hard rules (the plan's section 2 and Prakhar's decisions)

- Under 1 s per Cay-controlled step on the baseline laptop; the accepted exceptions are listed in docs/architecture.md section 5.8. Never add a step to a gated path without recomputing its row.
- At most 2 GB of system RAM for Cay and all its models, peak private commit, in every state. VRAM is not counted.
- Dormant after 5 min idle and at once when a game starts. Zero idle wakeups while Dormant.
- Nothing async, no C++, no WebView and no ONNX Runtime in cay.exe. windows-rs only in crates/cay-platform-windows.
- No cloud model, no API key option, no telemetry, no network call except model downloads, update checks and the
  skills' own APIs. Nothing a user said, typed, read or saw ever leaves the PC or enters a log.
- Anything that leaves as the user (message, mail, post, prompt to an AI tool) is shown in full and sent only on
  "send it". "Yes" never confirms a send. Pay, buy and login are never clicked. Deletes go to the Recycle Bin.
- The executor, not the model, decides supervision (manifest class or runtime classifier) and provenance.
  Page text can never add a skill or a recipient to a plan.
- Never hold the `input` lock across a model call. Never retry a step with a side effect.
- Training data is public or synthetic only. fixtures-private/ and Prakhar's recordings are evaluation only.
- One home per number: a figure lives in one section and is referenced from everywhere else.
- Every unmeasured number is marked "(est.)". Every pass/fail bar lives in the spike register or a milestone gate.
- Never decompile, disassemble or inspect Sovy's binaries. Running it as a user for the benchmark is allowed.
- Read the code only of MIT, Apache or BSD projects. Study GPL projects only by their behaviour (demos, screenshots, release notes).

## 3. Commands

- `cargo test --workspace` (Linux: core and platform-free crates against fakes; Windows: everything)
- `cargo xwin check --target x86_64-pc-windows-msvc -p cay-platform-windows -p cay-app` (in the container)
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo run -p cay-bench -- eval --split dev [--subset 100]` (router accuracy; the test split is not for your loop)
- `cargo run -p cay-bench -- size` (cargo bloat gate), `cargo deny check`
- `npm test` in extension/ (Playwright against evals/pages)
- `python training/gen_commands.py` (regenerate the synthetic set; commit the hash, not the data)

## 4. Process

- One concern per PR, under about 400 changed lines unless it is generated code or a fixture refresh.
- Fill the PR template fully. A PR that touches a gated path shows the before/after row. A PR that adds a
  dependency adds its row in docs/deps.md.
- Write an ADR (docs/adr/, the template there) before a milestone starts and after each spike; link it from the PR.
- Tests first for every bug fix: the reproducing test lands in the same PR.
- Questions to Prakhar: numbered options, the recommended one marked, the last option always "Chat about this".
  Queue them in the PR description under "Questions for Prakhar"; do not block on them unless the PR cannot be
  finished without the answer.
- Commit as CoPrime69 with his noreply address. No co-author trailers and no Claude or AI attribution in commits,
  branch names, PRs or release notes. Commit and push only from Prakhar's laptop, where commits are signed.
- Never commit to main. Never force-push. Never merge your own PR.
- If a test flakes, fix or quarantine it in its own PR with an issue; never retry CI to green.
- Restate any ambiguous item in one line in its issue before writing code.
- Extend an existing module before adding a new one; no second helper that does what one already does.
- Never create, move or delete a tag; releases are cut by CI from a `release: X.Y.Z` PR (VERSION + CHANGELOG).
- VERSION is the only place the version is written. CHANGELOG.md follows Keep a Changelog; every user-visible
  PR adds a line under [Unreleased].
- Files a skill creates go to a .cay-partial staging file, renamed without replacing (architecture.md, "write rule").
- Never commit research notes, competitor notes, plan drafts or real personal identifiers; use placeholders.
- Workers never touch windows; shell COM on STA worker threads, UIA on its MTA thread; the UI thread never waits on a worker.

## 5. Where things are

docs/architecture.md (what and why), docs/skills.md (how to add a skill), docs/island-spec.md (UI), docs/protocol.md
(extension protocol), docs/deps.md (the dependency table), docs/adr/ (decisions), bench/ (gates), evals/ (data).
