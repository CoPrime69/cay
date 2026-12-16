# Contributing to Cay

Thanks for helping. Before you change something, read the part of `docs/architecture.md` that
covers it: that file describes what is built and the rules the code follows.

Cay is in early development, so some paths named below (`extension/`) arrive with the first pull
request that needs them.

## How we work

- Think first. Write down your assumptions in the issue or the PR. If a task can be read two ways,
  say so and ask instead of quietly picking one. If something is unclear, stop and ask.
- Write the simplest code that works. No speculative features, no abstractions for code used once,
  no options nobody asked for.
- Keep changes surgical. Touch only what the task needs, match the surrounding style, and leave
  neighbouring code alone. Remove what your own change made unused; point out other dead code
  instead of deleting it.
- Make the goal checkable. Turn the task into checks first (a failing test that should pass, a
  number that should drop), and finish when every check passes.
- Extend an existing module before adding a new one, and do not add a second helper that does what
  one already does.

## Hard rules

These hold for every change. The PR template's "Risk" section asks which of them a PR comes near.

- Under 1 s per Cay-controlled step on the baseline laptop.
- At most 2 GB of system RAM for Cay and all its models, peak private commit, in every state. VRAM
  is not counted.
- Cay goes Dormant after 5 minutes idle, and at once when a game starts, with zero idle wakeups
  while Dormant.
- Nothing async, no C++, no WebView and no ONNX Runtime in `cay.exe`. `windows-rs` is used only in
  `crates/cay-platform-windows`.
- No cloud model but the opt-in cloud speech of ADR-0026 and the opt-in planner of ADR-0027, no
  telemetry, and no network call except those, model downloads, update checks and the skills' own
  APIs. Nothing else a user says, types, reads or sees leaves the PC, and none of it enters a log.
- Anything sent as the user (a message, an email, a post) is shown in full and sent only on
  "send it"; "yes" never confirms a send. Pay, buy and login buttons are never clicked. Deletes go
  to the Recycle Bin.
- The executor, not the model, decides supervision and provenance. Page text can never add a skill
  or a recipient to a plan.
- Never hold the `input` lock across a model call, and never retry a step with a side effect.
- Worker threads never create or touch a window. Shell COM runs on STA worker threads and UI
  Automation on its own MTA thread; the UI thread never waits on a worker.
- Every file a skill creates follows the write rule in `docs/architecture.md` section 3: staged,
  then renamed without replacing an existing file.
- Training data is public or synthetic only.
- Every unmeasured number is marked "(est.)".
- Read the source only of MIT, Apache or BSD projects. Study GPL projects only by their behaviour
  (demos, screenshots, release notes).

## Pull requests

- One concern per PR, under about 400 changed lines unless it is generated code or a fixture
  refresh.
- Fill in the PR template. A PR that changes a step under the 1 s budget pastes that step's
  before/after timing from the latency log or the bench.
- Every bug fix comes with a test that reproduces it, in the same PR.
- A flaky test is fixed or quarantined in its own PR, with an issue. Never re-run CI just to get a
  green result.
- A decision that shapes the design gets an ADR in `docs/adr/` (copy `0000-template.md`) before
  the work starts, and the PR links it.
- Every user-visible change adds a line under `[Unreleased]` in `CHANGELOG.md`, which follows
  [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
- The version lives only in `VERSION`.
- Never create, move or delete tags. Releases are cut by CI from a `release: X.Y.Z` PR that updates
  `VERSION` and `CHANGELOG.md`.
- Never commit to `main` and never force-push. Work on a branch named `<area>/<short-description>`,
  for example `core/scheduler-locks`.
- Commits must be signed.
- Keep personal data and private notes out of the repository. Fixtures and examples use
  placeholders, never real names, accounts or recordings.

## Dependencies

A new crate needs a written reason, the alternatives rejected, its size delta from `cargo bloat`,
and a row in `docs/deps.md`. Allowed licences are listed in `deny.toml`; `cargo deny check` must pass.

## Adding a skill

A skill is a TOML manifest under `skills/` plus a Rust type implementing `Skill` in `cay-skills`,
with fixtures and tests. `docs/skills.md` walks through it.

## Adding a site adapter

An adapter lives in `extension/adapters/<site>/`: its selectors, the adapter, `verify.ts` and
fixtures. Fixtures are synthetic pages, never real snapshots (`tools/scrub` turns a snapshot into
one). Every `verify.ts` is Tier A: the maintainer reviews it in full.

## Code of conduct

This project follows the [Contributor Covenant 2.1](CODE_OF_CONDUCT.md).
