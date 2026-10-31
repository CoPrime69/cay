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

### Skill API

`cay-skill-api` also holds what a skill implementation sees: the `Skill` trait (`check`, `preview`,
`run`, `verify`, `undo`, all synchronous), the `Ctx` it runs with, and the `Plan` and `Card` shapes.
Memory and the Chrome extension reach a skill through the `MemoryView` and `ExtensionApi` traits,
which `cay-core` implements, so the crate depends on no workspace crate but `cay-platform`.

- **Provenance.** Every argument is an `Arg`: a value and where it came from (the command's words,
  an alias, a saved fact, an earlier line's output, a page, a system list such as the installed
  apps, or a trigger). `Args::provenance_ok_for_send` accepts a recipient only from the words, an
  alias or a saved fact; a system list, page text, an earlier line's output and a trigger's
  arguments never name a recipient. An `Arg` from a page can hold only text, so a page never
  supplies an alias, an element or a choice. An `Arg` whose value refers to an earlier line's
  output always has that line as its provenance, so the output never passes as the user's words.
- **Spans.** A `WordSpan` is 1-based and inclusive, and only `Transcript::span` builds one, which
  refuses a span that is empty or runs past the last word. The span does not record its
  transcript, so code that reads words through it checks the bounds again.
- **Locks.** `HeldLocks` has no public constructor, so the `&HeldLocks` in `Ctx` shows that the
  scheduler granted the step's locks. Every lock is exclusive except `model`. Rust cannot limit a
  public function to one crate, and a Cargo feature that `cay-core` turns on is on for every crate
  in the build, so neither can give only the scheduler a constructor. So the scheduler has one
  hidden constructor, `HeldLocks::scheduler_grant`, which only `cay-core::sched` calls; a CI check
  that fails any other caller is to follow.
- **User text.** `UserText` is text the island may show. `SkillError`'s `Display` leaves it out.
  The `Debug` of every type here that holds what the user said, typed or read, a recipient, a URL
  or a path prints `..` in its place (`UserText`, `Word`, `ArgValue::Text` and an alias's display
  form, `TargetDesc`, `PreviewLine`, `Fingerprint`, `Outcome`, `UndoRecord` and the extension
  request and reply types), so a stray `{:?}` in a log line cannot leak it.

## 5. Platform boundary

`cay-platform` is the only way the core and the skills reach the OS. It holds traits and plain
types and nothing else: no window handle, COM type or HRESULT appears in a signature, and the
crate has no `unsafe` code. `cay-platform-windows` implements the traits; `main.rs` boxes each
implementation into one `Platform` value and hands it to the core.

- **Traits.** One per OS service: hotkeys, input, accessibility, windows, overlay, audio,
  display, GPU, processes, console, memory, files, clipboard, tray, power, radios, OS settings,
  secrets, crypto, IPC, shell, crash and session. Each is `Send + Sync`, because `Platform` moves
  to the coordinator thread and task workers share it by reference.
- **Errors.** Every fallible call returns `PlatformError`: `Unsupported`, `NeedsConsent`,
  `Denied`, `NotFound`, `Busy`, `Os(code)`, `NoLock` (debug builds) and `Cancelled` (the caller
  stopped the call, such as typing on a stop). The platform crate never retries; the caller maps
  the error to a message. `Os` carries only a numeric code, never a path or a name.
- **Capabilities.** `Platform::capabilities()` says which optional OS features exist (AEC query,
  radios API, cancellable recycle, undelete verb, default-device setting, UIA, VRAM budget, GPU
  counters, console attach). The core asks it instead of using `cfg` checks.
- **Events.** OS notifications (hotkey down and up, foreground changes, power, session, process
  exit, microphone frames, pipe connections) arrive as `crossbeam_channel::Receiver`s. A backend's
  OS callback only pushes a message; nothing calls back into the core on an OS thread.
- **Children.** `Processes::launch` returns a `ChildHandle` that owns the child's job; dropping
  the handle ends the child. Binding is the default; `LaunchSpec::unbound` opts out.
