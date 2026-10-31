# Dependencies

One row per direct dependency of a workspace crate. A PR that adds a dependency adds its row here.
Sizes are release-build estimates until `cargo bloat` measures them.

| Crate | Used by | Pick | Why | Rejected alternatives | Size (est.) |
| --- | --- | --- | --- | --- | --- |
| `serde` 1.0 (`derive`, `rc`) | `cay-skill-api` | Deserialize the manifests; `rc` for `Arc<str>` ids | The standard; `toml` speaks it | Hand-written TOML walking (more code, no type checks) | under 0.1 MB; the derive runs at build time (est.) |
| `toml` 1.1 (`std`, `serde`, `parse`, `preserve_order`; `display` off) | `cay-skill-api` | Parse `skills/*.toml` | Current TOML spec, small; `preserve_order` keeps `[args]` in file order, which is the route line's order | `basic-toml` (maintenance mode); `toml_edit` (format-preserving, larger) | about 0.2 MB with `winnow` and `indexmap` (est.) |
| `thiserror` 2.0 | `cay-skill-api`, `cay-bench` | `ManifestError`, `SkillError`, `LexiconError` | No runtime cost; one derive per error enum | `anyhow` (an error type for apps, not an API); hand-written `Display` impls | 0 MB; a build-time derive (est.) |
| `crossbeam-channel` 0.5 | `cay-platform` | Channels for OS events | MPMC with `select!`, so `coord` can wait on many event sources at once with no idle wakeups; plain threads, no async runtime. Pulls in only `crossbeam-utils` | `std::sync::mpsc` (no `select!`); `tokio` channels (an async runtime); `flume` (no gain over crossbeam here) | under 0.1 MB with `crossbeam-utils` (est.) |
| `proptest` 1.12 (dev only; `std`, default features off) | `cay-bench` | Property tests of the eval metrics | Shrinks a failing input to a minimal case; default features off drops the fork, timeout and tempfile extras | `quickcheck` (weaker shrinking, no regex string strategies); hand-rolled random loops (no shrinking) | 0 MB in shipped binaries; a dev-dependency, never linked into a release build |
