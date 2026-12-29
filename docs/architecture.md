# Cay architecture

This file describes Cay's architecture: what is built, and the rules the code must follow before it
exists. It grows in the same PR as the code it describes; a PR that changes behaviour without
updating its section here is not merged.

## 1. Processes

One small resident Rust process, `cay.exe`, owns the island, the hotkey, the rules router, the
scheduler, memory and the ModelManager. Heavy work runs in child processes that exist only while
needed: one `llama-server` per loaded model, the speech worker `cay-stt`, and a second `cay-stt` that is
Cay's voice. Chrome starts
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
(its `ipc` and `process_info` features only); `cay-bench` → `cay-core` (with `bench`),
`cay-skill-api`, `cay-platform` and, on Windows, `cay-platform-windows` for the real seal and `cay-app` for
the planners; `tools/cay-sign` → `cay-platform-windows` (its `crypto` feature only). `cay-stt`
depends on no workspace crate; its pipe protocol (docs/protocol-stt.md) is implemented on both
sides against a shared fixture file. Its one FFI declaration, `crates/cay-stt/src/rss.rs`, reads
the worker's own private commit for `hello` and `heartbeat` because std cannot; it is the one
Win32 declaration allowed outside `cay-platform-windows`, and `cay-stt`'s tests keep `unsafe` code
and `extern` blocks to that file.

## 3. Write rule

Every file a skill creates is written to `.<name>.cay-partial` in the target folder, flushed, then
renamed with `MoveFileExW(…, MOVEFILE_WRITE_THROUGH)` and never with `MOVEFILE_REPLACE_EXISTING`.
On `ERROR_ALREADY_EXISTS` the rename tries `name (2)`, `name (3)` and so on, so an existing file is
never overwritten and a stopped or failed write leaves no half file under the real name. At start,
Cay deletes the `*.cay-partial` files its undo log recorded as in flight. Cay's own state files use
the same staging and rename, with replace allowed because they are Cay's. `fs.mkdir` follows the
rule for a folder: an empty `.<name>.cay-partial` folder, then the rename. An empty leftover is
reused, and a cancel or a failed rename removes it. `file.put` and `file.zip` stage a copy or a zip the
same way. `fs::rename` across drives is not possible, so a move there is a staged copy, then the original
goes to the Recycle Bin.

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
  A recipient must also be a name (text or an alias), so an enum value, number, time or switch the
  router chose never names one.
- **Spans.** A `WordSpan` is 1-based and inclusive, and only `Transcript::span` builds one, which
  refuses a span that is empty or runs past the last word. The span does not record its
  transcript, so code that reads words through it checks the bounds again.
- **Locks.** Only the scheduler builds a `HeldLocks`, so the `&HeldLocks` in `Ctx` shows that the
  scheduler granted the step's locks. The type lives in `cay-platform`, because `Input` takes it
  and returns `NoLock` unless it holds `input`; this crate re-exports it. Every lock is exclusive except `model`. Rust cannot limit a
  public function to one crate, and a Cargo feature that `cay-core` turns on is on for every crate
  in the build, so neither can give only the scheduler a constructor. So the scheduler has one
  hidden constructor, `HeldLocks::scheduler_grant`, and `cay-skill-api`'s `grant_callers` test
  reads every Rust file in the workspace and fails if anything outside `cay-core::sched` (and the
  tests of this crate and of `Input`) names it, or if a crate other than `cay-app` and `cay-bench` depends on
  `cay-core`, whose scheduler could otherwise mint a grant.
- **User text.** `UserText` is text the island may show. `SkillError`'s `Display` leaves it out.
  The `Debug` of every type here that holds what the user said, typed or read, a recipient, a URL
  or a path prints `..` in its place (`UserText`, `Word`, `ArgValue::Text` and an alias's display
  form, `TargetDesc`, `PreviewLine`, `Fingerprint`, `Outcome`, `UndoRecord` and the extension
  request and reply types), so a stray `{:?}` in a log line cannot leak it.

## 5. Platform boundary

`cay-platform` is the only way the core and the skills reach the OS. It holds traits, plain
types and the bridge pipe's frame format and nothing else: no window handle, COM type or HRESULT appears in a signature, and the
crate has no `unsafe` code. `cay-platform-windows` implements the traits; `main.rs` boxes each
implementation into one `Platform` value and hands it to the core.

- **Traits.** One per OS service: hotkeys, input, accessibility, windows, overlay, audio,
  display, GPU, launchers, processes, console, memory, files, clipboard, tray, power, radios, OS settings,
  secrets, crypto, IPC, shell, crash and session. Each is `Send + Sync`, because `Platform` moves
  to the coordinator thread and task workers share it by reference.
- **Errors.** Every fallible call returns `PlatformError`: `Unsupported`, `NeedsConsent`,
  `Denied`, `NotFound`, `Busy`, `Os(code)`, `NoLock` (every build) and `Cancelled` (the caller
  stopped the call, such as typing on a stop). The platform crate never retries; the caller maps
  the error to a message. `Os` carries only a numeric code, never a path or a name.
- **User text.** The `Debug` of a type here that carries what the user saw or kept prints `..` or
  a count in its place, as the skill API's types do: an `Element`'s name, a `Scene`, a `Badge`, a
  `Toast`, a `ClipSnapshot` and a `RecycleReceipt`'s paths. A fake's call record and a stray
  `{:?}` then cannot leak it. `LaunchSpec` hides its environment values (see Children).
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
  (`set_default` moves each default-device role it is given, `set_mode`, `set_topology`,
  `set_wifi`, `set_bluetooth`; a disabled radio stays disabled). Queries that take a window, an adapter or a volume answer for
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
  `latency_log`, `state_history` and `update_state`; for the personal layer (ADR-0021 to ADR-0023),
  `entities`, `memories`, `outcome_notes`, `goals`, `goal_steps`, `agenda`, `agenda_deps`, `grants`,
  `memory_audit` and `aliases.entity_id`; and `ways`, how goals went (ADR-0029). `goal_steps` has no `uid`, so the associated data that seals its
  `result_enc` binds to the goal's `uid` followed by `n` as 8 little-endian bytes. A column ending in `_enc` is a BLOB for
  values sealed by `Crypto::seal` (AES-256-GCM under a DPAPI-wrapped data key, ADR-0025; `memory::seal`); every other column holds ids,
  counts, times, lookup hashes or fixed names, so the file holds nothing readable without the
  user's logon. Statuses and modes are stored as text (`'typed'`, `'done'`), never as integers.
  Times are Unix milliseconds.
- **Migrations.** `memory::migrate` is a forward-only list, and `PRAGMA user_version` says how many
  have run. `Memory::open` runs the missing ones and sets the version in one write transaction, so
  a failure leaves the file as it was. A shipped migration is never edited; a schema change is a
  new entry. A file from a newer build is refused and left untouched.
- **Connection rules.** Both open paths set `foreign_keys` and `secure_delete` on before migrating. Each
  entity, memory, outcome note, goal, agenda item and grant carries a 16-byte UUIDv7 `uid`, and deletes are hard. There is no cascade from
  `entities`, so an entity with memories cannot be deleted raw: code deletes the memories first. Aliases and
  agenda items only lose the link; a goal's steps go with it.
- **Fallback.** When the file is locked by another connection (after a short wait) or it or its
  folder cannot be created or written, `Memory::open` returns an in-memory store with the full
  schema and says which (`Opened::InMemory(Fallback::Locked)` or `Fallback::Unwritable`); memory
  and undo then last until exit. A corrupt file is an error, not a fallback.