- **Fakes.** The `fakes` feature adds an in-memory fake of every trait and
  `fakes::platform()`, which returns a whole `Platform` of fakes plus handles to script them.
  A fake records each call that has a side effect as `method(args)` (queries are not recorded, so
  a test can assert that `check()` and `preview()` did nothing), fails a method's next call when a
  test scripts an error, returns the values set in its state, and emits events a test injects.
  A call that changes state is read back, so a skill's verify step works against the fakes
  (`set_default` moves each default-device role it is given, `set_topology`, `set_wifi`; a
  disabled radio stays disabled). Queries that take a window, an adapter or a volume answer for
  that one only (title, element tree, integrity, VRAM budget, device match, Recycle Bin quota),
  and an unknown one is `NotFound` or `None`, so a check of the wrong target fails; a device
  matches only a device list that names it. The fake `verify_p256` accepts only the message,
  signature and key triples a test scripts. Dropping a running bound fake child records a kill
  and fires its exit watchers (a child that already exited, or an unbound one, records none and
  keeps running until a test ends it); a fake microphone counts
  as open until its `MicStream` drops; the fake pipes carry bytes both ways in memory, and a
  pipe name is `Busy` until its `Listener` drops.

## 6. Storage

Cay keeps its state in one SQLite file, `%LOCALAPPDATA%\Cay\cay.db`, through `rusqlite` with
SQLite bundled and no full-text index. `cay-core::memory` owns the file; `Memory` is its one
writer connection, held by the coordinator thread, in WAL mode with `synchronous=NORMAL`.

- **Tables.** `facts`, `aliases`, `places`, `episodes`, `undo_log`, `tasks`, `triggers`,
  `latency_log`, `state_history` and `update_state`. A column ending in `_enc` is a BLOB for
  encrypted data (DPAPI through the `Crypto` trait, not wired yet); every other column holds ids,
  counts, times, lookup hashes or fixed names, so the file holds nothing readable without the
  user's logon. Statuses and modes are stored as text (`'typed'`, `'done'`), never as integers.
  Times are Unix milliseconds.
- **Migrations.** `memory::migrate` is a forward-only list, and `PRAGMA user_version` says how many
  have run. `Memory::open` runs the missing ones and sets the version in one write transaction, so
  a failure leaves the file as it was. A shipped migration is never edited; a schema change is a
  new entry. A file from a newer build is refused and left untouched.
- **Fallback.** When the file is locked by another connection (after a short wait) or it or its
  folder cannot be created or written, `Memory::open` returns an in-memory store with the full
  schema and says which (`Opened::InMemory(Fallback::Locked)` or `Fallback::Unwritable`); memory
  and undo then last until exit. A corrupt file is an error, not a fallback.
- **Latency log.** One `latency_log` row per command: the block times (speech, rules, routing,
  dispatch), time to action, the path, state, tier, backend and input mode, and whether the turn
  was held, aborted or served by a speculative route. `LatencyRow` has no field that can hold
  content: names are `Label`s, which only a `&'static str` makes, so no transcript, text, file
  path or recipient can reach the log. `Memory::latency_stats` gives p50 and p95 of time to action
  per path over a window by nearest rank, counting held and aborted commands, since the user
  waited for them too. `memory::percentile` is the one nearest-rank implementation; anything else
  that reports a p50 or p95 calls it, so every report computes the same number.

## 7. Windows backend

