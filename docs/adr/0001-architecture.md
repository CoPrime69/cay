# ADR-0001: One small resident Rust process, model children per loaded model, a Chrome extension with a bridge, and the cheapest-route-first ladder

- Status: proposed
- Date: 2026-10-31
- Deciders: CoPrime69 (sign-off)
- Spike: none; three M0 spikes measure the numbers this rests on: S1 (speech decode time), S5
  (router decode and prompt rates) and S21 (memory in every state, including the CUDA host commit
  per child), with results under `bench/results/m0/`

## Context

Cay must act in under 1 s per step on the baseline laptop, stay within 2 GB of system RAM for itself
and its models in every state, hold no model while idle or while a game runs, and send nothing a user
says, types or sees anywhere but the services they ask Cay to use. It also has to fit the installer
size limit and be buildable by contributors.

## Options

1. **One resident Rust process (`cay.exe`) with plain threads and a Win32 message loop; every model in
   its own child (`llama-server` per model, `cay-stt` for CPU audio work), spawned and killed by Cay and
   bound to it by job objects; a Chrome MV3 extension reached through a native-messaging bridge; routing
   by a rules layer (L0) first and a small grammar-constrained model (L2) only when rules miss**
   (recommended). Cost: the most hand-written Win32 code. Latency: rules paths ~0.07 s typed, model paths
   ~0.40 s typed (est.). RAM: Dormant ≤50 MB, Active on the top GPU tier 0.98–1.61 GB (est.). Risk:
   a crash in native code is isolated in the child; job objects free all VRAM when a child or
   `cay.exe` dies. Reversibility: low cost to swap a child's runtime (est. days), high cost to change
   the process model (est. weeks).
2. **Models in process** (llama.cpp through `llama-cpp-2`). Cost: C++ in the main exe, against the
   no-C++ hard rule. Latency: saves a loopback hop (~1 ms, est.). RAM: the resident process carries the
   runtime (not estimated). Risk: a crash takes the island down, and unloading never frees the CUDA
   context fully. Reversibility: weeks (est.).
3. **An Electron or WebView shell with a Python sidecar**. Cost: a WebView in the main exe, against the
   no-WebView hard rule, and a far larger installer. Latency: not estimated. RAM: 100+ MB resident
   (est.), against the Dormant figure. Risk: not assessed. Reversibility: a rewrite (est. weeks).
   Rejected on the hard rules before any measurement.

## Decision

Option 1. It is the only option that meets the Dormant figure and the kill guarantee by construction:
the resident process links no model runtime, WebView or C++, and the kernel closes every child when
`cay.exe` exits. The model is called only when rules miss, and it returns one grammar-constrained line,
never free text. The first numbers it rests on (decode rate, prompt rate at the prefix's depth, CUDA host
commit per child) are measured in M0 week 1 and replace the estimates above. The extension with its
bridge and the cheapest-route-first ladder are part of the same decision and are recorded here.

## Consequences

- Easier: crash and VRAM isolation; swapping a model runtime is a child change; the resident process
  stays tiny and auditable.
- Harder: Cay owns process supervision (job objects, health probes, respawn) and the HTTP client to its
  children; every OS feature is written by hand behind the platform traits (ADR-0002).
- Must stay true: `cay.exe` runs nothing async and never loads a model, ONNX Runtime, a WebView or C++;
  no child listens beyond 127.0.0.1 or without a per-launch key; no child outlives `cay.exe`; page text
  never adds a skill or a recipient.
- `docs/architecture.md` sections 1 and 2 describe the processes and crates; the routing ladder gets
  its section in the PR that adds the router.

## Open questions

None.
