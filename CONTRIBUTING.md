# Contributing to Cay

Thanks for helping. Read [CLAUDE.md](CLAUDE.md) first: it holds the rules every change follows,
whoever writes it. Then read `docs/architecture.md` for the part you touch.

## Pull requests

- One concern per PR, under about 400 changed lines unless it is generated code or a fixture refresh.
- Branch names are `<area>/<short-description>`, for example `core/scheduler-locks`.
- Fill in the PR template fully. A PR that touches a gated path shows its before/after latency row.
- Every bug fix lands with the test that reproduces it.
- Every user-visible change adds a line under `[Unreleased]` in `CHANGELOG.md`.
- Never edit the version anywhere but `VERSION`, and never create, move or delete a tag.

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