- **What Cay knows.** `Memory::known` lists the plain columns of every `facts`, `aliases`, `places`
  and `triggers` row, for the panel of that name. `fact_delete`, `alias_delete` and `alias_touch`
  (a use, for the counts alias snapping orders by) work on those columns. Both open paths set
  `secure_delete`, and a delete is followed by a write-ahead log truncate. `alias_delete` also takes
  the id out of `episodes`, because SQLite can give a later alias the same id.
  `forget_everything` writes a mark, deletes both key credentials, then empties those tables, the
  personal tables, `episodes`, saved tasks (they hold the user's plans and cards) and the latency and
  undo logs, makes new keys, vacuums, removes any `cay.db.nokey-*` file, and truncates the write-ahead log; update state, the schema
  version and the state history stay, and hold no user text. A crash after the mark leaves nothing
  readable, and `open_sealed` finishes the job. If the first delete fails nothing changes. It fails with
  `DbError::LogInUse` while another connection holds the log, and may be called again. The action log
  joins it when that is built. `LearnMode::learning` is the learning rule for facts and aliases: what the user
  set is saved, and the setting (learn, ask first, off) decides the rest; `places` are written in
  every mode.
- **Sealing.** `memory::seal::Sealer` holds the data key and the lookup key, each 32 random bytes,
  wrapped for the user and kept as the credentials `Cay/data_key` and `Cay/lookup_key`, never in
  `cay.db`. A value's associated data is table, column and row (uid, `rowid` or fact key), so a blob
  moved elsewhere does not open; a row keyed by `rowid` is inserted empty and sealed in the same
  transaction. `Sealer::open` counts what does not open, and the panel shows it as unreadable.
  Lookup hashes are HMAC-SHA256 under the lookup key, built on `Crypto::sha256`, over the normalised
  name. `lock` overwrites the keys for Dormant; `with_one_use_key` unwraps them for one use there.
- **Opening with keys.** `Memory::open_sealed` makes the keys on first start. A credential that is
  gone, beside sealed rows, renames the file and its log to `cay.db.nokey-<ms>` (never over an older
  one, and all or nothing), starts a new store, makes the missing key and keeps one that still opens,
  and returns where the file went so the island says `MEMORY_KEY_MISSING` once. A key that is there
  and does not open (DPAPI also says so in states Windows recovers from, such as after a password
  reset) or a credential store error stops the open and moves nothing: the island says
  `MEMORY_KEY_DENIED`, the session runs in memory, and the next start tries again.
  `Memory::start_fresh` is the user's way out of a key that stays dead. A store in memory writes no
  credential: with no keys it seals under a session key. While another program writes a credential,
  Credential Manager can answer "not found" for one that is there and can lose a write it reported as
  done (measured about once in a thousand tries with two writers). So a key that reads as gone beside
  sealed rows is read five more times over half a second before anything moves, a new key is read back
  and written again if it did not stay, and a forget writes new keys over whatever a delete left.
- **Values in the panel.** `fact_set`, `fact_value`, `alias_learn`, `alias_edit` and `alias_value` seal
  and open. `Aliases::from_store` fills the snapper from `alias_table` and the use counts;
  `Aliases::zero` overwrites it for Dormant. Learning the same name and target counts a use; a
  "not this one" flips that row.
- **Personal memory.** `cay-core::know` writes `entities`, `memories` and `outcome_notes`, each change
  with a `memory_audit` row that holds no content. `Writer::propose` takes a `Candidate` through the
  secret filter (`looks_secret`: passwords, PIN and OTP phrasing, CVV, Luhn-valid card numbers, Aadhaar
  and PAN forms; refused with `MEMORY_SECRET_REFUSED`), the taint rule (a tainted instruction,
  relationship, note, recipient, address or account is dropped, by its predicate as well as its kind),
  the note rule (no predicate and no explicit "remember that" asks), the code rule (`looks_like_code`:
  a word kept as said that has the shape of a code asks first, nothing is written until `keep_code`),
  the duplicate check and the conflict rules, then stores it active or pending.
  A typed statement's text is made from its predicate and value, so no sentence can be stored as one;
  only an explicit note keeps the user's words. Tainted and learned rows stay pending in every
  learning mode; `confirm` makes a tainted one `confirmed` with a sealed `from_untrusted` bit. Two told
  values that disagree within 30 days ask (`resolve_conflict` applies the answer); an older one is
  superseded and kept 30 days for `undo`; a learned value never replaces a told one. The setting
  "don't learn" drops what was not explicit. Notes come from a template over verified fields; a page or
  email field must have passed its card and match its pattern, and taints the note. `prune` applies
  retention; `to_review` lists what has gone unused for a year. The vocabulary is `skills/predicates.toml` (`cay_skill_api::predicates`), which the skill
  loader and the command generator skip. The model call stays behind `know::extract::Extractor`;
  `parse_mem_line` reads its line. No `Debug` here prints what a row says.
- **Retrieval.** `know::MemIndex` is built from the opened active memories, notes, open agenda items
  and entity names, and overwrites them on drop, as a build that gives up does; a deadline makes the
  build give up, and that command goes on with facts and aliases only. The owner drops the index when
  a row is deleted, so a deleted row leaves it at once. A request first looks for named entities (the alias snapper's
  matching), then the given domain's about-you rows and active instructions, then BM25 over normalised
  words plus each predicate's label, domain and `terms`. Rows are scored 3 for a structural match, 1 for
  normalised BM25, 0.5 for recency and 0.5 for log uses, and cut to 40 tokens on the fast path or 600 for
  planning. Tainted and expired rows never enter a prompt, and `for_card` can still find a tainted note.
  A sensitive row needs its own domain; with none given, the request's best lexical hit decides.
- **Action history.** `episodes` keeps one row per finished task: the skill id, alias ids, a fixed
  outcome name, counts and timings, so no field can hold what the user said. A skill id that is not
  dotted identifiers is refused. `episodes_prune` keeps the newest 500 rows of the last 30 days. The
  per-step action log is a separate rotating file and is not built yet.
- **Latency log.** One `latency_log` row per command: the block times (speech, rules, routing,
  dispatch), time to action, the path, state, tier, backend and input mode, and whether the turn
  was held, aborted or served by a speculative route. `LatencyRow` has no field that can hold
  content: names are `Label`s, which only a `&'static str` makes, so no transcript, text, file
  path or recipient can reach the log. `Memory::latency_stats` gives p50 and p95 of time to action
  per path over a window by nearest rank, counting held and aborted commands, since the user
  waited for them too. `memory::percentile` is the one nearest-rank implementation; anything else
  that reports a p50 or p95 calls it, so every report computes the same number.

## 7. Windows backend

`cay-platform-windows` implements the platform traits on Win32 through `windows-sys`, and on COM
APIs (DXGI, DXCore, Core Audio, the shell) through `windows`; off Windows the crate is empty. One
module per trait family, each hiding every OS type behind the trait. Every `unsafe` block carries a `// SAFETY:` comment
(clippy's `undocumented_unsafe_blocks` is on), every handle is owned by `OwnedHandle` or a small
drop guard, and every COM object by its `windows` wrapper, which releases it on drop, so no error
path leaks one. Win32 errors and COM `HRESULT`s map to `PlatformError` in one place (`error.rs`):
not found, denied, unsupported and busy codes get their variant (an `HRESULT` that wraps a Win32
code maps like the code), the rest are `Os(code)`.

- **Hotkeys** (`hotkeys`, `WinHotkeys`). No keyboard hook. One thread owns a message-only
  window and its message loop, and `register` and `unregister` run there, because a
  `RegisterHotKey` registration belongs to the thread that made it. Chords are registered with
  `MOD_NOREPEAT`, so a held chord gives one `Down`. A chord another app, or this one, already
  holds is `Busy` (`ERROR_HOTKEY_ALREADY_REGISTERED`). Windows reports no release, so while a
  chord is down a 10 ms timer on the window polls `GetAsyncKeyState`, and the chord is `Up` as
  soon as its main key or any of its modifiers is up; the timer is killed with the last release,
  so with nothing down the thread waits in `GetMessageW` and never wakes. The release arrives
  as that `Up` event, so this poll and its period live here only and a consumer needs no timer
  of its own to see a release. Windows fires the timer only on its system timer tick, so a poll
  can come a few ms early or most of a tick late: on the baseline laptop the first poll came
  2.7 to 43 ms after a press over 200 presses, and over 25 synthetic 200 ms holds `Up` arrived
  0.1 to 13.8 ms after the release. The window procedure is `DefWindowProcW`; the loop handles
  hotkey, timer and request messages itself before dispatch, so no Cay code runs as a window
  callback.
  `unregister` returns once the chord is freed, after the `Up` of a chord that was down, and no
  new event follows; events already queued, that `Up` included, can still be read after it
  returns, so a consumer drops events for an id it no longer holds. Ids count up and wrap after
  `0xBFFF`, the highest `RegisterHotKey` takes from an application, skipping ids in use, so
  registering Esc for every listen never runs out. Another process can post to the window: a
  posted `WM_HOTKEY` gives no more than pressing the chord would, a `Down` and the next poll's
  `Up`; a posted `WM_TIMER` only runs the poll; and a posted `WM_QUIT` ends the loop, after which
  calls return `Os(ERROR_INVALID_WINDOW_HANDLE)` and the receivers disconnect; Windows refuses
  such posts from a process of lower integrity (UIPI). Dropping `WinHotkeys` frees every chord,
  ends the loop and joins the thread.
- **Input** (`input`, `WinInput`). `type_text`, `key` and `click` take the step's `HeldLocks` and
  return `NoLock` before touching the OS unless it holds `input`, in every build; `release_all`
  and `last_input_age` need no lock, so a stop can always release. Typing uses `KEYEVENTF_UNICODE`
  and calls `between` after each `SendInput`, cut on a character so a surrogate pair is never split.
  One call cannot be interrupted, so 40 ms is held by measuring: a text starts at 16 characters a
  batch (est.), and a batch that ran over shrinks the next ones to what fits, down to one character;
  only a single event slower than 40 ms can overrun again. A control character refuses the whole text with
  `Os(ERROR_INVALID_PARAMETER)` before anything is typed: a typed `\r` can act as Enter, and a page
  could otherwise send a draft, so a line break is an explicit `key` call. `key` and `click` are one
  `SendInput` each: modifiers, key and their reverse, or absolute move, press and release. A click
  names the logical button, swapped when the user swapped the buttons, and a point off the virtual
  desktop is refused instead of clamped. Keys carry a scan code, and navigation keys the extended flag,
  or Shift+arrow stops selecting. Since each send is balanced, Cay holds a key only when the OS cuts a
  send short. It then releases what went in at once, newest first; what that fails to release stays
  for `release_all`, which waits for a send in flight, at most a batch, and never touches keys the
  user holds. A press still stuck is released before the next send, which is `Denied` and sends
  nothing if that fails. Any send while Ctrl, Alt, Shift or a Windows key is down, whoever holds it,
  is `Busy` and sends nothing, since it would combine with Cay's keys (Enter into Ctrl+Enter; the
  hotkey's own modifiers count until they are let go, and only the key going up ends it). Earlier
  batches of a text stay typed: `Busy` means nothing went out only before `between` first runs.
  0 from `SendInput` with no code or
  `ERROR_ACCESS_DENIED` is `Denied`: an elevated foreground window (UIPI) or the secure desktop;
  any other code keeps its mapping. UIPI can also drop input with no error, so callers check the
  target's integrity first and verify afterwards. `last_input_age` reads `GetLastInputInfo`, which Cay's own input
  overwrites, so the tick is read before each send and any tick within 50 ms of a send counts as
  Cay's, leaving the user's last real input. User input inside that window is missed by design, the hotkey and input
  into the island are the caller's to discount, and the age wraps with the tick after 49.7 days. The
  foreground check is the executor's, before each call and in `between` for typing, since the first
  batch goes out before `between` first runs. Nothing typed reaches
  a log or `Debug`: a pending unit prints as `..`.
- **`A11y`** (`WinA11y`) is UI Automation on one MTA thread, which owns the client and every element.
  Workers wait on a channel up to the call's budget and 250 ms more, so an app that hangs costs them `Busy`;
  one more call may wait behind a stuck one, and any other is `Busy` at once. A request that waited past
  its caller is dropped, while a `Busy` from an `invoke` already under way may still have acted. The client
  opens on first use and closes on `release`. A read is breadth first with one call per parent, anything under a
  document ahead of what is outside it, with the clock read between calls, and is given back in the app's own order,
  the way it reads. `Element.same` is a hash of UIA's runtime id, so a control is known again wherever it has moved
  to. `reaches` asks what is under a point and says whether a press there lands on an element: on it, on something
  inside it that takes no press of its own, or on something it is inside. Children are asked for with a
  condition that leaves out offscreen ones, because UIA asks an app for the condition's property first and
  the rest only on a match: this took 300 rows below the fold from about 410 ms to about 190 ms. So a
  visible child of an offscreen parent is missed. Roles whose text is already their name (`button`, `link`,
  `text`) are not descended into. A password field keeps no name and its value is never asked for, each
  editable field's value is a call of its own and so is a state, both capped per read. A key lives until
  the next read of that window.
- **`Clipboard`** (`WinClipboard`) saves and restores text and a bitmap only, so a copied file does not
  come back from a paste. What Cay writes carries the format that keeps it out of clipboard history.
- **Windows** (`windows`, `WinWindows`). One thread owns the `SetWinEventHook` hooks and runs
  `bring_forward`, so task workers never touch a window; they wait on a channel for the answer.
  A hook callback only posts a message to that thread, with no data, and the thread reads the OS's
  own state, so a forged post causes a look and nothing more. Foreground changes are hooked
  everywhere and rectangle changes only in the foreground process, re-hooked when it changes; a
  rectangle is looked at no more than once a second, with one timer so a burst's last change still
  counts. A repeat focus and a plain move give no event; `Fullscreen` fires on changing to cover the
  monitor. `bring_forward` restores a minimized window without waiting for it, so a hung app cannot stall the thread, and is `Denied` unless the window is in
  front afterwards. `close` posts `WM_CLOSE`, as a window's X does, and waits for nothing, so the app may still ask about unsaved
  work. `allow_set_foreground` refuses `u32::MAX`, which Windows reads as any process.
  `foreground` and `title` only read, and another process's title is read without a message to it.
  The hooks run until `WinWindows` is dropped, so while Dormant any foreground change is a wakeup
  unless the owner drops it, and so is every object location change in the foreground process,
  which the callback filters only after waking (rate not measured). A rectangle read from a window
  other than the tracked one gives no event.
- **Crypto and secrets** (`crypto`, `WinCrypto`; `secrets`, `WinSecrets`). `protect` is DPAPI in user
  scope with no UI; `unprotect` is `Denied` for anything this user cannot decrypt, `Os` for a memory shortage or an
  unavailable DPAPI service, and wipes the OS's copy of the plaintext, as `get` does for a credential. SHA-256, random
  bytes and P-256 checks are CNG, through its built-in algorithm handles. `verify_p256` takes a raw
  `r || s` signature and an uncompressed SEC1 key over the message's SHA-256: a wrong or malformed
  signature is `false`, a malformed key or any other status an error, and only `STATUS_SUCCESS` passes. `random` panics if the system
  RNG fails, because the trait has no error and unfilled bytes must never become a key. `seal` and `open` are
  AES-256-GCM through CNG, as `version (1) | nonce (12) | ciphertext | tag (16)` with a random nonce per value and
  caller-given associated data. `open` is `Denied` with no plaintext for anything tampered, truncated, of another
  version, or under another key or associated data, and wipes its buffer on failure; the expanded key sits in a key
  object Cay owns and wipes. `DataKey` (`cay-platform`) is boxed, unprintable, not cloneable and wiped on drop; only a `Crypto` backend reads its bytes,
  and it is stored only through `wrap`, which is DPAPI; `wipe` in it is the one `unsafe` in `cay-platform`. `uuid_v7` is RFC 9562. Secrets are
  generic credentials of the current user, persisted on this PC only, at most 2560 bytes.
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
  job and outlives its handle; only the crash relaunch helper is started that way. It is also
  created with `CREATE_BREAKAWAY_FROM_JOB`, so it leaves any job Cay itself runs in; a job that
  forbids breakaway refuses that, and the child then starts inside it, which still outlives Cay
  because Cay never holds that job's handle.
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
- **Crashes** (`crash`, `WinCrash`). `Crash::install` excludes the executable from Windows
  Error Reporting for the current user (`WerAddExcludedApplication`, one idempotent registry
  value), then installs a panic hook and `SetUnhandledExceptionFilter`, and parks one crash
  thread on an event. A crashed thread only hands its exception pointers to that thread and
  waits for it, at most 10 s (est.), so a crash on a broken heap or an overflowed stack cannot
  hang the process; the crash thread's own work allocates, so a crash that leaves the heap lock
  held ends at that bound without a dump. The crash thread writes a
  `MiniDumpNormal | MiniDumpWithThreadInfo` dump (stacks, threads and modules, no heap; a stack
  can still hold fragments of what its thread was working on) to `<dump_dir>\<utc>.dmp`, starts
  the relaunch helper, deletes all but the newest `keep` dumps, then runs the core's history
  hook into `<utc>.history.txt` beside the dump; what that hook writes is the core's to keep
  free of user text. Each step that fails is skipped, never retried. A panic then ends with
  `TerminateProcess` and the exit code `abort` gives, not with `abort` itself: `__fastfail`
  skips the filter and goes to the system's reporting service, which ignores the per-user
  exclusion. A release build does not run the default panic hook, which could block on stderr
  and print user text; a debug build runs it after the dump. A native fault ends with its
  exception code through the filter, which no report sees either. `install` covers only the
  running executable: the machine-wide exclusion and the children's executables are the
  installer's. Linking dbghelp.dll and wer.dll costs every start of an executable that uses
  this backend their load, 5 to 8 ms and 1.5 to 3 ms on the baseline laptop (`LoadLibraryW`,
  warm file cache, 8 runs); the parked thread reserves 1 MiB of stack and commits a few pages.
- **Relaunch guard.** With `RelaunchPolicy::Guarded` the crash starts `cay.exe --relaunch <pid>`
  unbound (see Children) at most three times in ten minutes. The guard runs in the crashing
  process, not in the helper, so a crash past the limit starts no process at all. The times are
  recorded in `relaunch.json`, a file of its own that only the crash path writes, replaced whole
  through `.relaunch.json.cay-partial` (see Write rule) before the helper starts; Cay's other
  state stays out of it, since every relaunch rewrites it. When the record cannot be written,
  or three relaunches already fall in the window, nothing starts and Cay stays down until the
  next logon; past the limit the crash also leaves an empty `<dump_dir>\LOOP` for the next start
  to report and remove. A record that does not parse counts as empty and is rewritten.
- **GPU adapters** (`gpu`, `WinGpu`). `adapters` lists DXGI's adapters (`EnumAdapters1`) with
  each one's LUID, name and dedicated VRAM, the software adapter (WARP) included, so the list is
  never empty. DXGI cannot tell an integrated GPU from a discrete one, so DXCore's `IsIntegrated`
  property decides: an adapter is discrete when it is hardware and DXCore says it is not
  integrated, and one DXCore cannot classify is not discrete. DXGI and DXCore are not apartment
  COM, so no thread needs `CoInitializeEx`; each call creates its factory and releases every
  object before it returns.
- **VRAM budget.** `budget` reads the adapter's local segment with
  `IDXGIAdapter3::QueryVideoMemoryInfo`. Its `budget` is what Windows lets Cay use under the
  current pressure from every process, and its `usage` counts only Cay's own process, so it is an
  estimate of global pressure; a child's own VRAM comes from `Processes::memory`.
- **3D use.** `process_3d_use` sums the `GPU Engine` counter's `Utilization Percentage` over the
  process's 3D-engine instances (`pid_<pid>_..._engtype_3D`) on every adapter. PDH computes this
  rate from two reads, so the query stays open between calls: a call within 2 s of the previous
  one measures over that gap and took 1.2 to 1.9 ms on the baseline laptop; any other call reads
  twice, 200 ms (est.) apart, and blocks that long. The first call in a process took 1.15 to
  1.65 s, most of it the one-time counter-name load the first `memory` read also pays, so it
  belongs off every gated path like that read. A machine without the counters gives
  `Unsupported`.
- **Device match.** `match_device` parses `llama-server --list-devices`, where every backend
  prints `<id>: <name> (<total> MiB, <free> MiB free)`. The match is the one line whose name
  equals the adapter's, ignoring case and spacing, and whose total is within 10% of the adapter's
  dedicated VRAM: on the baseline laptop CUDA lists the discrete GPU at 6143 MiB and Vulkan at
  5994 MiB, DXGI's own figure. Two matching lines (two identical cards) give no match. Vulkan
  counts an integrated GPU's shared memory (8886 MiB against DXGI's 2031 MiB on that laptop), so
  an integrated GPU does not match; only a discrete GPU is pinned.
- **Files** (`files`, `WinFiles`). `create_dir`, `dir_is_empty` and `remove_staging_dir` use the
  file system directly, and `rename_no_replace` is `MoveFileExW` with `MOVEFILE_WRITE_THROUGH` and
  never `MOVEFILE_REPLACE_EXISTING`, so a taken name is `Busy`. `remove_staging_dir` is the one
  permanent delete and refuses a link and any name not ending in `.cay-partial`. `clean_name` holds Windows'
  name rules: the `\\?\` prefix would otherwise let a device name or a trailing dot through. The rest is
  shell COM through the `windows` crate, on a new
  single-threaded-apartment thread per call. `recycle` sizes every path first and refuses the
  whole call when the paths on one volume exceed that volume's Recycle Bin quota, or the quota is
  0, because the shell would destroy them instead. The quota is `MaxCapacity` (MiB) under the
  user's per-volume `BitBucket` key, capped by the `RecycleBinSize` policy (a percentage of the
  volume), and 0 under `NukeOnDelete` or the `NoRecycleFiles` policy (HKLM or HKCU). A path
  inside a `$Recycle.Bin` folder, where a delete is permanent, and a path on a volume without Bin
  settings (a network share) are refused with `Unsupported` before the shell sees them. The check
  is against the Bin's size, not its free space: Windows may permanently remove the oldest Recycle
  Bin items to make room for a recycle that fits, and Cay accepts this and does not check free
  Bin space. One
  `IFileOperation` (`FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING`, no other UI) then recycles the
  paths in order, and its progress sink refuses the next item or progress step once the caller's
  `stop` returns true. The sink also refuses any item the shell announces without
  `TSF_DELETE_RECYCLE_IF_POSSIBLE`, which means the shell is about to destroy it: on a second
  volume of the baseline laptop the shell destroyed a 403-character path that way with no
  warning, while the same path on the system volume was recycled. The call then fails with
  `Unsupported`. The nuke warning stays as the last guard: for a file over the quota it opens a
  "permanently delete it?" dialog even with no other UI, which blocks the call, `stop` included,
  until it is answered, so the checks above keep it from appearing. A shell item moves as a unit,
  so it is either in the Bin or still in place; any failure other than a stop, and an end without
  a stop before every item reached the Bin, puts back what already moved, so an error leaves
  every path where it was; an item that cannot be put back stays in the Bin, and the call then
  fails with `restore`'s error for it rather than the first failure. The failure is a
  `RecycleError`, whose `left_in_bin` is a receipt of every item not put back, so the caller can
  name them and `restore` them later; it is empty when every path is where it was. It lists what
  was not put back, so an item the user has since removed from the Bin is listed too. The shell's
  undelete can report success and move nothing (its original folder cannot be made), so `restore`
  counts an item only once its path exists, and otherwise fails with `Os(ERROR_CANCELLED)`. The
  receipt keeps each path in its long form, every 8.3 short name expanded (`GetLongPathNameW` while the item still
  exists), because the Bin's records keep that form and `restore` matches on it: a GitHub
  runner's `%TEMP%` is a short path. On the baseline laptop a stop while the shell was still scanning a
  3,000-file folder returned in 16 to 160 ms, and a stop between items of a 200-file batch in 35
  to 140 ms, over three runs. The shell gives no step to stop at while one item moves: a stop
  after that folder had started moving returned 0.3 to 1.8 s later, with the folder wholly in the
  Bin, so for a large folder the current item can take longer than 1 s to finish. `restore` finds
  each item in `FOLDERID_RecycleBinFolder` by original path and deletion time (the Bin keeps the
  time to the second, so the nearest within 2 s) whose `$I` record gives the item's whole
  original path: with extensions hidden a folder `report` and a file `report.pdf` both show as
  "report", and a file `a.txt.txt` as "a.txt", so the shown name cannot tell them apart. It
  then invokes each item's "undelete" verb: 10 of 10
  restores passed in each of three runs, median 0.35 to 0.40 s and slowest 0.40 to 0.68 s with
  about 100 other items in the Bin, since the Bin is read item by item. The verb leaves the
  item's `$I` record (its origin) behind, which the Bin no longer shows, so `restore` removes
  that one record, the twin of the item's own `$R` file, once that file has left the Bin. It restores nothing when an item is gone from the Bin, or when its
  original path is taken: there the verb opens a "Replace or Skip" dialog even with UI turned
  off. Each path is checked again just before its own undelete. The shell rejects `\\?\` paths
  but parses plain paths longer than `MAX_PATH`, so it gets the plain absolute path and Cay's own
  file calls get the prefixed one.
- **Audio devices** (`audio`, `WinAudio`). `devices` lists the active playback and capture
  endpoints (`IMMDeviceEnumerator`) with each one's endpoint id, friendly name, direction and the
  roles (console, multimedia, communications) it is the default for, so the microphone picker
  can offer the default, the communications default and each device. A capture endpoint is
  marked loopback when it looks like one that records what the PC plays, like a Realtek codec's
  "Stereo Mix": its form factor is unknown and its jack is the generic analog connector, while
  microphones and headsets name their kind. The test is a heuristic recorded on one codec, so
  virtual cables and other vendors' loopback inputs read as microphones. `set_default` makes an
  active endpoint the default for each role asked through `IPolicyConfig`, the undocumented
  interface the Sound control panel uses, declared by hand from the MIT-licensed
  AudioDeviceCmdlets. An id that is not an active endpoint is `NotFound`, a Windows build
  without the interface is `Unsupported`, and a refused switch is `Os(code)`; on any of these
  the caller opens the Sound panel instead. Roles set before a refused one stay set; the
  previous defaults are the undo record. Each call initialises COM for itself: it joins the
  multithreaded apartment, or uses the single-threaded one a thread already has and leaves it
  initialised, and frees every object and property value before it returns. On the baseline
  laptop (Windows 11 25H2) a `devices` call with four endpoints took 21 to 72 ms in a release
  build, the first call in a process the slowest, and setting one role 32 to 36 ms in a debug
  build. Neither is on the key-down path: the microphone opens on the chosen device's id, or on
  the default, without listing the devices.
- **Microphone** (`audio::capture`). `open_mic` takes a `MicSource`: the Windows default, the
  Windows communications device (both looked up again at each open, so a moved default is followed)
  or one device by id, which must be an active capture endpoint. It runs event-driven shared-mode
  WASAPI on an `audio` thread of its own, asking Windows to convert to 16 kHz mono i16, and cuts
  packets into 20 ms frames. With `want_aec` the stream takes the communications category, so a
  driver's echo cancellation can run, and the status reports the effect from
  `IAudioEffectsManager`: on or off, or unknown before Windows 11. Without it the stream is
  raw, so no driver effect comes first: on a Realtek laptop those send silence for 600 ms after each open, against about 100 ms raw. A
  device with no raw stream gets the usual one. While the default playback device
  is on Bluetooth and the default source's microphone is too, `MicSource::Default` takes the first
  other microphone that is not a loopback input, if there is one, so the headset keeps its stereo
  profile; the other two sources are the user's explicit choice and are honoured. The queue holds
  one second and drops the oldest frame rather than block. When the device fails, the thread ends
  and `frames` disconnects; the wait is timed (200 ms), because a removed device may never signal.
  Dropping the `MicStream` stops the stream and joins the thread. A device held exclusively is
  `Busy`, one that left is `NotFound`, and the Windows privacy switch is `Denied`. Samples go only
  into the queue: no log, no `Debug`, no disk. The crate's capture tests read a few hundred ms and
  discard it. On the baseline laptop an open took 102 to 117 ms in a debug build.
  This uses Core Audio through `windows` rather than the `wasapi` crate: its
  `read_from_device_to_deque` calls `unwrap()` on `ReleaseBuffer`, which with `panic = "abort"` would
  end `cay.exe` if a microphone left at that moment; its `read_from_device` does not, but the
  communications category, the effects query and ducking need these same interfaces anyway.
- **Cay's voice** (`audio::play`). `play` queues mono samples on the default output through `waveOut`, so pieces follow one
  another without a gap, on a thread that ends after 30 s with nothing to play. `hush` ends it and the PC's own voice.
- **Ducking.** Every `open_mic` also opts out of Windows' ducking, and `set_ducking_opt_out` does
  the same alone. The preference exists only on a playback session (on a capture one Windows
  answers `AUDCLNT_E_WRONG_ENDPOINT_TYPE`), so it is set on this process's session on the default
  communications playback device. A failure there never costs the microphone.
- **Device changes** (`audio::notify`). The first `device_changes` call registers an
  `IMMNotificationClient` from a parked thread, which keeps it and its apartment alive with no
  wakeups. The sink only pushes one coalesced signal, for a device added, removed, changing state
  or a default moving, and ignores property changes such as volume. Dropping `WinAudio` unregisters.
- **Cues** (`audio::cue`). The five cues are synthesised once, on the first cue played (about
  23 KB), and played with `PlaySoundW` (`SND_MEMORY | SND_ASYNC | SND_NODEFAULT`) on the default
  device, without waiting; a new cue replaces one still playing. Muting is the caller's.
- **Pipes** (`ipc`, `WinIpc`). The pipe is `\\.\pipe\<name>-<user SID>`, so the core names it
  without knowing a SID; a name is letters, digits, `.`, `_` and `-`. It is created with a security
  descriptor owned by the current user, a protected DACL with one allow entry for that user and a
  medium mandatory label refusing lower-integrity readers and writers (a browser sandbox of the same
  user cannot open it), `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a name already there is `Busy` rather
  than joined, and `PIPE_REJECT_REMOTE_CLIENTS`. The next instance exists before a connected one is
  handed on, so the name is never free for another process while the listener lives. `connect`
  refuses a pipe the current user does not own, in case another account took the name first, or one
  without that label, which a same-user process at low integrity cannot give the pipe it creates, and
  opens with `SECURITY_ANONYMOUS`, so a server cannot act as the client. Each `Conn` has a reader
  and a writer on one overlapped handle, because synchronous I/O on a handle waits in turn and a
  blocked read would hold up every write. Dropping the writer ends a blocked read. A write waits at
  most 2 s (est.) for a peer that has stopped reading, then is `TimedOut`, so a hung bridge cannot
  stall its writer. The peer's image is read when the connection is made, not when asked, which
  leaves a pid less time to be reused; a process that hands on a connected handle and exits at once
  can still get past it, which is same-user software. At most 16 connections wait to be taken; past
  that a client is dropped. Tests cut down the test's own token so the kernel applies the checks:
  with the user SID disabled, as another user would look, and at low integrity, every open is
  denied. The crate's `ipc` feature builds this and `process_info` alone, without the `windows`
  crate.
- **Display** (`display`, `WinDisplay`). The `Display` trait has two pairs of calls. A
  `Topology` is opaque bytes only the backend can read, so it cannot name the mode a user asks
  for or the mode a verify step checks; `mode` and `set_mode` do that, and `topology` and
  `set_topology` stay the exact save and restore that undo records and the auto-revert keep.
  `topology` saves the active paths and their modes from
  `QueryDisplayConfig` as bytes (a version byte, the two counts, then the structs as Windows lays
  them out), and `set_topology` hands them back to `SetDisplayConfig` with
  `SDC_USE_SUPPLIED_DISPLAY_CONFIG`, so the display skill's auto-revert and undo put back the
  same displays, arrangement, resolution and refresh rate; bytes it did not write are refused
  before any call. The restore also passes `SDC_ALLOW_CHANGES`, so Windows adjusts a mode that no
  longer fits instead of refusing and leaving the changed screens, and `SDC_SAVE_TO_DATABASE`,
  so the restored configuration is what Windows remembers for those displays, as after any
  other change; success does not say whether Windows adjusted anything, so the skill's verify
  compares `topology` with the saved bytes. Adapter LUIDs change when Windows restarts, so a
  topology saved before a restart may no longer apply. `mode` reads all paths: only the built-in
  panel on is `Internal`; only external displays on is `External` when the panel is connected
  but off, or when one display is on; otherwise all showing one desktop rectangle is `Clone` and
  anything else `Extend`, so a PC with no panel and two monitors is `Clone` or `Extend`.
  `set_mode` is Win+P, `SDC_APPLY` with the mode's `SDC_TOPOLOGY_*` flag,
  which needs no admin; it first checks the connected targets on all paths and is `NotFound`
  when a display the mode needs is missing (only one screen connected). Every call is
  `Unsupported` in a remote session (`SM_REMOTESESSION`); without console access Windows
  returns `ERROR_ACCESS_DENIED`, which is `Denied`, and `ERROR_GEN_FAILURE`, which some drivers
  give for a mode change, stays `Os(31)` for the skill to handle. Nothing reads a monitor's
  name or EDID. On the baseline laptop, with a debug build, the first read in a process took 3.3
  to 6.2 ms and later reads of the active paths under 0.03 ms, and of all paths (`mode`) under
  0.1 ms; a mode change took 0.15 to 0.53 s and the exact restore 0.12 s.
- **Moving windows** (`windows::place`). Only a window a person could resize is moved, and only to where the
  part they see should be: the invisible borders are added around that. It runs on the window thread, asks
  asynchronously so a hung app holds nothing up, moves twice because crossing to a screen of another scale
  changes the borders, and comes to the front without taking the focus.
- **Launchers** (`launchers`, `WinLaunchers`). What Steam, Epic, GOG and Ubisoft Connect have installed, read from
  the registry and Epic's own manifests, and started through each one's link, so the launcher does its own checks.
  Only Steam lists accounts that need no password. Switching shuts Steam down the way its own menu does, names the
  account to sign in and starts it again; no password is read or kept, and an account Steam forgot asks for one
  in Steam.
- **Radios** (`radios`, `WinRadios`). `Radios` covers Wi-Fi and Bluetooth through
  `Windows.Devices.Radios`. A read lists the machine's radios of that kind and reports on if any
  is on, else off if any can be switched, else disabled, because a USB adapter beside the built-in
  one is still a Wi-Fi radio; none is `NotFound`, and a Windows with no radios API is `Unsupported`.
  A radio whose state Windows calls unknown cannot be controlled, so it counts as disabled. A
  switch asks `RequestAccessAsync` only when a radio has to move, calls `SetStateAsync` on every
  radio of that kind that is not disabled, and returns once each reports the new state, on
  `StateChanged` or at a last read after 5 s (est.). Already in that state is `Ok`; only disabled
  radios is `Denied`; access turned off in Settings is `NeedsConsent`, any other refusal `Denied`;
  no new state in time is `Os(ERROR_TIMEOUT)`, and the switch may still land, so the caller reads
  the state and does not retry. Radios already switched stay switched when a later one fails, and
  once the caller has stopped waiting no further radio starts to move.
  Every call runs on a thread of its own in the process's multithreaded apartment, and the caller
  waits at most 15 s (est.), so any thread may call and a stuck OS call parks that one thread and no
  worker. The first call adds a reference that keeps that apartment alive for the rest of the
  process: the `windows` crate caches the radios class's factory, and the last thread leaving the
  apartment would otherwise unload the class under it, so the next call crashes. On the
  baseline laptop, with a debug build, a read took 19 to 57 ms the first time in a process and 1
  to 23 ms after that; `RequestAccessAsync` from an unpackaged, unsigned test executable answers
  `Allowed` without a prompt. The default tests only read; every test that calls a switch is
  ignored, so `SetStateAsync` from an unpackaged executable has not been run yet. The Native Wifi fallback (`WlanDisconnect` and the profile's auto-connect)
  is not built; it comes only if that hand run finds the radios API refused.

## 8. Bridge

`cay-bridge` is Chrome's native-messaging host, one per profile. Both hops carry the same frames,
`cay_platform::frame`: a 4-byte little-endian length (Chrome's native-endian on every target Cay
builds for) and at most 64 KiB, read as it arrives, so a length alone reserves nothing. An empty,
oversized or cut-off frame is an error, never a panic or a short message.

- **Relay.** It reads lengths only; a frame's bytes pass unchanged, so a bug here cannot act on a
  page. It exits unless its parent's image is named `chrome.exe`, or its parent is `cmd.exe` and
  that one's parent is, each created before its child (a later process can reuse a dead parent's
  pid). Chrome starts a host through `cmd.exe` unless a policy or trial makes the start direct, and
  both must work. A file can take that name, so this stops accidents, not same-user software. It
  connects only to a pipe served from its own folder, so a process holding the name while `cay.exe`
  is down gets no frame, and its backoff restarts only after `cay.exe` has sent a frame. It exits when
  stdin closes, and on a bad frame from Chrome, whose stream cannot be resynchronised. A release
  build idle on a closed pipe held about 1 MB of private memory on the baseline laptop.
- **`cay.exe` down.** It reconnects after 1, 2, 4, 8, 16, then every 30 s, and a message it cannot
  deliver is answered with `{"v":1,"id":0,"t":"error","code":"cay_down","msg_len":0}`. The id is 0
  because the relay does not read ids; `cay.exe` is the requester for actions, so after a loss the
  only request of the extension's that can wait is its `hello`.
- **Hello.** The relay keeps the port's first frame, which is the `hello`, unread, and sends it
  first on every new connection, because `cay.exe` admits nothing before a hello. Other messages
  are not kept.
- **Admission** (`cay-core::ext::admit`). `cay.exe` drops a connection whose client image is not
  under its install folder, or is unreadable, before reading from it; then one whose first frame is
  not a valid `hello` of protocol version 1 for a Chrome profile that exists. The handshake's
  version rule and replies, sessions and requests come with the rest of `ext`.

## 9. Model server client

`cay-core::llm` is the blocking HTTP client `cay.exe` uses to talk to its `llama-server` children,
over `ureq` with a hand-written server-sent-events reader. It never retries; whoever sends the
request decides that.

- **Loopback only.** `ChildClient::new` accepts only `http://127.0.0.1:<port>`, and its connector
  opens TCP connections to 127.0.0.1 and nothing else. No proxy (ureq would otherwise read the
  proxy environment variables), no redirects, no TLS. Every request carries
  `Authorization: Bearer <key>`, the per-launch key the child was given in `LLAMA_API_KEY`.
- **Calls.** `stream` posts to `/v1/chat/completions` with `stream` and `cache_prompt` always on;
  `health` gets `/health`; `slot_save` and `slot_restore` post `{"filename": …}` to
  `/slots/0?action=save` and `?action=restore`.
- **Request shapes.** `ChatRequest` has one constructor per call type and private fields, so a
  shape cannot be built wrong. Grammar text comes from the grammar builder unchanged.

  | Constructor | Messages | Sampling | `n_predict` | Grammar | `n_probs` |
  | --- | --- | --- | --- | --- | --- |
  | `route` | prefix (system) + suffix (user) | `temperature 0` | 40 | yes | 50 |
  | `route_free` | the same; stops at a blank line | `temperature 0` | 24 | no | 50 |
  | `clarify` | prefix (system) + suffix (user) | `temperature 0` | 16 | yes | 50 |
  | `click` | same | `temperature 0` | 8 | yes | 50 |
  | `step` | same | `temperature 0` | 12 | yes | 50 |
  | `score` | same, the suffix ending in the question | none | 0 | no | 50 |
  | `draft` | same + the route line as an assistant turn the model continues; stops at a blank line | temperature 0.7, top-p 0.8, top-k 20, min-p 0 | 400 | no | 0 |
  | `transcript` | a WAV clip as an `input_audio` part (user) + `language None<asr_text>` and the committed text (assistant) | `temperature 0` | 64 | no | 0 |
  | `slot_build` | prefix alone | none | 0 | no | 0 |

  The server continues a trailing assistant turn and rejects two. The committed text of a
  transcript loses its trailing whitespace, because the next token brings its own leading space;
  the stream then carries only the new text. With `n_predict 0` llama-server still samples one
  token and reports its top tokens, which is what `score` reads.
- **The stream.** Each chunk's new text goes to the caller's callback in order, with the top tokens
  of each position before sampling (`post_sampling_probs: false`). The stream ends at `[DONE]`
  with the stop reason (`Stop` or `Length`) and the server's timings (`cache_n`, `prompt_n`,
  `prompt_ms`, `predicted_n`, `predicted_ms`). Keep-alive comments are skipped. An event that is
  not valid JSON, has an unknown finish reason or is over 1 MiB is `Malformed`.
