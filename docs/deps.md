# Dependencies

One row per direct dependency of a workspace crate. A PR that adds a dependency adds its row here.
Sizes are release-build estimates until `cargo bloat` measures them.

| Crate | Used by | Pick | Why | Rejected alternatives | Size (est.) |
| --- | --- | --- | --- | --- | --- |
| `serde` 1.0 (`derive`, `rc`) | `cay-skill-api` | Deserialize the manifests; `rc` for `Arc<str>` ids | The standard; `toml` speaks it | Hand-written TOML walking (more code, no type checks) | under 0.1 MB; the derive runs at build time (est.) |
| `toml` 1.1 (`std`, `serde`, `parse`, `preserve_order`; `display` off) | `cay-skill-api` | Parse `skills/*.toml` | Current TOML spec, small; `preserve_order` keeps `[args]` in file order, which is the route line's order | `basic-toml` (maintenance mode); `toml_edit` (format-preserving, larger) | about 0.2 MB with `winnow` and `indexmap` (est.) |
| `thiserror` 2.0 | `cay-skill-api` | `ManifestError` | No runtime cost; one derive per error enum | `anyhow` (an error type for apps, not an API); hand-written `Display` impls | 0 MB; a build-time derive (est.) |
