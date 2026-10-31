# Cay architecture

This file describes Cay's architecture: what is built, and the rules the code must follow before it
exists. It grows in the same PR as the code it describes; a PR that changes behaviour without
updating its section here is not merged.

## 1. Processes

One small resident Rust process, `cay.exe`, owns the island, the hotkey, the rules router, the
scheduler, memory and the ModelManager. Heavy work runs in child processes that exist only while
needed: one `llama-server` per loaded model and the speech worker `cay-stt`. Chrome starts
`cay-bridge`, one per profile, which connects to `cay.exe`. Every child Cay starts is bound to it
by a Windows job object, so no child outlives it.

## 2. Crates

| Crate | Role |
| --- | --- |
| `cay-platform` | OS traits and plain types; in-memory fakes behind `fakes` |
| `cay-skill-api` | The contributor API: `Skill`, `Manifest`, `Plan`, `Card` |
| `cay-core` | Routing, scheduling, execution, safety, models, memory; no OS code |
| `cay-skills` | Built-in skills |
| `cay-platform-windows` | The only crate that depends on `windows` or `windows-sys` |
| `cay-app` | `cay.exe` |
| `cay-bridge` | Chrome native-messaging host |
| `cay-stt` | Speech worker |
| `cay-bench` | Bench runner and evals, never shipped |
| `tools/cay-sign` | Update-manifest signing |

Dependency direction: `cay-skill-api` → `cay-platform`; `cay-core` and `cay-skills` → both;
`cay-platform-windows` → `cay-platform`; `cay-app` → `cay-core`, `cay-skills`, `cay-skill-api`,
`cay-platform` and `cay-platform-windows`; `cay-bridge` → `cay-platform` and `cay-platform-windows`
(its `ipc` and `process_info` features only); `cay-bench` → `cay-core` (with `bench`) and
`cay-platform`; `tools/cay-sign` → `cay-platform-windows` (its `crypto` feature only). `cay-stt`
depends on no workspace crate; its pipe protocol is implemented on both sides against a shared
fixture file.

## 3. Write rule

Every file a skill creates is written to `.<name>.cay-partial` in the target folder, flushed, then
renamed with `MoveFileExW(…, MOVEFILE_WRITE_THROUGH)` and never with `MOVEFILE_REPLACE_EXISTING`.
On `ERROR_ALREADY_EXISTS` the rename tries `name (2)`, `name (3)` and so on, so an existing file is
never overwritten and a stopped or failed write leaves no half file under the real name. At start,
Cay deletes the `*.cay-partial` files its undo log recorded as in flight. Cay's own state files use
the same staging and rename, with replace allowed because they are Cay's.

## 4. Skill manifests

Each skill's supervision comes from its TOML manifest under `skills/` (composites under
`skills/chains/`), never from the model. `cay-skill-api::manifest` holds the schema and its rules;
docs/skills.md lists every field.

- **Validation.** `Manifest::validate` checks the rules one file can decide; `ManifestSet::new`
  checks the rest: unique ids and shorts, and every composite step resolved against the set, so a
  composite's class is the highest of its steps' classes and the class rules (`trigger_ok`,
  `chainable`, `drafts`) are checked against it.
- **Classes.** `drafts = true` is allowed only on `external_send`, so text Cay writes always reaches
  a "send it" card. Generic clicks and keystrokes are `runtime`: the classifier decides each action,
  so they are never chainable, never `trigger_ok` and never a composite step.
- **Loading.** `ManifestSet::load_dir` fails on the first bad file. It is the CI and test loader
  (`tests/skills.rs` validates the whole shipped set); the runtime loader in `cay-core`, which skips
  a bad file and says so, is not built yet.