- **Abort and time limits.** Every request opens its own connection, which is never reused.
  `CancelToken::cancel`, from any thread, shuts that connection down: llama-server sees the close,
  cancels the task and closes its end, which ends the blocked read. The token shares the socket
  with the request rather than holding a duplicated handle, because on Windows a handle duplicated
  just after connect can refuse the shutdown. Windows does not wake a blocked read on a local
  shutdown, so a child that never reacts holds the read until the deadline. The connect timeout is 250 ms (est.):
  a loopback connect normally takes well under a millisecond, but one stalled for 21 s in about
  2,100 measured requests, and on Windows a refused connect takes about 2 s. The caller's deadline
  covers the whole request; missing it also closes the connection.
- **Errors.** `LlmError` carries codes and lengths only: `Http { status }`, `ContextExceeded` (the
  prompt is longer than `-c`; the caller asks a question, never retries), `Malformed { len }`,
  `Cancelled`, `ConnectTimeout`, `Deadline`, `Io(kind)`, and `NotLoopback` or `InvalidKey` at
  construction.
- **Privacy.** Prompts, audio and model output never reach a log, except the model's output in the debug log, which is off unless the user turns it on: `ModelText` and `ApiKey` print
  `..`, and `Message` and `ChatRequest` print kinds and lengths. `cay-core` turns on `log`'s
  `max_level_debug`, which compiles the trace level out of the whole build: ureq traces raw
  request and response bytes there, and its debug lines carry only URIs, addresses, state changes
  and an allow-list of headers (no `Authorization`). Cay's own log lines keep the levels above trace.