`cay-platform-windows` implements the platform traits on Win32 through `windows-sys`; off Windows
the crate is empty. One module per trait family, each hiding every OS type behind the trait. Every
`unsafe` block carries a `// SAFETY:` comment (clippy's `undocumented_unsafe_blocks` is on), and
every handle is owned by `OwnedHandle` or a small drop guard, so no error path leaks one. Win32
errors map to `PlatformError` in one place (`error.rs`): not found, denied, unsupported and busy
codes get their variant, the rest are `Os(code)`.

- **Children** (`process`, `WinProcesses::launch`). A child is bound by default: it is created
  suspended, assigned to a new job of its own with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and
  neither breakaway limit, then resumed, so it never runs outside the job and its own children
  cannot leave it. `cay.exe` holds the only job handle, inside the `ChildHandle`: dropping the
  handle, or `cay.exe` exiting for any reason, ends the child and everything it started. A child
  gets no window (`CREATE_NO_WINDOW`, or `DETACHED_PROCESS` when detached), its priority class
  from the spec, and `env` on top of Cay's environment, never on the command line; a
  `LaunchSpec`'s `Debug` shows only the variable names. Inheritance is off unless the spec gives
  a stdin pipe, and then `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` names only that pipe. A `.bat` or
  `.cmd` file is refused, since cmd.exe would reparse its arguments. An `unbound` child has no
  job and outlives its handle; only the crash relaunch helper is started that way.
- **Exit watches.** `watch_exit` parks one thread on the process handle, so a watch costs no
  wakeups; the receiver fires at exit, at once for a pid no process has, and disconnects when the
  process cannot be watched.
- **Memory.** `memory` reports private commit and working set (`GetProcessMemoryInfo`) and,
  separately, the process's dedicated and shared GPU memory from the `GPU Process Memory`
  performance counters, summed over its adapters. Under WDDM a process's private commit includes
  the backing of its GPU allocations, so the RAM cap, which leaves VRAM out, subtracts the GPU
  figures. When the counters are missing or cannot be read both GPU figures are 0, which makes
  the RAM figure err high; `Capabilities::pdh` says whether the machine has the counters at all.
  The first counter read in a process took 0.85 to 0.97 s on the baseline laptop while
  Windows loaded the counter names; later reads took under 1 ms. So the first `memory` call
  belongs off every gated path, for example once while Cay starts. `Memory::trim` empties a
  working set and `Memory::set_priority` sets the memory priority.

## 8. Scheduler

`cay-core::sched` decides which tasks run and which step holds which lock. It is pure logic: the
coordinator passes each `SchedCmd` with the current time to `Scheduler::handle` and carries out the
returned `SchedEvent`s in order (start a worker, hand it its `HeldLocks`, take a lock back, cancel,
show a chip state, ask the user, write or delete a task row). It does no I/O and reads no clock, and
it asks to be called back with `WakeAt` only while something waits on time, so an idle Cay has no
scheduler wakeups. The figures below live here; the code names each as a constant.

- **Tasks.** Up to 4 run at once; the rest wait in a queue that can be reordered, have a task
  cancelled or moved to the front. "After that" makes a task wait until the earlier one is done;
  if that one failed or stopped, the scheduler asks once before starting it. A failure does not
  stop the queue.
- **Locks.** A step asks for all its locks at once and gets all or none, so locks cannot deadlock.
  Requests are served in arrival order, and a later request overtakes a waiting one only when it
  needs none of its locks, so a step needing several cannot be starved. Only `model` is shared, and
  it is asked for alone with nothing held, so a step never holds a lock across a model call: it
  thinks without locks, then asks for the locks to act. A step with a side effect asks before it
  acts even when it needs no lock.
- **`input`.** Held per step and taken back after 40 ms, so it is released between input batches.
  Whenever it is free, the newest command's waiting step gets it first; older steps follow in
  arrival order. A step that needs `input` waits while the user types or moves the mouse (input
  less than 1.5 s ago; input into the island, the hotkey, and input within 50 ms of Cay's own do
  not count), while the user speaks, and during a game unless its command was spoken during the
  game. Starting a game takes `input` back from every other task.
- **Cards.** A task waiting on a card holds no lock. On confirm it asks for its locks again, all at
  once, and the grant tells the worker to re-verify the target before acting; on a mismatch the
  card is shown again and the locks are released.
- **Limits.** A step fails when it has run for its timeout; time spent waiting for locks, the user
  or a card does not count. A loop task asks "keep going?" after 15 steps or 60 s of running time,
  any other task after 10 min, and gets no lock until the user answers.
- **Stop.** `StopAll` ends every task and releases every lock in the same call, well inside the
  200 ms a stop may take.
- **Restarts.** The scheduler emits each task's row whenever it changes. A step with a side effect
  is marked as possibly acted in its row before its grant is handed out. After a restart every task
  comes back paused and nothing resumes until the user says so; a task whose step may have acted
  then fails instead of running it again, and a task that was waiting on a card shows it again.
