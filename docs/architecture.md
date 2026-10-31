# Cay architecture

This file describes Cay as built. It grows in the same PR as the code it describes; a PR that
changes behaviour without updating its section here is not merged.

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
| `cay-platform-windows` | The only crate that calls Windows APIs |
| `cay-app` | `cay.exe` |
| `cay-bridge` | Chrome native-messaging host |
| `cay-stt` | Speech worker |
| `cay-bench` | Bench runner and evals, never shipped |
| `tools/cay-sign` | Update-manifest signing |

Dependency direction: `cay-skill-api` → `cay-platform`; `cay-core` and `cay-skills` → both;
`cay-platform-windows` → `cay-platform`; `cay-app` → everything. `cay-stt` depends on no workspace
crate; its pipe protocol is implemented on both sides against a shared fixture file.