- **Tests** run against a loopback server inside the test that replays streams shaped like
  llama-server's. One ignored test runs against a real server:
  `CAY_LLAMA_TEST_URL=http://127.0.0.1:<port>` and, if the server has a key, `CAY_LLAMA_TEST_KEY`.

## 10. Model lifecycle

`cay-core::model` decides which model children run, on which tier, and when they load, trim,
unload and step down. `Machine` is a state machine with no I/O: it takes events (a hotkey-down or
tap, a command done, pending cards, the 1 s tick, a game started or ended, a load finished or
failed, a spill, a child that exited or hung, a VRAM or memory reading, a component installed or
removed, a vision task started or finished, suspend, end of session and a GPU driver reset) and
returns commands (read the VRAM budget, check memory, spawn, kill, trim, untrim, show a status
line, a state change with its reason, refuse vision). `Driver` runs the commands on `Processes`,
`Gpu` and `Memory`, answers each reading at once and holds every `ChildHandle`, so a child lives
exactly as long as the machine wants it. The caller supplies each child's launch line, which the
driver leaves bound to Cay (the launch default, see "Windows backend"); one input runs at most a
fixed number of events, so a cascade of readings and failed launches always ends. Health probes,
the offload line, spill detection and game detection are not here: they arrive as events.

- **States.** Dormant (no children, no timer), Warming, Active and Trim on a tier, game mode with
  its pair unloaded, loading or loaded, and Vision. Warming and a loading pair become ready only
  once nothing is loading and the RAM check has passed.
- **Tiers.** Chosen at each warming from the discrete adapter with the most VRAM: tier 1 (the
  router and Srota on the GPU) when the free budget holds both with the margin, else tier 2 (the
  small router and Srota on the GPU), else CPU mode (the small router on the CPU). A usable GPU is
  a discrete adapter whose budget holds tier 2 with the margin; without one, CPU mode always runs.
  The VRAM figures, the margin and the caps live in `ModelCfg::default()`. While the models are up
  the tier only steps down, one tier at a time, on a failed load, a partial offload, a spill or
  the RAM cap, and a lower tier lasts until the next warming. The island says "GPU busy" for
  tier 2 and "GPU busy: slower mode" for CPU mode on a PC with a usable GPU. A model that can't start
  on the card says "graphics card trouble" instead, and one that hangs there for 45 s
  goes straight to CPU mode.
- **Speech.** Hinglish through Srota on both GPU tiers. English only, through Moonshine inside
  `cay-stt`, in game mode and in CPU mode on a PC with a usable GPU. On a PC without one, or without
  Moonshine, which Cay can't install yet, Srota runs on the CPU unless the user turns `srota_on_cpu` off (it is on
  by default, since Hinglish is the default), else Moonshine; if Srota fails to load there, Moonshine takes over
  until the next warming. With neither, `cay-stt` still runs, to write the Hindi of cloud speech in Latin letters,
  so every install has IndicXlit.
- **RAM cap.** Once nothing is loading after a spawn, the driver sums private commit minus
  dedicated and shared GPU memory over `cay.exe` and its children, all from `Processes::memory`
  ("Windows backend", Memory, says why the GPU figures are subtracted and when they read 0). A
  process that is gone counts 0; one whose memory cannot be read for another reason counts as
  over the cap, so an unknown figure never passes, whatever the cap. The cap is a value per state
  (`RamCaps`), 2 GB in every state for now (ADR-0024): Warming and Trim share Active's, since they hold
  its children. Over the cap the machine takes one step and
  checks again until the sum fits: one tier down; in CPU mode, Srota gives way to Moonshine;
  below that every child is unloaded. A vision task gives the router back and the game-mode pair
  unloads. The island says "memory limit: slower mode".
- **Idle.** No command running and no pending card for 60 s trims the children's working sets
  and lowers their memory priority; nothing is unloaded, and the next command restores the
  priority. After `dormant_after` (5 min by default) every child is killed. A pending card holds
  off idleness for at most 30 min. `Machine::needs_tick` is false while Dormant, so the
  coordinator runs no timer then.
- **Games.** A game start kills every child at once, the GPU ones included, from any state. A
  command during the game loads the pair (the small router on the CPU and Moonshine) at below
  normal priority; the pair unloads 60 s after the last command. The GPU models stay off until the
  last game ends plus 30 s, then the machine goes Dormant. A suspend or driver reset during a game
  stays in game mode.
- **Vision.** Only from Active on tier 1, when the vision model is installed and the budget holds
  it in the router's place with the margin; otherwise the request is refused and the task goes on
  without it. When the task ends, fails to load or trips the cap, the router comes back.
- **Supervision.** A child that exits or hangs is dropped and respawned on the next use; one that
  fails while loading counts as a failed load. When every child is gone the machine goes Dormant.
  Suspend, end of session and a GPU driver reset kill every child.
- **Launching a server** (`flags`). `flags_for` is the one table of `llama-server` arguments, one
  row per child, and refuses a row missing its device, projector or slot folder. Layers are placed
  explicitly on the GPU, with `-lm mmap` on every child; the CPU router and CPU Srota take `-lm mmap`
  because the cap holds on the CPU only with it, and CPU Srota adds `--no-warmup` for the same reason.
  KV stays q8_0 on the routers. Game mode is `-t 4 --prio -1`; other CPU children use the cores less
  two, between 2 and 6. `Driver` adds what changes per launch: a free loopback port and a new
  32-byte key from `Crypto::random`, the key in `LLAMA_API_KEY` only, never on the command line, and
  keeps a `ChildClient` with both until the child is killed (`Driver::client`). `LaunchSpec`,
  `ApiKey` and the client print no key. The port is free when chosen, not reserved; a child that
  loses it fails to start, which counts as a failed load; until its exit is seen, the client could
  send the key to whatever took the port, a local process winning a race of milliseconds. Reading the child's offload line needs
  output capture on `LaunchSpec`, which comes next; until then the model thread reports every child that answers as fully
  offloaded, since `-ngl all --fit off` places every layer or fails to load.
- **Not installed.** Every model is optional. A state skips a component that is not installed
  and the island names it: with no router only rule commands run, and with no speech model
  commands are typed. Removing a component kills its child (the router steps the tier down,
  Srota switches speech to English only); a newly installed one is used from the next warming or
  game-mode load.

### The prefix on the CPU

On the test laptop's CPU the small router takes 37 s to read the trained prefix, so it does so once. The model
thread then has the server save its cache (141 MB) to `slots\<hash>`, through `<hash>.part` so a half-written file
never gets the name, and deletes any other file there. The hash covers the model, the build and the prefix. The next
load restores it in 0.07 s; one the server refuses is read and saved again. Stopping a command doesn't stop the
read. When a download ends, the models load at once, so the read is usually over before the first command.
Nothing the user said is in the file. It has no pinned hash: it is data the server checks as it reads, and software
that could change it already runs as you (threat B, section 17). On a GPU nothing is saved.

### Model files

