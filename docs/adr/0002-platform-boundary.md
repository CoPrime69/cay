# ADR-0002: OS access only through the `cay-platform` traits; `windows-rs` only in `cay-platform-windows`

- Status: proposed
- Date: 2026-10-31
- Deciders: Prakhar (sign-off), M0 coordinating agent (draft)
- Spike: none

## Context

v1 is Windows-only, but a Linux backend is planned about three months after release, and agents need to
build and test most of Cay without a Windows desktop (plan sections 3.11 and 12). If Win32 types leak into
the core, the Linux port becomes a rewrite and the core's tests need a real desktop.

## Options

1. **A `cay-platform` crate of traits and plain types only, with in-memory fakes behind a `fakes` feature;
   one implementation crate, `cay-platform-windows`, the only crate allowed to depend on `windows` or
   `windows-sys`; the core asks `capabilities()` instead of using `cfg`** (recommended). Cost: one trait
   indirection per OS call and a fake per trait. Latency: a virtual call, negligible against the OS call
   itself (est.). RAM: none beyond code (est.). Risk: a fake drifts from the real behaviour.
   Reversibility: easy to widen a trait later (est. hours each).
2. **`cfg(windows)` modules inside `cay-core`**. Cost: cheaper today, but every Linux change touches the
   core. Latency and RAM: as option 1 (est.). Risk: the core's tests need Windows. Reversibility: weeks
   once the code has grown (est.).
3. **Cross-platform crates per service** (`enigo`, `winit`, `trash`, `keyring`). Cost: a dependency per
   service. Latency and RAM: not estimated. Risk: each brings its own message loop, input path or undo
   model that Cay must own itself (plan section 11.1's "crates to avoid"). Reversibility: days per crate
   (est.).

## Decision

Option 1. No `HWND`, COM type or `HRESULT` appears in a `cay-platform` signature; errors are the
plain `PlatformError` enum, with any other OS failure carried as its numeric code (its variants are
listed in design section 15.1); OS events arrive as channel messages, never callbacks on OS threads.
The real `Platform` value is built only from `cay-app`'s `main.rs`; tests build one from the fakes.
CI enforces the dependency rule with a `cargo metadata` check (design section 10.3).

## Consequences

- Easier: `cay-core` builds and tests on any OS against the fakes; a Linux backend is a new crate.
- Harder: every new OS feature first needs a trait method and a fake; the fakes must match the real
  behaviour, which the platform crate's tests on the Windows runner check.
- Must stay true: no OS type appears in a `cay-platform` signature, and the core asks
  `capabilities()` instead of using `cfg`; only `cay-platform-windows` depends on
  `windows`/`windows-sys`; `cay-stt` declares its one `psapi` function by hand, without either crate,
  and that file is the named exception to OS access through the traits; `cay-bridge` and
  `tools/cay-sign` reach Win32 only through that crate's `ipc`, `process_info` and `crypto` features.
- `docs/architecture.md` section 2 states the crate dependency direction.

## Questions for Prakhar

None.