`cay-app::install` holds the pinned list and the layout of `%LOCALAPPDATA%\Cay` (`--data-dir` names
another folder, by its full path): `models\<file>`, `llama\<cpu|cuda|vulkan>\llama-server.exe` and
`slots\` (below). A model counts as there when its file has the pinned size, and a build when its `.pinned` marker
holds its zips' hashes; a file reaches its final name only after its hash passed. The folder is stat'ed
again at each press and each command the rules miss, so a download finished while Cay runs counts at the
next command. A component counts only with a build to run it on: the big router needs a GPU build, and
the small one any build. Speech counts when all of its files are there, and so does the voice.

**Cay never runs an unverified file.** A child starts only if its model passes its pinned hash and its
build's folder holds exactly what the marker recorded when the zips' hashes had just passed: no file
changed, none gone, none added. Otherwise the start counts as a failed load, the next tier is tried, the
island says models aren't available, and `cay doctor` lists the file as missing and fetches it again.
Each file is read once a run, and again when its size or time changes, since the router and the CUDA build
are 2.3 GB, about 3 s (est.; `Crypto::sha256` measured 0.78 GB/s on the laptop, and a `cay doctor` over all
2.8 GB took 4.1 s). Only a child's first start of a run pays that. The marker lives beside the files, so it stops
corruption and a careless swap, not software running as you that rewrites both (threat B, section 17).

`cay doctor` lists what this PC needs, with each size and host, and `cay doctor --fetch-models` lists it
and then downloads what is missing (`cay-app::fetch`): always the CPU build and the small router, plus,
with a discrete adapter, the big router, Cay's voice and the CUDA build on NVIDIA or the Vulkan one elsewhere.

- **Hosts.** A download starts only over HTTPS on the default port at `github.com` or `huggingface.co`.
  Those two hand downloads to their own file servers, so a redirect, and only a redirect, may also reach
  the starting host's own: `release-assets.githubusercontent.com` from GitHub, a host under `.hf.co` from
  Hugging Face, whose names change by region and storage. Each hop is checked before it is requested, the
  environment's proxy is ignored, and no flag widens the list.
- **Trust.** Every file has a compiled-in SHA-256 and size, checked with `Crypto::sha256`. More bytes than
  the pin stop the download; a mismatch deletes the part file. TLS is the operating system's, through
  `ureq`'s `native-tls` on Windows. An answer that ends short counts as a try, so a host that sends nothing
  ends the run, and a disk that refuses the file stops it at once with the part file kept.
- **Resume.** Bytes collect in `<file>.part`, a run resumes it with `Range`, and a server that answers
  200 starts the file over. The whole file is hashed at the end, so a tampered part file fails too.
- **Builds.** A build's zips unpack through the system's `tar` into a temporary folder, which must hold
  `llama-server.exe`; the Visual C++ runtime that ships beside `cay.exe` is copied in, its files are recorded
  in its marker, and only then does it take the build's name.
  The zips are deleted then. `tar` refuses a `..` entry, strips a drive letter and, without the privilege,
  a link (checked on Windows 11's bsdtar 3.8.9), and its failure stops the swap.
- **The merged router.** `Manifest::merged_router` pins the fine-tuned file, which is fetched instead of the
  unmodified router and used wherever it is there. A manifest without it fetches the unmodified one, and
  `cay doctor` says so.

## 11. Hotkey

`cay-core::input` holds the hotkey state machine, the one place that decides what a press means.
It is pure: the caller passes every input with the monotonic time and acts on the outputs, so it
runs and is tested without the OS. Nothing is held. A press starts a voice session, which stays open
until the next press or its own end ([below](#voice-session)). With "Keep listening after a command" off in
Settings, or over a game, a press hears one command and the capture ends by itself, as the table says.

| What you do | What happens |
| --- | --- |
| Press, in Idle, Typing or Finalising | Listening starts; the release means nothing |
| Stop speaking | About 1.0 s of quiet ends the capture and the words are sent |
| Say nothing | After 6 s the capture ends and the island says nothing was heard |
| Press while listening | The capture ends and what was heard is sent at once |
| Press while a card or question shows | Listening starts with no island over the card, and the island takes focus so the keyboard can answer it |
| Esc, or a click on the listening island | The capture is dropped and the text box opens; nothing is routed |
| Emergency-stop hotkey, in any state | Everything stops; back to Idle |

States: Idle, Listening, Typing and Finalising. A second press, or the capture's own end
(`EndOfSpeech`), finalises the utterance and enters Finalising. A `HotkeyDown` before its `HotkeyUp` is
a key repeat and is ignored, and so is one within `REPRESS_GUARD` (200 ms) of the last press that
counted: the backend reports a chord that fires again while down as `Up` then `Down`, and a key can
bounce. Each press gets the next utterance id, which is the speech worker's `utt`, and a final
transcript is paired with the utterance it names. Utterances are routed in press order: one whose
final comes early waits for the earlier finals, so a key pressed again while a final is still decoding
starts a new utterance and both are routed in press order. The caller sends one final for every
finalised utterance, even an empty or failed one, since later utterances wait for it; a final for an
utterance the machine no longer awaits, such as one finalised before an emergency stop or a dropped
capture, routes nothing. In Typing, Enter routes the typed text and Esc or a focus loss closes the box.
In a session the end of speech gives `Next` in place of `Finalise`: the words go on their way, and the open
capture goes on with the next id.

### Voice session

The microphone stays open while Cay works, like a call. `coord/session.rs` decides what each utterance is.

- **What leaves the PC.** The capture finds the start of speech as well as its end, so silence is never
  decoded, sent or kept. Speech is, whoever's it is, until the words show that it was for nobody. Nothing
  starts early from half a sentence, and voice donation keeps nothing from a session.
- **The room.** The noise floor is the quietest 20 ms of the last 4 s, so a fan that comes on stops counting as
  speech. What the PC itself plays comes back through the microphone: while the output meter shows sound, a
  frame is speech only if it is 1.5 times louder than that sound has lately come back (est.). With headphones
  it hardly comes back, so nothing changes.
- **Whose words.** What the rules know runs at once. For the rest a planner decides. A new goal is planned with
  a note that it may be overheard, and `ignore` ends it with nothing done. While a goal runs, a one-word
  question (`meant_for`) says whether the words are about it, are a new command or are nobody's; no answer
  means nobody's. What asks it gets ready when words begin while a goal runs. The island shows what was ignored for 4 s.
- **More about a running goal.** The words join the goal as the user's own (`WorkerCmd::Added`). A question its planner is
  at ends then (`Unheard`), what it would have answered is not done, and the planner is asked anew with the words. A step
  already under way goes on to its end, and the planner is told of it. A card on show goes away unanswered, since it was drawn up without them.
- **Stop.** "Stop", "ruko" and the like end the work at the first pause and leave the microphone open. The stop
  hotkey ends both.
- **Answers.** An option's name, its place ("the second one", "dusra wala") or its number picks it. A planner's
  question takes any words said within 20 s (est.); later ones are first asked about as above. "Send it" sends
  and a card's own verb confirms it. A bare "yes", "send" or number that picks nothing does neither, as anyone
  nearby may say one.
- **Cay's voice.** Results and new cards are said in one or two short sentences (`coord/voice.rs`), and it stops when
  the user speaks. Words that began while it spoke, and are mostly its own, are dropped. A result is said
  brightly, trouble softly, and a question rises. The voice is Kitten TTS 2 Mini with one of its stock speakers for the
  whole line, Iris for English and Ananya for Hindi and Hinglish, set to the same pitch. It runs on the CPU in a process
  of its own, `cay-stt --voice`, which starts with the session, ends 60 s after it, and ends at once when a game starts.
  `Audio::play` plays what it sends. On the test laptop it loads in 2 s to 3 s and is heard 1.1 s to 1.8 s after a line is
  given to it, or 2.8 s when the line is one 160-character sentence, which is made in pieces. It commits 360 MiB
  loaded, 590 MiB after a line and 690 MiB at most. That is outside the RAM cap's sum, so only a PC whose models run
  on its graphics card gets it: with them on the CPU the two would pass 2 GB together.
- **The PC's own voice** (`Audio::speak`) says the line instead when the voice's files are not there or don't pass their
  hashes, while a game runs, when the worker has not begun a line within 8 s (est.), and, until Cay starts anew,
  once the worker has failed. It works offline too.
- **End.** A press, a click on "Mic on", "that's all", "stop listening" or "close yourself", 5 minutes (est.) with nothing asked of
  Cay, a game in front, or a microphone that can't be opened again.

- **End of speech.** The capture thread in `cay-app` (`coord/capture.rs`) judges each 20 ms frame's RMS.
  The median of the first 12 frames, about 240 ms, is the room's noise, lowered if the room later gets
  quieter; speech is at least 3 times that and at least RMS 150, the level `is_silent` calls sound, for
  5 frames in a row, so the click of the hotkey is not speech. The microphone also hears the Listen cue, so
  a run that begins in the first 500 ms (est.) has to last 10 frames (est.). Someone already speaking at the press
  counts from their first pause, when the floor falls and the earlier frames are judged again. After
  speech, 50 quiet frames end the capture; with no speech, 300 frames do, and it hands over no audio.
  The 30 s cap and a lost microphone end it too. The island stays on Listening until the audio is on
  the coordinator's thread, then turns into Thinking or the line to say, with nothing between.
- **Work begun in a pause.** After 15 quiet frames, 300 ms, the capture thread sends the audio so far, and
  `coord/early.rs` has Srota decode it. If the rules miss the words, it asks the router for the plan too.
  Frames count as quiet here only under twice the room's noise or RMS 100, whichever is higher, so a soft
  last word is not cut off. Nothing is shown, remembered or done with either answer until the capture
  ends with only quiet since that pause. If the speaker goes on, or stops Cay, both are dropped; if
  either failed, it is asked for again. On a PC where Srota runs on the CPU the decode waits for the end.
- **Words so far.** While someone speaks, the capture thread sends the audio so far every 25 frames, 500 ms,
  and `coord/so_far.rs` has it decoded again, one decode at a time. A word is settled once two decodes in a row agree on
  it and on every word before it, capitals and punctuation aside; at a pause every word is. `Coord::heard_so_far`
  is told at each pause and whenever the settled count changes, and a count that falls means a settled word
  now reads differently. The command's own words are decoded at the end as ever. Srota does this only once
  loaded, and only on the GPU, as a `Partial`, so a route or the final decode cancels it. Someone already
  speaking at the press is told of from their first dip in loudness, when the capture knows it is speech.
- **Acting before the last word.** Cay never acts on a plan a model has half written: it would gain almost nothing
  ([benchmarks](benchmarks.md)), and the end of a plan can change what it does. It does start on a whole command
  that is already said (`coord/begun.rs`). In "open Chrome and go to ...", Chrome opens once "go" is settled: the command is
  followed by "and", "then" or a comma, and by the first word of another. Only an installed app that fits the name alone,
  or a page at an address, opens this early, and never a game, a condition, or anything while a card is open or with
  Preview only. The command's own words then decide the rest. If they begin as before, what has run isn't run again,
  and a planner is told of it; if not, they are taken whole. Esc and stop end it, and what was opened stays open.
  The early words go to no router. With a planner picked, it is asked once for each press, after four settled words that
  are no command yet, what the goal needs open first (`first_place`). It gets those words and nothing of the screen. Its
  answer passes the same test as a command that opens something, and one that names a profile, comes late or doesn't
  fit is dropped.
- **Speech language.** "I speak only English to Cay" in the tray, or `--speech english`, changes only
  the language Srota's reply opens with, from the next press. It is kept for the next start, as every switch but Preview only is.
- **Cloud speech** (ADR-0026). Off unless the user turns it on in Settings, in the tray or with `--cloud-speech on`. The
  model thread then gives the audio to `crate::cloud` instead of Srota, while they speak and at the pause as
  well, on a thread of its own outside the GPU queue. Words so far go a second of audio apart, or a quarter of
  it once that is longer, since OpenAI bills all of it each time; one that fails is not said, and that press asks for no more. `cloud` talks to `api.openai.com` alone, with no proxy and no redirect, and
  gives up after 6 s (est.). A missing or refused key, or an empty account, turns the switch off; any failure
  hands the same audio to Srota, and the command's last line says why. `speech::names` then puts app names
  and command words written in Devanagari back into English, the speech worker romanises what is left, and
  the closing full stop goes, since it would end up in a name.
- **Clarifications.** An utterance whose press began while the island had a question open is
  routed as the answer to that question, even if the question closes before its transcript is ready.
- **Games.** While a fullscreen game is in front, a press captures without warming the models (the
  command runs in game mode), and Esc only drops the capture, because typing needs the island.
- **Esc.** The pill never takes focus, so Cay registers Esc through the `Hotkeys` trait only while the
  pill is listening and unregisters it the moment the pill closes; no other key becomes global, and
  Esc, Enter and digits otherwise reach Cay only while the island has focus. In Idle and Finalising,
  Esc does nothing here. If another app already holds Esc as a hotkey, `register` returns `Busy` and
  the caller must handle it: the pill then shows without Esc, and the capture still ends by itself, the
  hotkey or the emergency stop.
- **Wakeups.** The machine has no timers, so it never wakes Cay; the capture thread counts samples.
- **Not here.** Cards' arm delay and keyboard answers belong to the card layer. The machine is told
  only that a capture ended and that a final transcript is ready.

## 12. Route lines

The router model answers in route lines, never JSON. `cay-core::grammar` builds the GBNF text
that constrains its output for each request from the manifests (sent in llama-server's `grammar`
field), and `parse_plan` reads the reply into a `Plan`. Both take the same `Request` (the
transcript, the element list, the mode and the local clock) and share one set of rules, so the
grammar lets the model emit only lines the parser reads.

- **Lines.** The skill's short id, then one `|`-separated field per argument given, in manifest
  order: a word span for `name` and `span` (`4` or `2-5`, from 1, inclusive), the value for
  `enum`, digits within the manifest's bounds for `int` (0 to 999 when it gives none), `30m`,
  `1h` or `3d` (up to three digits) or a clock time `at 18:30` for `dur`, `$n` (an earlier line,
  from 0) for `ref`, an element id for `elem`, and for `flag` either `-` and a span (a negated
  name) or the argument's own name (a switch): "launch 007 on not the work account and turn
  wifi off" is `g|2|-6|wifi`. A skill with no arguments given is its short id alone. A span
  covers the entity's own words ("switch steam to my alt account" gives `S|5`). `t16.step`
  carries one or two actions instead: `k<id>` (click), `t<id>|<span>` (type the span into the
  element), `e` (Enter), `su` and `sd` (scroll). `-` alone means no skill fits.
- **Optional arguments.** An omitted optional argument has no field. Where leaving out different
  optional arguments would fit the same fields, each field goes to the earliest argument that can
  take it, so an optional argument is given with the earlier ones of the same shape.
- **Drafts.** `>` ends the line of a skill with `drafts = true` whose `text` span is given: Cay
  writes the text from those words, then waits for "send it" (`m|2|4-6>` for "mail Rahul that
  I'll be late").
- **Plans.** One to three lines. Every line but the last is a chainable skill, so a send is
  always the last line; the exception is a trigger (a `trigger.*` skill), which is always the
  second-to-last line, followed by the one `trigger_ok` line it runs: `1|1h` then `w|on`, or
  `L|2`, `4|$0`, `w|on`.
- **Requests.** A `Route` request allows every skill, and can leave out plans of several lines
  or triggers; `Click` allows one `click` line and `Step` one `t16.step` line of up to
  `max_actions` actions. A skill that needs an element appears only with a non-empty element
  list, whose ids are one character class in the grammar; without one, a step can only press
  Enter or scroll. A skill that acts on a site through Chrome, and a composite with such a step,
  appears only while Chrome's bridge is connected. What a page says (an element's name or role)
  never changes what a request allows. For the shipped skills, a 40-word command and a 60-id
  list, the grammar is about 2.1 KB (measured; `the_grammar_stays_small` holds it under 4 KB).
- **Provenance.** A span argument is the command's words with `Transcript` provenance of that
  span. A reference is `Ref` of its line and is also listed in `PlanLine::refs`. An element is
  `AppList` of the element list: the page labels it, so it never passes as the user's words and
  never names a recipient. Every other field (an enum value, int, duration or switch) comes from
  the router's reading of the whole command, so its provenance is the span of every word; the
  router chose it, so it never names a recipient either. A clock time is the next time the
  request's local clock shows it.
- **The one gap.** The grammar cannot order a span's two ends, so `5-3` passes it; the parser
  refuses it, and the reply counts as no plan.
- **The model's prompt.** A fine-tuned router reads the prefix it trained on, `evals/router/prefix.txt`
  (docs/training.md, "The router's prompt"). An unmodified one, which writes no route line under that
  prefix (measured on the 1.7B: 0 of 15 commands), reads `prompt::plain`: only the skills `cay.exe` can run, each with its
  examples' lines, read through its patterns (an example no pattern fits is left out). The file a router
  started on decides its prefix, however the folder changed since.
- **The model's reply.** `router::l2` reads the reply. A line
  is decoded first with no grammar and parsed; one that does not parse, or that its token cap cut off, is
  decoded once more under the grammar; a second failure says "I didn't get that." and nothing runs from an
  unparsed line. `-` is an answer and is not retried. This is the slow-grammar rule's chosen path, on from
  the first release.
- **Not built yet.** Low-confidence numbered guesses: the margin is read and kept in `PlanSource::L2`, and
  nothing acts on it. Vision skills are not filtered by tier or by whether vision is on: no shipped
  manifest uses `route = "vision"`, so there is nothing to filter, and the filter comes with the
  first one. The clarify grammar (one line for the pending task's skill, or `?`) comes with the
  Clarify call that sends it. A reference is `$n` without a field (`$0.url`): manifests declare
  no output fields, so the grammar could not list them.
- **Tests.** `crates/cay-core/tests/data/manifest_examples.tsv` gives every manifest example its
  expected line (or why no single plan carries it), and `generated_rows.tsv` is a sample of the
  synthetic command set with the generator's own reading of each line (`route_rows.py` makes
  it). Each line must parse to that reading and pass the generated grammar, through a small GBNF
  recognizer in the tests; property tests check that random valid lines read back as written
  and that the grammar and the parser agree on damaged ones. The rows are the test's fixtures, so
  they live beside it; `evals/router/` keeps the router's accuracy data. An ignored test sends the
  grammars to a real llama-server through `llm::ChildClient`.

## 13. Rules router

`cay-core::router::l0` routes an utterance without the model when a fixed table decides it;
otherwise it returns `Miss` and the model router takes the utterance unchanged. `Rules::new` builds
its tables from the manifests and the romanisation-variant lexicon, and is rebuilt when either
changes; `l0::route` only reads them. On the baseline laptop, release build, 50 skills and 500
aliases: building the tables takes about 0.4 ms, and routing about 0.02 ms at the median, 0.3 ms at
p95 and 1.5 ms for a 200-word typed message (`routing_stays_under_ten_milliseconds_…` holds a 10 ms
bar in a release build and 100 ms in the debug build CI runs). `cay-bench eval` measures its accuracy
over the synthetic command set (docs/evals.md).

- **Normalisation.** Lowercase, apostrophes deleted, other punctuation turned into spaces, each
  word mapped through `evals/lexicon.tsv`: the rules the evals score with (docs/evals.md).
  `router::normalise` holds the normaliser and the lexicon loader, and `cay-bench` scores with them.
- **Order.** The closed reply vocabulary first, then a manifest's `phrases` (exact after
  normalisation), then its `patterns`.
- **Replies.** `l0::reply` holds the one reply vocabulary: send, yes, a card's own verb ("delete
  it", "hata do"), no, "cancel all", numbers, and session control. An utterance is a reply only
  when the whole normalised utterance is an entry, at most four words, so "haan, aur Rahul ko bhi
  bhej" is a new command. Which card a reply applies to, the arm delay and "yes never confirms a
  send" are the card layer's; L0 only names the reply.
- **Numbers.** A bare number picks from the pending numbered list (cards, numbered guesses or a
  question) if there is one, else the overlay badge, else it is a reply. "click 7" and "badge 7"
  always mean the badge; "option 7" always the list.
- **Patterns.** `Manifest::validate` refuses a pattern that leaves out a required argument, has
  a slot twice, or has an element, duration, output or flag slot, which the rules cannot fill.
  A `{slot}` takes the words between fixed words. Every way of sharing the words
  between slots is tried. If the words can only be shared one way and it fits the argument kinds,
  it is a hit; with several ways, the one where every name snapped to an alias, so refusing one
  split never leaves a wrong recipient as the only reading. When a command fits two patterns the
  fuller one wins only when its fixed words contain all of the other's and more ("open {page} in
  notion" over "open {app}"). Any other double match with different readings is a miss, so L0
  never chooses between two skills.
- **Carriers.** A closed list of words said around a command is left out of phrases and patterns:
  "please", "hey", "ok", "zara", "jaldi se" in front, "please", "now", "abhi", "jaldi" behind. The
  reply vocabulary still needs the whole utterance, so "please send it" confirms nothing. A pattern
  ending in the message keeps its last word ("run it now" is the message), and a carrier before a
  name that a send or a public action starts or ends on is a miss, since "Zara Khan" and "Rahul Abhi"
  may be names.
- **Refusals.** A slot does not fit if it holds a clause word ("and", "aur", "then", "phir", "at",
  "when", "after", "before", "until", "jab", "baad", "tak"): it may be holding a second command or
  a condition. Free text does not fit if it starts or ends on a joining word or says what it is
  about ("ke baare mein", and in a message "something" or "about"), which asks for a draft. A name
  that matched no alias does not fit if it is over three words, or holds a joining word ("se",
  "on"), one of Cay's own subjects ("steam", "display"), or a word that points at the thing ("my",
  "the", "folder", "wala"), or the word its slot is for ("app" in an app's name, "page" in a page's).
  A saved alias may hold any of
  these. Each refusal is a miss, so the model reads the utterance.
- **Patterns left out.** `gmail.send` has none: its wordings are a brief for a draft, and an L0
  plan never drafts. `game.launch` has none: "launch" and "chalao" may mean a game, an app or a song.
- **Slot edges.** A slot starts and ends where a word as said does, so "mom,hi" is never shared between a chat and
  a message. An int is read as the grammar reads it: digits with no leading zero, within the
  manifest's bounds or the grammar's defaults. Element, duration, output and flag arguments are
  the model's, and so is the draft suffix: an L0 plan never drafts, so the words in a `text`
  slot are the message.
- **Value words.** An enum slot takes one of its argument's values, or a word that names one:
  "chalu" and "band" for `on` and `off`, "mirror", "laptop only" and "second screen" for the display
  modes, each only where the argument lists that value. They live in the router, not the lexicon:
  the lexicon holds spellings of one word, and the evals and the command generator use it too.
- **Labels.** "click Projects" against the names of the elements on screen is not matched yet:
  `Context` carries no element list until the overlay supplies one, so such an utterance misses
  and the model reads it.
- **App-provided lists.** Audio devices, Steam accounts and other lists an app provides are not
  snapped in L0 yet: no such list reaches `Context`, so a name not saved as an alias stays as the
  words said and the skill matches it against the list.
- **The bridge.** `Context::bridge` says Chrome's bridge is connected. Without it, a skill on a site,
  or a composite with such a step, is a miss, by the same rule the grammar uses
  (`grammar::needs_bridge`). The tables still choose first, so a refused skill never falls through
  to a weaker pattern that also matched.
- **Provenance.** A slot's text is the words as said, with `Transcript` provenance over exactly
  those words; a snapped name is the alias, with `Alias` provenance.
- **Alias snapping.** `router::alias` matches a name against the user's aliases of the slot's
  kind, negatives left out. An exact match wins; otherwise each alias scores 1 minus its edit
  distance over the longer length, after a fold that meets common romanisation variants ("Manaan",
  "Mannan" and "Manan" alike), and a name that matches only some of an alias's words ("Rahul"
  against "Rahul Bhai") scores less than a whole match. One alias above the threshold and clear of
  the next is the snap; two close ones are `Several`, which L0 turns into a miss, never a pick. The
  thresholds are estimates until the dev split calibrates them. `Aliases::set_usage` takes the
  counts `Memory::alias_usage` reads; they order close candidates, by uses and then by last use,
  which decides who stays when the guesses are cut to three. A near-tie stays `Several` however
  often one alias was used, so habit never picks a recipient.
- **Why not `frizbee`.** It is a local-alignment scorer built for filtering long lists as you type:
  it ignores alias text the name does not cover, so a misheard "Rahool" scores alike against
  "Rahul" and "Rahul Sharma", and its raw score has to be scaled by the name's score against itself.
  At this size (hundreds of short names) it is no faster: matching one name against 56 aliases takes
  35 to 100 µs with either. The edit distance needs no dependency and no `unsafe`.

## 14. Scheduler

`cay-core::sched` decides which tasks run and which step holds which lock. It is pure logic: the
coordinator passes each `SchedCmd` with the current time to `Scheduler::handle` and carries out the
returned `SchedEvent`s in order (start a worker, hand it its `HeldLocks`, take a lock back, cancel,
show a chip state, ask the user, write or delete a task row). It does no I/O and reads no clock, and
it asks to be called back with `WakeAt` only while something waits on time, so an idle Cay has no
scheduler wakeups. The figures below live here; the code names each as a constant.

- **Slots.** The 4 counts tasks that are running or waiting for locks. A task waiting on a card or
  parked at its limit holds no slot, so four waiting send cards never stall the queue. When the user
  confirms a card or says "keep going", that task runs at once even if 4 are already running, since
  their answer never waits behind other work; queued tasks start only below 4, so the count comes
  back down.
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
  not count), and during a game unless its command was spoken during the
  game. A step whose manifest says `only_opens` presses nothing, and takes `input` only so that two steps
  never fight for the foreground. The user's typing and mouse don't hold it up if they asked for it, or added
  to its goal, less than 30 s ago (est.); one of a routine, an agent or a line that has waited does wait
  (`SchedCmd::OnlyOpens`). Starting a game takes `input` back from every other task.
- **Cards.** A task waiting on a card holds no lock. On confirm it asks for its locks again, all at
  once, and the grant tells the worker to re-verify the target before acting; on a mismatch the
  card is shown again and the locks are released, and a grant the step had before its card
  still marks it as possibly acted. Locks and cards belong to an open step: a worker
  asks for neither before it has said which step it is on, so every grant is counted against a step.
- **Limits.** A step fails when it has run for its timeout; time spent waiting for locks, the user
  or a card does not count. A loop task asks "keep going?" after 25 steps or 240 s (est.) of running time,
  any other task after 10 min, and gets no lock until the user answers.
- **Stop.** `StopAll` ends every task and releases every lock in the same call, well inside the
  200 ms a stop may take.
- **Restarts.** The scheduler emits each task's row whenever it changes. A step with a side effect
  is marked as possibly acted in its row before its grant is handed out. After a restart every task
  comes back paused and nothing resumes until the user says so; a task whose step may have acted
  then fails instead of running it again, and a task that was waiting on a card starts at that
  step, opens it again and shows the saved card, so confirming it marks the step like any other.
- **Not here yet.** Pausing at sleep and re-checking `window` and `tab` locks on resume, and holding
  router steps while a vision task runs (`WaitingVision`), come with the power events and the GPU
  priority queue that report them. Asking after a long wait on the user's typing, and naming the
  lock a step waits on, are the island's: the scheduler reports each state change as it happens
  (`WaitingYou`, `WaitingLocks { since, on }`). On a stop, letting go of held keys and cancelling
  GPU requests and extension actions are the coordinator's, which owns the platform, the GPU queue
  and the extension sessions: `StopAll` ends the tasks, frees their locks and emits a `Cancel` for
  each started worker.

## 15. Executor

`cay-core::exec` decides what supervision a step gets and whether its arguments may be used, and
runs the steps. The decisions are pure: no I/O and no clock. A model fills slots in a plan; it
decides nothing here.

- **Class.** `StepPlan::new` takes the class from the manifest. A `runtime` skill takes it from the
  classifier, and is `Unknown` until the classifier has looked. An element the router picked under
  the click margin is at least `Unknown`. A classifier or a preview can raise a manifest's class,
  never lower it. A composite has no class: only its expanded steps run.
- **Gate.** `gate_for` returns one of four answers. Reads run. Local writes run, with Undo offered
  when the skill has one. Pay, buy and login are handed back. Destructive, public and unknown steps
  get a card that waits for "yes" and expires after 10 minutes; a send gets a card that waits for
  "send it" and never expires. It refuses a send with no full text or target, a "yes" card with an
  empty preview, and any card with no fingerprint to re-check. A trigger's task never gets a card.
- **Replies.** `on_reply` applies one answer to the pending cards. "Yes" never confirms a send, and
  neither does a bare number: "send 1" or "pehla bhejo" does. In a voice session a bare "yes" or
  number confirms nothing; the card's verb does. A click, or a key while the island has focus, still
  works; on a send card only once the full text has shown and with the card-buttons setting on. A
  reply is ignored until every pending card has been armed for 300 ms. With two cards that fit, Cay
  asks for a number. A number that does not fit its card confirms nothing.
- **Provenance.** `provenance_check` runs inside `gate_for`, so a step that fails it has no card.
  The skill must be in the task's plan, and a trigger's task runs only `trigger_ok` skills. On a
  supervised step: a recipient must pass `provenance_ok_for_send` and be this task's (text labelled
  as the user's words must equal the words at that span; an alias must be one the plan names), and
  a step names at most one. Text from a page, a list or an earlier line, and a model's draft (which
  carries `Page`), may sit only in a `text` or `ref` argument, whole inside the card's full text.
  What a send sends is always on the card. Other arguments come from the user; the one exception is
  a delete's target, which may be a listing of this PC's own files (`TaskProvenance::record_output`),
  never a page's or a web API's output.
- **Who holds it.** `TaskProvenance` is built from the plan and kept by the task's worker, not on
  the scheduler's task, which decides locks and slots and never reads arguments.
- **Step loop.** `Executor::run_task` runs on the task's worker and reaches the scheduler only by
  sending it commands. Each line: resolve earlier outputs (as text labelled with that line, never
  the user's words), `check` and `preview` with no lock, gate, then take the locks. A card releases
  everything while it waits. On confirm the worker takes its locks again and reads the world again:
  if the live target, the text, the class or the locks changed, the live chat is not the one the
  card names, or the compose box is not empty, the card is shown again, the change is said, and
  nothing has run. `check` reports the live target in `Precheck::target`, since a send's preview
  names it from memory; a send with none, or a declared send whose live target is not a chat, is
  refused. An answer counts only for the card as shown when it was given. A step with no card also
  reads the world again once it holds its locks, and is gated again on any change, with its locks
  given back first. If the scheduler takes a lock back before `run`, or a grant comes back without
  one, the step gives back the rest and asks for all of them at once, so no step waits for a lock
  while it holds another; a stop before `run` ends the task. `run` is called at most once per line,
  and a line that fails ends the task; after a restart the worker starts at the scheduler's saved
  step, so an earlier line never runs again. After `run`, only `window` and `tab` locks stay through `verify`. `Verified::No` fails
  the task; `Unknown` is reported and the task goes on. A `read` skill whose preview says it would do
  more is stopped, since nothing marked it as one that may act. `SkillRegistry` holds the skill
  objects beside the manifests.
- **Composites.** `exec::composite` expands a composite line into its manifest's `[[steps]]` before
  the loop starts, and each step takes its class, card and locks from its own manifest; the composite
  has no class of its own. `$arg` copies the line's argument with its provenance. `$n` and `$n.field`
  are the output of step `n` (a field is a string, or a list of exactly one: several venvs stop the
  chain before the delete), labelled with that step's index in the expanded plan, which is the
  number `record_output`, the events and the saved step all count, so a delete's target can come only
  from a local listing. `alias:me` is the one live row of that name in the argument's table, and is
  added to the aliases the plan names; none or two stop the chain. A fixed value has `Manifest`
  provenance, which steers a step and never names a recipient. A step whose required input comes only
  from an absent optional argument is skipped; a reference to it stops the chain. The flag forms (a
  negated account, the Wi-Fi trigger pair) are not built, so a line carrying a flag is refused
  rather than run without it.
- **Runtime classes.** A `runtime` skill's `check` reports the element it would act on in
  `Precheck::looked_at`, and `classifier::classify` picks the class from the role, the name and the
  form; with none the step stays `Unknown`. On a manifest skill it can raise the class and never
  lower it. Closed tables hold the verbs in English, romanised Hindi, Devanagari and the common
  European and Indonesian words, matched as whole words: pay, buy, checkout, book (but not a book to read: "Find a book"), login, sign-up and
  any form with a password or one-time-code field are handed back; send, forward, post, publish,
  share, comment, reply wait for "send it", which a click with no full text to show cannot get;
  delete, remove, trash, clear get a delete card; like, follow, star, subscribe a public card; words
  that commit or answer a page's own question (submit, confirm, ok, continue, save, archive, block, turn in, vote, voice call, restart now)
  and a click that submits a form wait for "yes". In a planned goal only the first word of a row's or a link's name of five words or
  more counts, since the rest is a title (`press_name`), though "pay" and the like count anywhere in it. The one exception is a real link whose name
  begins as a title does and only talks of it ("How to buy a house"); what can't be told from an offer ("Buy or rent?", "Book review: ...")
  is held back. The riskiest signal wins. Unknown is the default:
  only a link, tab, menu or scrollbar with a name the tables can read, Enter in a search box, and a click in a
  text box or the user's own words going in one, run without asking, and a verb still raises them. The last two
  press no Enter, so there a word such as "reply" only says what the box is for. Enter in that box and the button beside it
  still wait for "send it". So does a button that adds to a shop's cart, basket or bag: it costs nothing, and paying is
  still handed back. Words from a page or a model, and any with a line break, are shown first. Every other role, a menu's items included, waits
  on every site, since the app's own UI is how Cay works it and per-site knowledge is never required.
  So does a name the tables cannot read (empty, or with letters that are not ASCII and no verb). The re-check before
  acting compares the element, so a label changed after the look shows again or is handed back.
  **What this cannot see:** page text only ever matches a table, so it cannot lower a class, but a
  page can label a link "Projects", or use a language the tables lack, and have it send. The first
  skill that reports `looked_at` must pass the untrimmed accessible name, or padding pushes a verb
  out of it.
- **`input`.** A look reads the world, which can outlast a batch, so a step's re-read holds its other
  locks and not `input`; it asks for `input` last, and only `run` holds it. The `run` of a skill that `only_opens` doesn't
  see it in its `ctx.locks`, so a press there would fail. `input` is the one lock a
  step may wait for while it holds others: nothing holding `input` ever waits, so no cycle can form. A step
  asking for anything else gives back what it holds and asks for all of it at once, and one kept from
  `input` by the user or a game waits holding nothing. A read of the target older than 100 ms when `input`
  comes is done again.
  During `run`, `Ctx::turns` gives `input` up and gets it back: a step calls `ensure` just before
  each press, which waits for `input` if it was given or taken back and checks that the target
  window is still in front (`Denied` if not), and uses both as `type_text`'s `between`. A planned goal brings its
  window back once per press (`InputTurns::bring_back`) when another came over it, waiting for `input` as for a press, so never while the user
  types or clicks nor over something full screen, and then looks at it again. A `Busy` before
  anything went out gives `input` back, waits for the modifier to go up, looks at the target again and
  presses; a `Busy` partway through a text fails the step, since part of it went out.
- **Preview only.** While `Executor::preview` is on, a step looks and is gated as usual, then says what it would
  do and whether it would ask (`TaskEvent::Would`), and no skill runs, reads included, since opening an app
  counts as one. The switch is read again after a card or a lock, so turning it on also stops a task already
  going. `Skill::place` gives the rectangle the island outlines.
- **Timing.** Each step that ran reports how long it looked, waited, acted and checked (`TaskEvent::Timed`), with
  its skill's id and no user text.
- **Not here yet.** The action log, the file-based registry loader, model calls inside a step, and
  ending or folding a card when it expires
  (`on_reply` only stops counting it).

## 15a. Screen path

Cay works an app with no adapter by reading its screen and using its UI. `cay-core::perception` is pure:
elements in, list out. `cay-core::screen` holds the `t16.step` and `screen.send` skills, and
`exec::screen` the loop.

- **Reading.** `Screens::read` goes down the ladder: the page's DOM when the extension is connected and
  its active tab is the one this window shows, then the accessibility tree, then `VisionSeam`, which
  nothing fills until the vision path lands. A window above Cay's integrity is refused. Chromium has no
  page tree until it is first queried, so a first read with no document looks once more after 150 ms. In
  a browser it keeps looking for 1.5 s: four public pages took 0.5 to 0.9 s to appear on the test laptop. For a
  planner, whose question takes about a second, the first look that finds a page just opened waits until it has stopped growing, 1.5 s
  (est.) at most. After a link in a browser it first waits up to 0.6 s (est.) for the page to leave,
  which the window's title tells, since the page it leaves is what shows first. After a search, which is Enter in a search box
  or the press right after typing in one, it waits up to 2.5 s (est.) from the press, also when nothing has changed yet. That ends sooner when
  most of what the page showed is replaced, as on a page that filters in place, and 0.6 s after the address in the browser's own
  box changes. Then the page is given time to fill in, whether or not a sign came.
- **The list.** At most 60 elements and 250 tokens (estimated high from bytes), nearest the focus first,
  numbered in that order, `<id> <role> "<name>" [<state>] [@<hint>]`. A control inside a wrapper Windows
  reports as offscreen is not listed, so a step asks rather than finds it. In a browser only what lies inside
  the document is listed, so its own tabs and toolbar are not the app being worked. Names are at most 40
  characters, with control characters, quotes and the grammar's symbols removed, and a password field is
  `<redacted>` whatever built the element. Read text travels as `PageText`, whose `Debug` hides it and
  whose only argument form is labelled `Page`, which the executor never lets name a skill or a recipient.
- **A step** acts on one element by id. Its class comes from the classifier reading the element as it is
  now, never from the chooser: plain navigation runs, any other click waits for "yes", a send for "send it", and pay, buy and login are handed back. In a planner's goal `classify_in_goal` also runs plain buttons and typing without a card (ADR-0027). The classifier reads the label and any text the tree shows inside the control; Chromium shows links and buttons as leaves (measured on Chrome), so through the tree a web page's `aria-label` can still hide what its control shows, and the extension's list must carry both. A link with no real target (`#`, `javascript:`, or none reported) is a button. A button that would ask "yes", beside a box holding a draft, may be what sends it, so it asks "send it", with every filled box on the card. Enter runs free only in a box whose name starts with "search" or "find" (or the Hindi); a box that lies this way is the header's limit below. Some boxes are named only by the hint they show while empty (WhatsApp's search), so a read remembers what a box was called and gives it that name once it is filled. A password anywhere on screen hands
  back everything but plain navigation, since the tree has no forms. An element's action (`Invoke`) needs no
  focus, so it runs without `input`; with none, a real click at its centre. Right before it acts, the element is read again: same name, the cursor still on it for Enter, the same chat and box text for a send, no other window on top at that point, and for a real click the page itself: Cay waits up to 0.8 s (est.) for the
  element to hold still, takes a point on it that nothing in the window covers, and works that point out again right
  before the press. With no such point it says what is in the way. It is then read back, and the
  next step is chosen from that read. A send reads back until its box empties; with no box or no read it says to check, never that it failed.
- **The same element.** A list can move while a chooser thinks: a new message pushes the rows down, and the row that
  is now where the chosen one was may look just like it. So a step finds its element by identity first. When that is lost, a
  name that several share counts only where it was, and a name only one has counts anywhere. `cay-bench clicks` checks
  this on a page of its own that gains a row a second and has covered, nested, wrapped and sliding things to click: the page says what was hit.
  `cay-bench clicks --front` clicks nothing and says how many controls of the window in front a click would reach.
- **The loop** stops and asks after 25 steps or 240 s (est.) of its own time (not waits on cards or locks), after
  two steps in a row that changed nothing, when an id or an element is gone after one more read, or when
  the chooser asks. A planner is told of a step that failed and looks again, up to three in a row, but never after a send. `StepChooser` is the seam for the model's choice, which runs with no lock held. The
  scheduler's own limit on a loop task stays as the backstop. `TaskEvent::Asked` carries why and the steps
  so far; the answer is a new command until the coordinator lands.
- **Page skills** (`browser.open`, `page.press`, `page.media`, `page.text`) are rules over the same step, for
  any site: there is no table of sites. `browser.open` takes an address or a web search and only `http` and
  `https`; the browser and the profile come from what the user said, matched against the profiles the browser
  lists. `page.press` ranks elements by how their whole name matches the words said, drops a list row that only
  wraps the matching link, and asks when two still tie. A press keeps the class the classifier gives it, so a like
  waits for "yes". `page.media` presses a player's own button without asking, since a fixed table names it, but
  not with a password on the screen. `page.text` presses Enter only in a box read as a search box.
  `cay-bench page --url URL --say COMMAND` runs commands on a real page in a temporary profile and declines
  every card.
- **A send** (`screen.send`) reads who from the screen: the box is the lowest in the focused text box's
  column, or the lowest one, and the header is the top band of named text above it, in its column, so the
  chat list beside it and the messages below the band do not count. It must name the recipient the user
  gave, by whole words, on the band's top line, or there is no card, so a status line naming them under
  someone else's name does not pass. The card shows what the screen says, without invisible characters.
  Nothing is touched before "send it". Then: the header and the cursor are re-read before every press and
  batch, with `input` asked for after that read and the read done again if `input` took over 100 ms. The text
  goes in by typing or by paste (a line break, or over 400 characters; the clipboard is saved and put back
  unless the user copied something meanwhile, and the user is told if it can't be), the box must hold
  exactly what the card showed, and one press of Enter sends. It counts as verified when the box is empty
  and the text shows once more than before, in the same chat; text left in the box says "wasn't sent", and
  it is never tried again. Real keys go to the foreground window, which is checked just before each send
  and between batches. What is left is under 40 ms of one batch of plain text if a window takes the front
  during it; text has no Enter in it, and the press has its own check. The residual risk: a page can draw any
  header it likes, so the header is only as true as the app.
- **App notes** (`skills/app_notes.txt`) are optional data, picked by the window's title: a channel name, a
  send key, a way to enter text. A page can pick one by its title, so no field may change who a send goes
  to or what the card asks for.
- **Reader lifetime.** An open reader keeps other apps' trees on, so `A11y::release` closes it. A loop
  releases it at its end when no other task is reading; the coordinator does so when the island closes, and
  ends a `screen.send`'s reads (`Screens::end`), which keep what the screen showed until then.

Measured on Chrome 156 with no accessibility flag (`cay-bench s28 local`, debug build): the first read has
no page and the next, 100 ms later, has it; warm p95 145 ms with no rows, about 225 ms with 300 rows below
the fold, 484 ms with 2,000.

### Instant commands

`cay-core::screen::quick` holds skills for scroll, volume, brightness, tabs, keys, typing into the focused box and
clicking under the pointer. Their manifests sit beside the code and not in `skills/`, because the trained router's
prefix is made from `skills/`, so only the rules reach them. "Again" and "a little more" repeat the last one for 15
seconds (`L0Result::Repeat`), the second at half size. Enter is never pressed by one, and a key that deletes or
closes gets a card.

### Text into a terminal

`screen::deny` reads text about to be typed into a terminal or a code editor's one, and the step is refused, with
no card to confirm, if it would delete, format, shut down, turn Defender off or run something fetched. The text is read
as written and again without what a shell drops (carets, backticks, quotes inside a word, characters nobody sees) and
with cmd's `set` values filled in. It is a list of known forms, so
it catches mistakes and not a determined author. `Console::write_input` has no check of its own: whoever
calls it checks first.

## 15b. Planner

A goal no single command fits is worked out one step at a time by a language model (ADR-0027). It is off unless the
user picks one in Settings, with `--planner` or with the `planner` key in `settings.toml`, which is read at start. A change
in Settings counts from the next command; a goal under way keeps its planner.
`cay-core::planner` holds the loop's side and knows no service: `Planner` is a `StepChooser` for the loop above, and
`Mind` is the one question it asks. `cay-app::planner` holds the models.

- **Who plans.** `Choice::read` takes three forms: a company Cay keeps a key for (`anthropic:<model>`, and `openai`,
  `gemini` or `openrouter`), a server with the chat completions format and no key (`<address>#<model>`, plain `http`
  only to this PC), or, only in a build with the `cli-planner` feature, a command-line program the user is signed in
  to (`cli:<model>`, with `@<folder>` for a sign-in kept apart). `Choice::usual` is the model a company starts with.
  `Chat` speaks HTTP with no proxy and no redirect, so the key and the screen go to one host. It opens the
  connection when a question is coming, and asks a company's model for low effort unless the model turned that down. `Program`
  starts the program once for each question with no tools, no settings and no saved session, so all it can do is
  answer. A question gets 60 s (est.); a busy or silent server is asked once more. Nobody waits for the answer to one that
  was stopped: the program is ended, and a request ends by itself on its own thread.
- **What starts a goal.** `Coord::route_model` gives a planner every line the rules miss, but only for the user's own
  words said now: `By::User`, or a joined command that hasn't waited yet. A coding agent's, a routine's and a waited
  step's words go to the router model. With a planner on, the router gets no early start at a pause. The task is a
  `TaskKind::Loop`.
- **What it may do.** `TaskProvenance::for_goal` allows `t16.step`, `app.launch` and `browser.open`, and `page.media` only
  when the goal asks for full screen (`fullscreen on`), and nothing else.
  Every step is a step of the executor, with the same gate, card, re-check and locks as any other. Text it types
  counts as the user's only where every word of it is in the goal; the rest is labelled `Page`, so it has to be
  shown whole. A press that is public or deletes, in a goal whose words don't ask for one, is turned down the first time with the
  reason (`Planner::take`), so no card comes for a planner's slip. Chosen again, it gets its card as ever.
- **What Cay does itself.** The first question also shows one example of each skill that needs no window, from its manifest.
  The answer may then be plain commands (`do "set volume to 30"`) in place of places to open. The goal ends there, and
  `Coord::run_planned` runs them in order as joined commands, each through the rules, gate and cards like any other. One
  the rules can't read becomes a goal of its own, which can't hand anything back. After a screen is shown, `do` is refused.
- **The opening.** The first question holds the user's words and no screen. Its answer names up to six places to open,
  or says the goal is about the window in front. Later an "open" or a "search" must be one of those, or be made of
  words in the goal. An address must be in the goal whole, but for a leading `www.`. An app name no app here has is tried as a site if
  the goal holds it, and the next question says so; a name the goal doesn't hold opens nothing. The planner is told of up to two
  opens that fail. If the opening named one browser profile, later addresses open in it too.
  The goal works in the window in front once the step is done. When what was opened could not be seen, as with a browser slow to start,
  it moves to whatever else comes to the front, never to Cay's own windows, until its first step in a window.
  A `wait` lasts 1 s, or ends once there is something to use, or a search box, where there was none.
- **The look.** `Screens::moved` turns on a wide read: up to 200 elements and 6,500 tokens, in the window's order, with
  numbers for ids, the first 90 characters of each name and what each box holds. The window's own minimize, maximize and close buttons are left out. With it go the title, the first 6,000 characters (est.) of text, every step done
  and the goal. Text that goes on says so, and each `scroll down` adds the next 6,000, up to 24,000. The text is the page's own from its start, on show or not, or an app's text elements. If the
  read finds a password box, nothing is sent and the loop asks. Runs of 12 or more digits become `[number]`.
- **Between windows.** `keep` holds on to the window's text, up to 12,000 characters (est.) and only for this goal.
  `type 12 "text" kept` types it after the planner's words, as `Page` text. Each question then holds its first 400 characters. It
  also holds what it was shown of the window it left last, and the first 3,000 characters (est.) of the five before that, so facts read on two sites can both be used in a third. The same text
  is not typed twice in a row into a box. New words in a search box replace the old ones, and so does `type 12 "text" over` in any other box, except where that
  holds over 600 characters (est.). Where it may be a message the user began, the planner is told that once and has to say it again. Also, nothing is sent from an empty message box, and the same message goes to the same chat once in a task.
- **The answer** is a short command line (`click 12`, `type 12 "text"`, `open "name"`, `done "summary"`), and words
  around it are skipped. A `type` or a `click` that can't be read ends the answer there, so no `enter` after it runs, and one
  cut off at its limit is marked, so half a command never passes for a whole one. `Ask.enough` says when an answer still
  being written holds all that is read of it: a command nothing can follow, the first words of an explanation, or a "yes". `Program` reads the answer as it is
  written and stops there, since models go on to explain, and a check in real use took 2.6 to 6.2 s for that. One that can't be used goes back with the reason, three tries in all, then the loop stops and says so.
- **Several steps at once.** An answer may add up to four lines that follow for certain, and the opening may add
  `find "words"` after a place, for the one search box there. While a page just opened has none, that waits up to three times,
  and no more once a page that shows enough stayed the same for a whole wait. `Planner::go_ahead` takes them one at a time, each by role
  and name on a new look at the screen and through the gate like any other. A step that changed nothing, a missing thing, an
  answer from the user or a failure drops the rest. A `done` said ahead is always checked, and a "no" to it
  doesn't count as the first.
- **Ways that worked** (ADR-0029). `planner::way` turns a goal that ended well into a `Way`: its words and the steps that can
  be taken again. `Coord::recall` finds one that `fit`s the new goal, the same words first, and `Planner::going` sets out on it; where
  it doesn't fit, the planner is asked. Commands a goal came down to run at once the next time. `Coord::learn_goal` and
  `commands_ended` keep a way, `way_failed` takes its steps away after a failure, an undo or a correction.
- **What was asked before.** `Coord::lasts` keeps the last three commands for ten minutes. `Planner::since` tells the planner of
  those among them that it had itself, since only it can tell that "something math related" goes on from a video: their words, whether they were
  reached, and the steps and end of the latest. So "continue" takes up a goal that failed or was stopped, and after one that failed also the commands that were
  to come after it. A command Cay did itself is told only if it was the last and `follows` says the goal points back at it ("no, the other one"), and
  only its words; of one about memory nothing. If `corrects` says a goal puts the last one right, it is kept with that goal's words as what the user added.
  What the user said for an earlier goal counts as their words when something is opened. A goal whose steps rest on such words is not learned as a way.
- **Asking the user.** `ask "question?" "choice" "choice"` is `Choice::Question`, with up to four choices. The task gives up its
  locks and waits on a card that never expires; the wait doesn't count towards its time. The answer, a choice or any
  words, is sent back as `WorkerCmd::Said`, is a step the planner is told of, and joins the user's words for what may be
  opened or typed. The gate and the send card stay as they are. Cancel or "stop" ends the task. A third question in a row, with
  no step between, ends it too. An `ask` with no choices and no question mark only says why it can't go on (`Choice::Ask`).
- **Done** is checked by a second question, to a small model for Anthropic's, else to the same one. A "no"
  goes back to the planner with what is missing. After the third the goal ends as not reached, with the planner's own
  summary of how far it came. A checker that can't answer holds nothing up. The
  summary is the task's last line (`TaskEvent::Told`), and `TaskEvent::Doing` names each step on the island.
- **Trying it.** `cay-bench page --url URL --planner WHO --goal GOAL` runs goals on a real page and declines every
  card. What the page shows goes to that planner, so use public pages.

Nothing asked or answered is written to a file or a log. An error line says who failed and why, never what was asked.

## 16. GPU queue

`cay-core::gpu` is the one sender of every GPU request, one at a time across all children. It is
pure: the caller passes the time, acts on the returned `Action`s (`Start`, `Cancel`, `Finished`,
`DeadlineMissed`) and reports each stream's end. `gpu::run` drives one stream through the
`Transport` seam, which `ChildClient` implements.

| Priority | Calls |
| --- | --- |
| `P1Newest` | `FinalTranscript`, `CapDecode`, `Route`, `Clarify`, the newest command's `Draft` |
| `P2TaskStep` | `Click`, `T16Step`, `VisionStep`, `Score` |
| `P3OlderDraft` | An older `Draft`, `Plan`, `Extract` |
| `P4Partial` | `Partial`, `Speculative`, `SlotBuild` |

- **Abort.** A request more urgent than the active one cancels it once, by dropping the connection.
  `Draft`, `T16Step`, `Click` and `Plan` go back to their original place in line and start again
  with `resumed`, re-reading their suffix; any other kind ends as `Aborted`. An explicit `abort` or
  `abort_all` ends a request for good.
- **Image encode.** Between `encode_started` and `encode_finished` the active vision step is never
  cancelled; a request or abort that waited takes effect when the encode ends.
- **Staleness.** A new `Partial` replaces one waiting for the same child, and one that waited longer
  than `PARTIAL_CADENCE` (500 ms, est.) is `Dropped`, not run. No other kind goes stale.
- **Locks.** A request carries its step's `HeldLocks`. One without the shared `model` lock, or
  holding `input`, ends as `NoLock` unsent, so nothing passes through the queue without the
  scheduler's grant. The queue is the only caller of `gpu::run` and `ChildClient::stream` by
  convention, which the driver's code has to keep.
- **Deadlines and children.** No deadline is under `MIN_DEADLINE` (2 s). `tick` reports a miss once,
  and `next_wake` is `None` while idle; `active_deadline` is the floored deadline to stream with.
  `child_gone`, or a stream that ended `ChildGone`, ends a child's requests and refuses new ones until
  `child_up`. A lost connection doesn't prove the child died, so on `ChildGone` the driver probes
  `/health` and calls `child_up` once it answers.
- **Driving it.** The model thread ("Coordinator") owns the queue and runs each stream on an HTTP thread of
  its own. A request with no step behind it carries `Scheduler::model_grant`, the `model` lock alone.
- **Not here yet.** Srota behind the speech worker's pipe, where a running partial cannot be aborted, comes
  with the code that needs it.

## 17. Island

The island is built in three layers, so its look can change without touching what it does.
`docs/island-spec.md` holds its states, sizes and copy.

- **State machine.** `cay-app::island` decides what shows, which input counts and when focus moves.
  It is pure: every call takes the time and returns effects (show, hide, take focus, send a command),
  and it owns no OS object. `cay-app::ui` feeds it on the UI thread and carries out the effects; it
  only ever sends to the coordinator, so the UI thread never waits on a worker.
- **Scene.** `cay_platform::Scene` is what is drawn, in plain types. A control in it is an id and a
  label; the backend reports the id and never knows what the control does.
- **Window.** `cay-platform-windows::island` owns the window, the message loop, DirectComposition,
  Direct2D, DirectWrite, the tray icon and the UI Automation provider. `layout`, `draw`, `motion` and
  `companion` hold the whole look, with text measured through a trait and time passed in, so layout and
  motion are tested without a window. The window
  procedure only records what arrived and the loop acts on it afterwards, so a call into Windows that
  sends a message back cannot re-enter anything. `WinOverlay` and `WinTray` only queue a command and
  post a message, so they work from any thread.
- **Drawing device.** Windows' software rasterizer (WARP), on every PC. A hardware device on the
  integrated adapter still made the swap chain load the discrete GPU's driver and run on that GPU. On
  the baseline laptop, cold, in a release build: the device's private memory is 4 MB against 64 MB, its
  first frame 62 ms against 489 ms, and the discrete GPU does no work. A later frame takes under 1 ms
  of CPU, and the swap chain reaches the screen the same way (read back through Desktop Duplication).
- **Keys never leak into a card.** A key reaches the state machine only while the island has focus,
  and a card appearing never takes focus: only a hotkey tap, a click or the tray does. A card that
  arrives while the text box or the listening island is open waits behind it, and starts again when it
  comes back. Enter in the text box routes the line and is never a reply. A key down when the card
  appeared, or when focus arrived, or repeating, counts for nothing until it comes up. Letters typed on
  a focused card form a reply line, which Enter sends with the time of its first key.
- **The arm delay runs from what was on screen.** It starts at the later of the card's own time and
  when the frame holding the card was presented, and nothing counts before that frame. A key or click
  is judged at the time Windows gives it, not when the loop reads it, so one that waited behind a slow
  frame came before that frame. The window goes up only after its frame, so it never takes a click on
  nothing. Cards that move up when one above them goes arm again, so a click on its way cannot land on
  the wrong one.
- **Focus goes back on key-up.** While the island has focus and a key is down, neither focus nor the
  window moves, so a held Enter or Esc cannot repeat into the other app.
- **The send gate's "full text shown".** The backend reports each drawn frame by its version and
  whether all of its body has been in view. Only a report for a frame of the cards themselves counts,
  and the state machine keeps it until the card changes or goes behind something. A card with new text
  starts scrolled to its top.
- **Size.** The window has one size, the swap chain's, and never moves while the island changes shape
  inside it. A window region as large as the island now or at its target keeps clicks beside it with the
  app below. The island's height follows the content up to the maximum, and past that the body scrolls
  by wheel or the arrow and page keys while the buttons stay put. A live transcript and the text field
  keep their end in view.
- **Motion.** `motion::Stage` steps springs for the size and the companion and says when the next frame
  is due: with the display's next refresh, at a time, or never. While one is due the loop waits on
  `DwmFlush` and takes every queued message between frames. A card counts as seen, so its arm delay
  starts, only with a frame where its text has faded in and the island has room for all of it.
- **Idle.** Nothing is timed while hidden except one timer at Dormant's 5 minutes, which gives the
  drawing device back; the next frame makes a new one. A settled island draws nothing but a blink every
  few seconds, or about 30 frames a second while it thinks or shows a spinner.
- **Waveform** (`island::waveform`). `Overlay::meter` hands out a `Meter`, one shared atomic number. The
  capture thread writes each 20 ms frame's RMS to it, which it works out anyway to find the end of speech,
  and 0 when it closes; the UI thread reads it with each frame it draws. No audio crosses, nothing is
  queued and neither thread waits or wakes the other. On AC the frames keep to a 60 a second schedule on
  whatever refresh comes next, so a 165 Hz display draws no more; on battery or with reduced motion the
  loop sleeps on a timer between frames, whose 15.6 ms ticks make that 32 and 16 a second. The power
  source is read again when Windows says it changed. The waveform exists only while the view is Listening.
- **Keyboard.** Tab moves `Scene::focus` through `View::controls`, the order a screen reader meets them in, and
  the window rings that control. `island::ring` keeps the ring by card, so it never slips onto another when one goes.
  Space is a click on it, through the same checks; Enter answers as before unless the ring is on another control.
  Tab scrolls its control into view, and `layout::Seen` keeps text it jumped over from counting as shown.
- **Details.** A failed step carries a code (`SkillError::code`, or the executor's own words) and its skill. The
  coordinator sends them as `UiEvent::Details` right before the `Error`, with the skill's summary from its manifest:
  no argument, path or sentence is ever in them.
- **Accessibility.** `uia::nodes` turns a scene into the element tree as plain data, and a test
  compares it for every state. The provider serves that tree: the island is a `Pane` named "Cay",
  and buttons and options have `Invoke`, the text field `Value`. A change of state raises one
  live-region event, and the control with the ring, or the text field, has the keyboard focus, with one event
  when that moves. A provider only reads the tree and posts what a client asked for to the UI
  thread, since UI Automation may call it on any thread. Its three main interfaces are declared by
  hand, because a provider must answer "none" with `S_OK` and a null out-pointer and the bindings'
  traits cannot write one. The window tells UI Automation when it is destroyed.
- **Settings window.** `cay_platform::Page` is a window's content in plain types, as `Scene` is the
  island's: groups, rows, switches, one text field and a footer. `cay-platform-windows::island::page` draws any
  page and reports presses; the window is made hidden at start, has a drawing surface only while it shows, and
  redraws only on a change. `cay-app::settings` builds the pages from the `State` the coordinator sends, so a
  switch moves when the change has happened. The coordinator makes each change and keeps it through `prefs`,
  which writes one line of `settings.toml` and leaves the rest as the user wrote it; a flag counts over the
  file for that run, and a file that can't be read is neither used nor overwritten. The field is Windows' own
  edit control, and what is typed in it leaves as a `Secret`.
- **First run.** `coord::setup` keeps Cay locked: no hotkey is registered, and the tray leads only to the
  setup window, which is Settings' window with `settings::setup`'s screens. Locked means `setup_done = false` in
  `settings.toml`, written when the download starts, or no such line and no model that can run. Downloads are
  `doctor`'s own, on one thread that reports twice a second, so `cay doctor --fetch-models` and the window
  resume each other's files.
- **Pointer.** `Overlay::point` sends Cay's own pointer, a layered click-through window, to where a click is about
  to land or an outline is. The caller only queues it. It asks for frames while it glides or fades, for one
  timer while it stays, and for nothing once its window is gone.
- **App icons.** `coord::icons` works out a card's app: the one the command names, the channel a message goes
  through, or the program of the window the step acts on. A thread of its own looks the name up in the app index
  and has `Shell::icon` read the app's list entry, then its program file; a launcher's title has only its own
  shortcut's icon. The card never waits: the icon follows it as `UiEvent::Icon`, which changes neither arming
  nor what counts as read. The coordinator keeps the last 8 (est.) and drops them when the island
  goes Dormant. Reading one took 40 to 950 ms on the laptop.
- **Over a game.** `Overlay::withhold` takes the island, the outlines and the pointer off the screen at once and
  draws nothing until it is given back. The island keeps its cards and arms them again when they
  return, and what ended meanwhile shows then, one line after the other. The undo window, a question's wait and
  a card's expiry keep running.
- **Several tasks.** `Island::put` sets a task that still runs aside when something else shows, and `settle` brings
  it back. `UiEvent::Ended` says that one is over, before what there is to say about it. Each keeps its own stop
  button's id for as long as it runs, so a click that comes late never stops another.
- **Folded cards.** `coord::fold` takes a send card out of the waiting ones 10 minutes (est.) after it was last shown,
  so no reply, key or agent can answer it, and the hotkey takes commands as if none waited. Its task waits on. Opening
  it shows the card as new: the island arms it again, and what was said before then counts for nothing.
- **Not here yet.** The chip row,
  parking a question, the chat sub-state, the mic menu, the overlay badges,
  and toasts. The status chip is a line under whatever shows (`coord::trouble`). A website's card has a letter tile until the extension
  can give the site's icon. F6 waits for the chip row.

## 18. Coordinator

`cay-app::coord` is the one thread that joins the hotkey machine, the rules router, the scheduler,
the workers and the island. It owns their state, talks to everything through channels, and waits only
in `select!` with a timer set from `next_wake`, so an idle Cay has no wakeups.

- **Hotkeys.** The main and stop chords are registered at start; one another app holds is said once and
  the tray still works. An event for an id no longer registered is dropped. A closed event channel
  counts as every key released. Esc is registered only while the listening island shows, never over
  a card, and is freed the moment that ends.
- **Typed lines.** The rules route a line. A plan becomes a task; a miss goes to the model thread, or to the
  planner if the user picked one (section 15b). A line
  from the text box is never a reply, since no card shows beside it.
- **The model thread.** `coord::models` owns the lifecycle `Driver`, the GPU queue and the children's
  watchers, so a launch, a VRAM reading or a slow child never holds the coordinator up. Two channels join
  them, and it waits only in `select!`, with a timer only while a request has a deadline or the machine
  wants its tick, so Dormant has no wakeups. A press warms the models; each command the rules miss waits
  for a router, then goes through the queue, and its plan comes back into the same path as a rule's. A
  route the user took back or a stop ended counts for nothing when it returns, and a plan that does return
  runs against the window its command began over, however focus moved meanwhile.
  - *Loading.* A new child gets a thread that asks `/health` until it answers (120 s at most, est., then a
    failed load) and one that waits for its exit. A router that answers reads the prefix first, and routes
    wait for that, so the first command reads the same cached state as the rest; a greedy reply can differ
    between a prefix read with the command and one read before it.
  - *A lost child.* On `ChildGone`, or a missed deadline, it probes `/health` three times: an answer calls
    `child_up`, silence reports `ChildHung`, which respawns the child on the next use.
  - *No models.* With no router installed a press starts nothing, and a miss says "Models aren't available;
    rule commands still work".
- **Answers.** Each carries the time of its input, and a typed reply the time of its first key, so
  what began before a card armed never counts however late it arrives, and a reply begun before a
  card's number changed never counts either. Expired cards are taken out at the real time first.
  `on_reply` decides; a card's expiry ends its task as "not done".
- **The list of apps.** The skills and the coordinator share one `apps::Catalogue`, since reading what is installed takes over
  half a second. A press, or words in a session, have it read on a thread of its own if it is over a minute old (est.). A
  line that only may be an app's name trusts it while it is newer than that, or while it is being read. A name the user asked to
  open that is not in it has it read again, once for each command, so an app installed a moment ago is found.
- **Typing rule without a hook.** While a step waits for `input`, the coordinator reads the age of
  the user's last input. Input within 300 ms (est.) of the island's own gesture is that gesture.
- **Stop.** The stop hotkey or button stops every task in one scheduler call and cancels each worker
  first, since what follows can wait: it then lets go of held keys and plays the cue. It never waits
  for a worker or the UI thread.
- **Sound cues** (`coord::cues`). The coordinator plays each when the island has been told what it goes
  with. Needs you is for a new card while neither of Cay's windows has the foreground; the newest such card
  keeps one timer for its second and last time, dropped once it is answered.
- **Keeping a display change.** A change of topology waits 15 s for "keep it", then goes back by
  itself, as does a Cancel or a stop, since the change may have left no screen to answer on. A second
  change in that time keeps the first way back, the last screen known to work.
- **Undo** is a task of its own, so a stop ends it like any other. It takes back every step of the task, the
  last first, also of one that stopped halfway. How to undo a change to files is also kept, sealed, in
  `undo_log` for 30 days, so "undo your last change" works after a restart (`coord::memory`).
- **Memory.** `cay_app::memory::Store` is the one owner of `cay.db`, behind `MemoryView`
  (`cay_skill_api::memory`), so skills, the coordinator and any agent loop use the same calls: `learn` a name
  (a kind, how it is said, what it is) or a note, `rows`, `about` for the lines that bear on some words,
  `forget`. The keys are dropped whenever no task is left. The rules' alias table is filled from it at start
  and again after a task that changed it. With `--projects`, or a folder called "projects", new projects go
  there; otherwise the first one the user places by name teaches it, and the done line says so.
- **Commands without a model.** When the rules miss, `router::memory` reads what is said to memory, only from
  the user's own typed or spoken words, and `router::files` reads one or more steps about files. Each takes
  the whole sentence or nothing, so anything else goes to the model unchanged. Their skills (`file.*`,
  `memory.*`) have `taught = false` in their manifests, beside their code: callable like any other, and kept
  out of the prompt the routers were trained on.
- **Whose task.** `By` marks a task as the user's, a coding agent's or a running routine's. Words that aren't the
  user's own right now go through `route_quietly`: the same rules, model and gates, but they never answer a card,
  pick from a list, or repeat or undo the user's last step.
- **Coding agents.** `cay.exe mcp` speaks the Model Context Protocol on stdin and stdout and passes each call over
  the `cay-agents` pipe, one connection a call (`agents`). The pipe exists only while the tray switch is on, and each
  end checks that the other's program is in its own folder. docs/coding-agents.md says what an agent may do.
- **Routines.** `routines.toml` in the data folder holds command lines under a name. Running one routes each line
  afresh after the one before it ended well, and stops at the first that doesn't. Only the user saves or runs one.
- **Lines Cay reads itself.** `own_plan` reads a layout ("split chrome and word, files on the laptop"), a launch with
  an account, and a radio on or off, before any router. The words stay the user's, and the plan meets the same
  gates as any other.
- **Questions.** A skill that finds more than one fit returns `SkillError::Choose`. If its step was the first, so that
  nothing has been done, the coordinator shows the options as a card, and a number or words such as "not the work
  one" (`cay_skills::names`) run the same plan again with the pick in place. Unanswered, it ends as not done.
- **Joined commands** (`chains`, `coord::chains`). A line with a condition becomes steps that wait: until an app opens
  or closes, for a time, or until a time of day. "Later" is asked about. Each step is the user's own words, routed
  afresh under `By::Chain` when its turn comes; once the line has waited for something, its steps may only use
  skills whose manifest says `trigger_ok`. A step that fails drops the ones after it, and the island names them, as does a
  stop. Those that stand apart from it still run (`chains::apart`): nothing in the user's line sets an order, a time or a condition, the
  part neither points back ("it", "that") nor names a thing an earlier part named, and Cay's own rules read it as something that
  stays on this PC and deletes nothing. The parts a planner made of a line are held to the user's words in the same way, all of them or none. A card or
  a question the user turns down ends the whole line. The parts that failed are named again at the end. An app is looked for twice a second only until it opens, 5 minutes at most (est.); after that the wait is on
  its process. Waiting steps are kept in memory only, so quitting Cay drops them.
- **Games.** When a window comes to the front, Cay asks whether its program sits in a launcher title's folder or has the
  screen to itself through Direct3D. If so the models are unloaded and the scheduler treats a game as running, until
  the process exits. `coord::front` withholds the island while a game in front covers its monitor or has the screen
  to itself. It looks when a window comes to the front, when the game exits, at a press, before a card, and when
  Explorer tells the island's window, registered as an app bar, that a program took or gave back the whole
  screen; nothing polls. Meanwhile the tray icon has its dot, a rule command says nothing, anything else that waits
  plays the Needs you cue once, and a spoken reply counts only if it began once the cards were back and armed.
- **Timing log.** With `--timings on`, `timings` appends each `Timed` event and the router's time to
  `timings.jsonl`, which starts again past 1 MB.
- **Debug log.** For whoever is fixing Cay, on their own PC. With `debug_log = true` in `settings.toml`, or
  `--debug-log on`, each start writes `debug/cay-<date and time>.log` in the data folder: what the microphone's loudness was, what was
  heard, which rule or model chose what, each planner answer, each step with its times, and errors with their codes. It
  holds the user's own words, so it is off, has no switch in the app, and nothing sends it. No audio, key or screen text goes in.
  A planner's answer can quote the screen. The newest 20 files stay, 8 MB each at most. Any crate writes to it with `cay_skill_api::trail::note`.
- **Voice donation.** `donate` keeps the audio of spoken commands to train Srota, only for a user who agreed to
  `consent.txt` on the Voice donation page of Settings; until then nothing is kept. Any change to that text asks again.
  Recordings are sealed with DPAPI in `donation/` in the data folder for 30 days, and can be played and deleted.
  They are deleted for good, not to the Recycle Bin. Each is kept whatever was said, with no
  transcript beside it, since a cloud model's words may not be used to train or pick (ADR-0026); sentences read
  aloud on that page give the exact text. A hotkey press ends a reading, so a command is never kept as a sentence.
  A command taken back before its words come is not kept. Nothing is uploaded: `donate::send` can send recordings
  to the maintainer's store a day after they are made, and delete them there, but it has no address yet (ADR-0028).
- **Not here yet.** A task's steps
  don't count as a running command for the lifecycle's idle timer, since no step calls one of Cay's own models yet. Task rows are
  not written, so after a crash nothing resumes and nothing can run twice, but the user is not told
  what was running, including a step that may have acted. Tainted and learned statements that wait for a yes have no card yet;
  "keep going?" and "after that" have nothing behind them. The rectangle hook (`WinWindows::focus_only` leaves
  it off, since its callback wakes on every cursor move), the crash path,
  and most of `Platform` beyond the backends listed in "Windows backend", which refuse with `Unsupported`.

