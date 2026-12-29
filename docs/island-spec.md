# Island specification

The island is the small window at the top of the screen that Cay shows on every command. This
document is what a builder of the Direct2D island works from: its anatomy, states, transitions,
sizes, timings, cards, copy, panels, settings, tray and first run.

**Look and behaviour are apart.** The look is behind a thin drawing layer, so a redesign doesn't touch
behaviour. The safety behaviour (send gate, `arm_delay`, typing through
a card, the Esc rule) doesn't change with the look.

**One home per number.** Every size is in [Sizes](#sizes) and every timing in [Timings](#timings);
the rest of this document uses their names. Type and border sizes are in [Type and colour](#type-and-colour). Sound lengths are in [Sounds](#sounds) and setting
defaults in [Settings](#settings). The hotkey's own constant (`REPRESS_GUARD`) and the end-of-speech
timings live in `docs/architecture.md`, section "Hotkey", and the stop's limit (`STOP_DEADLINE`) in section "Scheduler". Every figure here is a design value,
marked (est.), until the island is built and measured.

**Not fixed here.** Corner radii, shadows, padding, button and row heights and icon drawings are
not numbered in this document; they belong to the drawing layer.

**Where the code goes.** The state machine, scenes and input are platform-free and live in
`cay-app`; the window, drawing, animation and accessibility provider live in
`cay-platform-windows`, behind the `Overlay` trait. All of it runs on the UI thread, which never
does file, network or pipe I/O and never waits on a worker.

## Sizes

All sizes are at 100% DPI and scale with the monitor's DPI (PerMonitorV2). Height is not scaled
with the screen's resolution.

| Name | What | Value |
| --- | --- | --- |
| `island_listening` | Listening before the first word: the companion alone | 200 × 76 px |
| `island_heard` | Listening with words; the height grows to three lines | 380 px wide |
| `island_row` | Thinking, Progress, Typing, Done and Error on one line | 220–360 × 44 px |
| `island_card` | A card: Question, Confirm, open Progress, Done with Undo, Error with details | 360 px wide |
| `island_height_max` | The height the island grows to with its content | 360 px |
| `mic_glyph` | Hit target of the mic glyph | 28 × 28 px (est.) |
| `mic_chevron` | Hit target of the chevron | 16 × 28 px (est.) |
| `mic_menu_rows` | Rows in the mic menu | 9, one for each digit |
| `unknown_strip` | Height of the screenshot strip on an unknown-effect card | 160 px (est.) |
| `chip_height` | Chip row height | 28 px (est.) |
| `chip_width` | Task chip width, by label | 96–160 px (est.) |
| `chips_max` | Task chips shown before the rest collapse into "+{n} queued" | 4 (est.) |
| `tray_dot` | The dot on the tray icon while a game is in front | 6 × 6 px (est.) |
| `badge` | Overlay badge | 20 × 20 px (est.) |
| `badges_max` | Overlay badges at once | 60 (est.) |
| `panel` | Each panel window | 480 × 560 px (est.) |
| `text_scale_max` | Windows text scaling honoured up to | 150% (est.) |
| `hc_border` | Border in a high-contrast theme | 2 px (est.) |

Text scaling applies to type and to whatever holds one line of it: a chip's height and width
limits grow with the text scale. The island's widths and `island_height_max` do not grow; past
`island_height_max`, the text scrolls inside the island.

## Timings

| Name | What | Value |
| --- | --- | --- |
| `first_frame` | Key-down to first frame, device alive | 30 ms (est.) |
| `first_frame_dormant` | The same while Dormant, device released; the hotkey's sound cue covers it | 80 ms (est.) |
| `device_recreate` | Re-creating the Direct2D device | 40 ms (est.) |
| `device_release` | Hidden this long on battery, the device is released | 10 min (est.) |
| `hint_delay` | Thinking shows its stage hint after | 400 ms (est.) |
| `arm_delay` | A new or edited card counts replies only after | 300 ms (est.) |
| `question_park` | An unanswered question parks after (not here yet: a question folds after `send_fold`, as a send card does) | 20 s (est.) |
| `send_fold` | A send card or a question folds to a chip after | 10 min (est.) |
| `yes_expiry` | A "yes" card expires after | 10 min (est.) |
| `done_hide` | Done hides after, with no pointer over it; a long line stays 60 ms a character instead | 3 s (est.) |
| `hover_hold` | A pointer over Done or Error keeps it this much longer, and no longer than that | 30 s (est.) |
| `undo_window` | Undo stays available for | 30 s (est.) |
| `error_hide` | Error hides after, with no pointer over it | 8 s (est.) |
| `chip_done_fade` | A done chip fades after | 10 s (est.) |
| `mic_using_line` | "Using {name}" shows for | 2 s (est.) |
| `mic_menu_open` | Opening the mic menu takes under | 50 ms (est.) |
| `mic_reopen` | The capture stream reopens on a new device in | 150 ms (est.) |
| `wake_spring` | The island dropping out of the screen's edge, and its companion: how long it seems to take, and its bounce | 350 ms, 0.25 |
| `morph_spring` | One state growing into another | 500 ms, 0.15 |
| `card_spring` | Growing into a card | 550 ms, 0.12 |
| `collapse_spring` | Anything that shrinks; it never passes its target | 450 ms, 0 |
| `hide` | Back into the edge: it shrinks, and fades over the last 420 ms | 700 ms |
| `content_out` / `content_in` | What showed fades out, then the new fades in and rises 4 px, 60 ms later | 90 / 180 ms |
| `mood` | The companion's face changes shape / colour | 160 / 240 ms |
| `blink` | The companion blinks at a random time in | 4–7 s |
| `chip_slide` | Chips slide in from the left, staggered 30 ms | 120 ms (est.) |
| `shimmer_loop` | One linear sweep of a band 40% lighter across the island | 1.2 s |
| `waveform_rate` | The 12 bars redraw at 60 fps on AC, 30 on battery, 15 with reduced motion | 60 / 30 / 15 fps (est.) |
| `pointer_glide` | Cay's pointer reaches its target, however far | 280 ms (est.) |
| `pointer_stay` | It stays after a click, then fades over 180 ms; an outline keeps it as long as it shows | 900 ms (est.) |
| `outline_in` | An outline fades in | 160 ms (est.) |
| `tick_draw` | Stroke-draw of a verified step's tick | 160 ms (est.) |
| `reduced_fade` | The fade that replaces every spring with reduced motion | 120 ms |
| `first_run_total` | First run, without downloads, under | 4 min (est.) |

## Anatomy

- **Window.** A topmost, tool-style Win32 window with `WS_EX_TOOLWINDOW | WS_EX_TOPMOST |
  WS_EX_NOACTIVATE` by default, with a DirectComposition visual tree and a Direct2D surface
  (`WS_EX_NOREDIRECTIONBITMAP`, not `UpdateLayeredWindow`, so Cay draws its own translucent fill).
  No caption, no taskbar button.
- **Placement.** Top centre of the foreground window's monitor, flush with the top edge or with a
  top-docked taskbar, so it looks like part of the screen's edge. The window has one size, with room
  for the largest island, and the island moves inside it; a window region keeps clicks beside the
  island with the app below. Settings can move it to top right.
- **Monitors.** The island follows the foreground window's monitor at hotkey-down and stays there
  for the task. A display change or a resume re-anchors it within one frame.
- **Z-order.** Above everything but a fullscreen game and Windows' own flyouts; badges below the
  island; both below a UAC prompt, by Windows' rule. While visible, the island re-asserts
  `HWND_TOPMOST` with `SWP_NOACTIVATE` when another topmost window goes above it, never during a
  fullscreen game.
- **Island.** One black shape, square at the screen's edge with round bottom corners, that grows from
  one state into the next. Its height follows its content up to `island_height_max`; past that the text
  scrolls inside it. A live transcript keeps its newest words in view and is never cut with "…".
- **Companion.** A small face that is always in the island and shows the state before any word is read:
  in the middle while it wakes, at the left while Cay does what you asked, at the right when Cay needs
  you or tells you something. It looks up and breathes while listening, looks aside while thinking,
  turns amber when it needs you, green when done and coral on an error, and blinks now and then.
- **Waveform.** 12 bars that follow the microphone's level: the middle ones first and tallest, the outer
  ones just after, and all of them dots in a quiet room. Six stand at each side of the companion until
  there are words; then they share the row over the words.
- **Top row of a card.** A few words say what the card is ("Check this before I send it"), with the
  companion at the right.
- **Mic control.** The island in Typing carries the mic glyph at the
  left edge (`mic_glyph`) with a chevron beside it (`mic_chevron`). While listening it shows the
  glyph without the chevron.
- **Live line.** While a voice session keeps the microphone open, a line in the error colour under whatever
  shows says "Mic on · click to end", and a click or Enter on it ends the session. For 4 s (est.) after each
  utterance it shows the words instead, or that they were not for Cay. With nothing else to show, the
  Listening island stands over it.
- **Card.** The island showing Question, Confirm, Progress, Done or Error. A long message scrolls in
  the card and never grows it past `island_height_max`.
- **App icons.** Cards always show the app's icon. Cay reads it from the installed app at run time, keeps
  the last 8 (est.) until the island is Dormant, and ships no brand logos. A website uses the site's own icon
  through the extension, never the browser's, and anything without an icon gets a letter tile. A card opens
  with its letter tile at once; the icon takes its place when it has been read.
- **Chip row.** Below the island or card, or alone at the top of the screen when the island is hidden
  and tasks remain.
- **Overlay badges.** Rounded squares of `badge` size, each with one symbol, in a separate
  click-through window spanning the target window's monitor; at most `badges_max`, nearest the
  focus first; hidden on any key or click outside the island.
- **Pointer and outline.** What Cay points out gets a Lagoon outline between two thin navy lines, with
  round corners. Cay's own pointer, a Lagoon arrow with a navy edge, glides there from the island, or from
  the user's pointer while the island is hidden. It sets out for a click's target as soon as that is
  chosen, so it is there when the click comes, and leaves soon after. Both are pictures in
  click-through windows of their own: the click never waits for them, and with reduced motion the arrow
  appears in place.

## States

Eight visible states and a hidden one. "Idle" means Hidden: nothing is on screen but the tray icon.

| State | Entry | Shows | Accepts | Exit |
| --- | --- | --- | --- | --- |
| Hidden | Start; Done or Error timing out; Esc; a click outside while idle | Nothing; the tray icon only | Hotkey, tray | To Listening, Typing or a panel |
| Listening | One press of the hotkey | Island: mic glyph, live waveform, live transcript with the committed part solid and the tail dimmed | Speech; a second press; Esc (see [Esc](#esc-while-the-island-listens)); the stop hotkey | About 1 s of quiet after speech, or a second press: Thinking. Esc or a click: Typing. 6 s with no speech: Error. Stop: Hidden |
| Typing | Esc or a click on the Listening island; tray "Open Cay" | Island: mic glyph and chevron, a text field with the placeholder, a send glyph | Typing; Enter; Esc; ↑ for the last command | Enter on non-empty text: Thinking. Esc or lost focus: Hidden |
| Thinking | A final transcript, or Enter | Island with the shimmer and the transcript; after `hint_delay`, a one-word hint of the stage | The stop hotkey; Esc while the island has focus cancels the task before any step | A plan: Progress, Question or Confirm. A rule hit with no card: Progress at once |
| Question | A low margin, a missing argument, a vague request, or an unseen-app task stopping for direction | Card: the transcript dimmed at the top, the question in one line, 2–4 numbered options ending in "Chat about this", the recommended one marked with a filled dot | A number by voice or key; a click; Esc; "Chat about this" opens the [chat sub-state](#chat-sub-state) | A choice: Thinking. Esc: Hidden, task cancelled. `question_park`: Hidden, task parked, its chip reads "needs you" |
| Confirm | A step whose class needs a gate, or a plan that needs a preview | Card: title with app icon, account and recipient; the full text or the preview lines; one button carrying the reply the card needs and a secondary "Cancel"; a number when two or more wait | The card's reply by voice, click or key while focused; "no"; Esc; edits by voice or by clicking into the text | Reply: Progress. Cancel: Done, with "Not sent. The draft is kept." on a send and "not done" otherwise. A send card never times out and folds to a chip after `send_fold`. A "yes" card expires after `yes_expiry` |
| Progress | A step runs | One line with the running step and "step 2 of 4"; with the pointer on it, a card: one line per step, a tick as each verifies, a spinner on the current one, what it waits for named ("waiting: you're typing") in place of the step count, a stop button | The stop hotkey; the card's or chip's stop | Last verify: Done. A failure: Error. A gate: Confirm. A stop: Done with "Stopped" |
| Done | The last step verified; a cancel; a stop | Card: a tick, one line, an Undo button where the class allows, an undo receipt line | Undo; a click on the card closes it, as Esc does with the cursor in it; any new command | `done_hide` with no pointer over it: Hidden; the chip row stays if other tasks run. Undo: Progress ("undoing") |
| Error | A step failed, a precondition failed, a platform refusal | Card: one plain sentence, at most one action, "Show details" expanding to the error code and the step | The action; Esc; a new command | `error_hide` with no pointer over it: Hidden; the chip stays "failed" until dismissed |

```mermaid
stateDiagram-v2
  [*] --> Hidden
  Hidden --> Listening: one press
  Hidden --> Typing: tray Open Cay
  Listening --> Thinking: quiet after speech, a second press
  Listening --> Typing: Esc, or a click on the island
  Listening --> Hidden: stop
  Typing --> Thinking: Enter
  Typing --> Hidden: Esc, focus lost
  Thinking --> Progress: plan with no gate
  Thinking --> Question: low margin, missing argument, vague
  Thinking --> Confirm: a gated step
  Thinking --> Hidden: Esc before any step
  Question --> Thinking: a number chosen
  Question --> Question: Chat about this
  Question --> Hidden: Esc, question_park
  Confirm --> Progress: the card's reply
  Confirm --> Done: cancel
  Confirm --> Hidden: send_fold
  Progress --> Done: last verify, stop
  Progress --> Error: a failure
  Progress --> Confirm: a gate
  Done --> Hidden: done_hide
  Done --> Progress: Undo
  Error --> Hidden: error_hide
```

| From | Event | Guard | Action | To |
| --- | --- | --- | --- | --- |
| Hidden | One press of the hotkey | Not withheld for a game | Show the island; "listen" cue; record the previous window | Listening |
| Hidden | Tray "Open Cay" | | Activate the window; open the text field | Typing |
| Listening | Final transcript | | Shimmer; transcript | Thinking |
| Listening | Stop hotkey | | Hide; "stop" cue | Hidden |
| Listening | Esc | | Open the text field and take focus at once; drop the capture | Typing |
| Typing | One press of the hotkey | | Close the text field; show the waveform; "listen" cue | Listening |
| Typing | Enter | Text not empty | Route the text; return focus to the target | Thinking |
| Typing | Esc, focus lost | | Hide; return focus | Hidden |
| Thinking | A card, question or step arrives | | Render it | Confirm, Question or Progress |
| Question | A number by voice or key, a click | | Answer | Thinking |
| Question | "Chat about this" | Rounds left (see [Chat sub-state](#chat-sub-state)) | Text field under the question | Question |
| Question | `question_park` | | Park the task; chip "needs you" | Hidden |
| Confirm | The card's reply | Armed; full text shown | Confirm | Progress |
| Confirm | "no", Esc, Cancel | | Cancel the task | Done |
| Confirm | `send_fold` | Send card | Fold to a chip reading "1 message waiting" | Hidden, chip stays |
| Confirm | `yes_expiry` | "Yes" card | The task ends with "not done" | Done |
| Progress | Every step verified | | Tick; Undo if the class allows; "done" cue | Done |
| Progress | A step failed | | One sentence, optional action, "Show details" | Error |
| Done | `done_hide` with no pointer, `hover_hold` more with one; a click; a new command | | Hide; chips stay if other tasks run; return focus | Hidden |
| Done | Undo | Within `undo_window` | Undo as a step | Progress |
| Error | `error_hide` with no pointer and no focus, `hover_hold` more with a pointer | | Hide; chip stays "failed" | Hidden |
| Any | A fullscreen game comes to the front | | Withhold the window; tray dot; cards queue; "needs you" cue once | Same state, withheld |
| Any | Emergency stop hotkey | | Every task stops; "stop" cue | Hidden, or Done with "Stopped" if a card was showing |

A new state cancels the running animation and starts from the current visual values. No state ever
blocks input while it animates.

### Focus

The island never steals focus. `Listening`, `Thinking`, `Progress`, `Done` and `Error` never activate
the window. Typing and the panels take focus when they open, using the foreground right the hotkey
press granted. Question and Confirm show without taking focus, so typing in another app can never
confirm a card; they take focus only on a hotkey press or a click into them. A press while a card or
question shows brings the island forward with focus, so a keyboard-only user can answer any card
after one press; it also listens, so the answer can be spoken. A click on the Thinking island or on an
Error card gives it focus without changing the state.

Once a step has failed, the tray menu has "Show the last error", which shows its card again with focus, so its
details can be reached with no mouse and after the card has gone. An Error card with focus doesn't hide; `error_hide`
starts again when it loses it. The last error is kept in memory only, until the next one or until Cay closes.

"Show details" is on an Error card only when a step failed. It opens to the step's number with its
skill's summary, and the error code: fixed words and numbers, never a name, a path or anything the user
said or wrote. Opening or closing it starts `error_hide` again.

When the island stops needing focus, focus goes back to the window that had it before the hotkey,
after checking that window still exists. Cay always acts on the last foreign foreground window, and
each task keeps its own target window.

### Esc while the island listens

Esc drops a voice capture and opens the text box while the Listening island shows, even though another app has focus. Cay
registers Esc as a temporary hotkey when the island opens and releases it the moment the island closes.
No other key ever becomes global, Esc is registered in no other state, and Enter, Esc and digits
otherwise work only while the island has focus. If another app already holds Esc, the island shows
without it, and the capture ends by itself, the hotkey or the emergency stop. See
`docs/architecture.md`, section "Hotkey".

### Chat sub-state

A question is always a numbered list with the recommended option marked and "Chat about this" last.
Picking a number answers it. "Chat about this" opens a text field under the question, keeping the
question as context: what you then type or say is routed as a clarification of that question, not
as a new command. A planner's question, asked in the middle of a goal, works now: the line under it says "Type or say
your answer", any words answer it, and the goal goes on (docs/architecture.md, "Planner"). It has "Chat about this" only
when it has choices, waits for as long as it takes, and a second question waits until the first is answered. For the others, the router gets the original transcript, the question and your reply in one
prompt, and returns either a resolved line for the same skill or another question. At most two
rounds; the third ends with "I'll leave this one with you" and the task is cancelled, with nothing
done. This is the only place Cay accepts free text about a pending task. A question from an
unseen-app task shows the steps taken as dimmed lines above it.

### Mic menu

A sub-state of Typing. The round microphone button in the text box, or Alt+M, opens the list in the
island's place, and what was typed is there again when it closes.

1. **Windows default · {name}** follows Windows' default as it changes, so plugging in a headset
   moves it.
2. Then every present microphone by its Windows name, up to `mic_menu_rows` rows in all; Settings,
   Voice, Microphone lists the rest. The one in use has a tick in place of its number.

A click, its number, or ↑, ↓ and Enter picks one, and it is used from the next command on. It is the
same setting as in Settings. A chosen device that isn't connected falls back to the Windows default,
which then has the tick. Esc closes the list with no change. Inputs that record what the PC plays
("Stereo Mix", "What U Hear", "Wave Out Mix", virtual audio cables) are left out, because they would
turn media or game audio into commands.

Not here yet: the list while the island listens; the Windows communications device; "Show all inputs",
which shows the inputs left out, each labelled "records PC audio", with a warning and a second click
to pick one; and the **Hold to talk** toggle.

### First frame

Within `first_frame` of key-down. The Direct2D device stays alive on AC (on Windows' software
rasterizer, so the discrete GPU of a hybrid laptop never wakes for it) and is released after `device_release` on
battery; re-creating it takes `device_recreate`. While Dormant the device is released and the first
frame may take up to `first_frame_dormant`.

## Stop

The emergency stop hotkey and the island's stop button stop every task, running or queued, with no
model involved, inside `STOP_DEADLINE`. Work in flight winds down separately. A file operation
already moving a folder cannot be cut short: no new item starts after `STOP_DEADLINE`, the current
one finishes however long it takes, and the Progress line says "finishing the current file" until
it does. The card then shows "Stopped", and Undo is offered for whatever already happened. A zip
stops at its next block, `git` is terminated and HTTP is dropped at once. A spoken "stop" or "ruko"
is best effort, because it needs a transcript first.

## Cards

A card can be answered only by voice, by clicking it, or by keyboard while the island has focus. A
reply counts only after `arm_delay`, and an Enter already held or auto-repeating when the card
appeared is ignored. A spoken reply counts only if the whole utterance comes from the closed reply
vocabulary, at most four words, so "yes, and tell Riya too" is a new command. Which card a reply
applies to is decided by the card layer; see `docs/architecture.md`, section "Rules router".

On a send card, the Send button or Enter counts as "send it" only once the full text has shown:
the whole text has been drawn and, if the body scrolls, scrolled to its end. With the Confirmations
setting off, they do nothing, and only a spoken or typed "send it" sends. "Yes" never confirms a
send; Cay says which reply the card needs. In a voice session a bare "yes" confirms nothing, and a
destructive, public or unknown-effect card needs its own verb ("delete it"), which a numbered
confirm carries ("delete 2"); a click, a key or a push-to-talk "yes" still works.

- **Message cards** (WhatsApp, Instagram, a prompt to a chat or coding assistant): app icon, account
  or profile in grey, recipient in bold, the full text in the body, "Send it" (or "Bhej do" when the
  command was in Hinglish, judged by the transcript's script share), "Cancel". The text is editable
  by clicking; an edit re-arms `arm_delay`. Message text enters the site's editor only after "send
  it", so a stray Enter cannot send it and a cancelled draft leaves nothing.
- **Email cards:** To (the exact address), Subject, a scrollable body; "Send it", "Make it shorter",
  "More formal", "Cancel". The redraft buttons re-run the draft request and stream into the same
  card.
- **Delete and destructive cards:** the paths with sizes, the total, the Recycle Bin note, "Delete
  it", "Cancel".
- **Public cards:** what will be public ("Make repo X public", "Like this video"), the verb button,
  "Cancel".
- **Unknown-effect cards:** the element's role and name, a screenshot strip of its surroundings
  (`unknown_strip` tall; local, dropped after), "Click it" or "Send it" with the form's filled fields
  listed, "Cancel".
- **Plan preview:** a Confirm card shown when a plan has a step that writes to an account, deletes,
  makes something public or sends; a step that types personal values into a page; a handoff; or more
  than five steps. It lists the numbered steps in the body, with "Yes" and "Cancel". Approving it
  does not approve any later step: each consequential step still gets its own card. See
  `docs/adr/0022-goals-and-agenda.md`.
- **Numbered confirms:** with two or more cards pending, one surface holds them all under the header
  "{n} waiting · say the number", each with its number in a circle at the top left and its own
  buttons, in a list that scrolls inside `island_height_max`, ending with "Cancel all". A number answers
  that card; a number that does not fit its card confirms nothing. "Cancel all" stops every task
  behind the list at that step, with nothing sent, deleted or posted.
- **Undo receipts:** a Done card's second line, with the Undo button. Undo stays available for
  `undo_window`: on the card while it shows, then on the done chip until that fades, then in the
  Activity panel. After that the line stays in Activity.
- **Lines added by the personal layer:** "added after reading {site}" on a consequential step of a
  goal that read a page, "using: {memories} · edit" listing the memories a step used, and "from
  {site}" beside values from a page. See `docs/adr/0021-personal-memory.md` and
  `docs/adr/0023-permissions-and-autonomy.md`.

## Chips

**Built so far:** no chip row yet. With more than one task under way, the running line ends in "+1 more", and the
card it opens into lists the others, each with where it stands and its own "Stop"; "Stop this" and "Stop all" are
under them. While a card or the text box is open, a line under it counts the tasks no card there is about, such as
"2 tasks running". A click on it, or Tab and Space, opens the list in its place; Esc or a click on the list goes back,
with what was typed still there. No key in the list answers the card, and a card that comes back arms again. A send card or a question folded by `send_fold` is one line, "1 message waiting" or "1 question waiting", while no other task runs; a click
on it or on the same words in the tray opens it again. A task that still runs comes back when the answer, error or new command that took its place goes.

- **Task chips.** With more than one task, one chip per task, up to `chips_max`, each `chip_width`
  wide and `chip_height` tall, with a stop glyph and its state: running (spinner); waiting for
  something ("waiting: you're typing", "waiting: game", "queued"), named on the chip's second line;
  needs you (amber dot, "needs you"); done (tick, fades after `chip_done_fade`); failed (red dot,
  "failed", the one-sentence reason on hover). Clicking a chip opens its card or progress. Chips
  reorder by dragging or by voice ("do the zip first"). A fifth task shows "+1 queued".
- **Labels.** A chip's label is the skill's summary, or the recipient for a send ("→ Mom ❤"). A long
  label wraps to two lines, then steps down one type size, and only past that is it shortened, at a
  word boundary, with the full label in the tooltip and the accessible name. Never a mid-word "…".
  A single word too long for the chip breaks across its lines instead.
- **Status chip.** Left of the task chips, only when something is off normal, on one line, as wide as
  its text: "GPU busy: slower mode" whenever the VRAM check picked a lower tier or a vision task
  makes routed commands wait; "game mode"; "no mic" when capture failed; "Chrome not connected" when a browser task needs a
  profile with no bridge; "update ready" after a staged update (clicking it restarts Cay to update).
  Hovering explains in one sentence; clicking any other status opens the relevant setting.

  **Built so far:** it is a line with an amber dot at the bottom of whatever shows, and never opens the island by
  itself. One status shows at a time, in this order: "no mic", until Cay hears through one again; the planner's,
  until it answers or you pick another; then the slower modes, until the models load in full. The planner's are
  "planner off", after a request no command fits, and why its last question had no answer, such as
  "planner signed out". While the pointer or the keyboard is on it, a sentence under it says what it means and what
  to do. The island only grows downwards for that: a card at its full height shows no sentence, so no button moves.
  A click, or Tab and Space, opens Settings on the page that can mend it. Not yet: "Chrome not connected", which waits
  for the extension; "game mode", as the island shows nothing over a game; "update ready".
- **Pending chip.** "{n} waiting on you": overdue items, a goal waiting on you, a memory to confirm.
  It shows only when you open Cay and is never a toast.

## Motion

The island's size and the companion's place are springs the UI thread steps with each refresh of the
display, between messages, so it never misses a key or a click for one. A new state changes where a
running spring is going and keeps its speed, so nothing jumps. The shape springs; text never scales.
At rest nothing is drawn: a blink is one timer, and only Listening, Thinking and open Progress keep a
slow frame rate. The values are in [Timings](#timings).

**Reduced motion.** When Windows' "Animation effects" is off (`SPI_GETCLIENTAREAANIMATION`), every
spring becomes `reduced_fade`, the shimmer, breathing and blinking stop, the waveform drops to its
reduced rate, and chips appear without sliding. A setting overrides this in
either direction.

## Sounds

Five short cues, 16-bit PCM in the executable, played with `PlaySound` and `SND_ASYNC |
SND_NODEFAULT` on the default device, never ducking others. Volume follows the system. A setting
mutes them or keeps only the two safety cues, Stop and Needs you. It is in Settings, under General, and is
the line `sounds = "all"`, `"safety"` or `"none"` in `settings.toml`.

| Cue | When | Sound |
| --- | --- | --- |
| Listen | Hotkey down, session start | A short rising two-note, 120 ms (est.), soft |
| Heard | End of speech, except in a voice session | A single soft tick, 60 ms (est.) |
| Done | A task's last step verified, unless the microphone is open, which would hear it | A short falling two-note, 150 ms (est.) |
| Needs you | A card is waiting or a question appeared while the island was not in front | A soft double tick, 180 ms (est.), repeated once after 10 s (est.) if unanswered, never more |
| Stop | The emergency stop fired | A low single tone, 200 ms (est.), slightly louder |

No sound on errors, on Hidden or on chips. Needs you is the only cue that plays while a fullscreen
game is in front.

## Type and colour

- **Type.** Urbanist through DirectWrite, from the executable: 14 px for body and transcripts, 12 px
  for grey metadata, 16 px semibold for card titles, 18 px semibold for what you are saying. Windows'
  own fonts cover what it doesn't have, such as Devanagari (Nirmala UI) and emoji. The uncommitted tail of
  a transcript is at 60% opacity and is also told apart by weight.
- **Colour.** The island is black (#0E0D0C) in light and dark mode, with a 1 px edge of white at 8%.
  Text is #F3F3F3 and grey metadata #A8A8A8. The primary button, ticks and caret use Cay's accent
  (#00DACE) with near-black text on it. "Needs you" is amber (#E6C14A), done is green (#5BD68A) and an
  error is coral (#F07A6E). Every text and background pair meets 4.5:1.
- **High contrast.** When a high-contrast theme is active (`SPI_GETHIGHCONTRAST`), the island uses
  only the theme's system colours, drops transparency and the shimmer, and draws an `hc_border`
  border. Badges use highlight on highlight text.
- **Focus rings** show only after keyboard navigation: 2 px of a lighter accent (#62E3D8), or of the theme's
  text colour in high contrast, with a gap around the control. A click on the card or losing focus takes the ring away.

## Keyboard

| Where | Key | Does |
| --- | --- | --- |
| Global | Ctrl+Space, changeable | The command hotkey; see `docs/architecture.md`, section "Hotkey" |
| Global | Ctrl+Alt+Shift+Backspace, changeable | The emergency stop |
| Global, only while the Listening island shows | Esc | Cancels the capture |
| Focused | Enter | Answers the card with its reply, once armed and the full text has shown. With the ring on any other control it presses that one instead, so on Cancel it cancels. With several cards it answers none |
| Focused | Esc | Cancels the card or hides the island |
| Focused | 1–9 | Pick an option or a numbered card |
| Focused | Tab, Shift+Tab | Moves between the text field, the options, the buttons and the chips, forward and back, as they are read |
| Focused | Space | Activates the button or option with the ring, under the same rules as a click: armed, not already held, and a send only once the full text has shown. Text that Tab jumped over has not shown |
| Focused | ↑ in the text field | Recalls the last command |
| Focused | Ctrl+Z in a text field | The field's own undo |
| Focused | F6 | Cycles between the card and the chip row |
| Focused | Ctrl+, | Opens settings |
| Focused | Ctrl+L | Opens "What Cay knows" |
| Mic menu | Alt+M, or Tab to its button and Space | Opens it |
| Mic menu | ↑ ↓ | Move |
| Mic menu | Enter, Space, 1–9 | Pick a device |
| Mic menu | Esc | Closes it and returns to the text box |

## Accessibility

- **Provider.** `cay-platform-windows` implements `IRawElementProviderSimple`, `Fragment` and
  `FragmentRoot`. The island is a `Pane` named "Cay". The transcript is a `Text` element with
  `LiveSetting = Assertive` while listening and `Polite` for progress. Each card is a `Group` named by
  its title. Options and chips are `ListItem`s with `SelectionItem` and `Invoke`. Buttons are `Button`
  with `Invoke`, and the text field is `Edit` with `Value`. Every state change raises
  `UIA_LiveRegionChangedEventId` once, so Narrator says "Cay: WhatsApp to Mom, send it?" without
  reading the whole card.
- **Mic menu.** Its button is a `Button` named "Choose microphone". Opening it raises one live-region
  event, "Choose microphone, current: {name}", and its rows are `ListItem`s.
- **Names.** Every control has a name that reads as a sentence; icons are decorative and have none.
  Each overlay badge exposes a `Text` element with its id and target ("a, Send button").
- **Voice-only use.** Every card can be answered by voice and every question by number. The stop is
  a hotkey and a word.
- **Testing.** The UIA tree of every state is dumped and compared in CI. Narrator is checked by hand.
  Accessibility Insights' FastPass runs on the island once per milestone.

## Panels

Each panel is a window of `panel` size with the same look, opened from the tray menu, a keyboard
shortcut or a status chip.

- **What Cay knows** (Ctrl+L): tabs for Facts, Names (negatives shown as "not → "), Places, Triggers,
  Chains, Memories (with source, "why do you know this?" and items to confirm), People, Projects and
  History (outcome notes). Each row is editable inline and deletable. A search box; a footer with the
  learning mode and "Forget everything", a two-step confirm whose second step names what is wiped.
- **Activity:** the action log per task, newest first, each row with its steps, classes, gates,
  answers, timings and undo receipts. A filter by day and app; "Export" writes CSV to a path you
  choose. Nothing in it is message text.
- **Goals:** each goal's steps, state and next step, with continue, pause and drop.
- **Agenda:** today, upcoming, recurring and done.
- **Timing:** the last 100 commands as a table (path, state, tier, backend, input mode, time to
  action) and the p50 and p95 per path over 7 and 30 days, with amber markers where a path's p95
  crosses its bar; a state strip of the last 24 h; a "Diagnostics" button that runs `cay doctor` and
  offers the bundle.

## Settings

One settings window (Ctrl+, or the tray), grouped, 880 × 600 with Windows' own title bar, light or dark as
Windows' apps are. Every setting has a one-line description and its default. Settings are stored in
`%LOCALAPPDATA%\Cay\settings.toml`; tokens stay in Credential Manager. Every change applies at once.

**Built so far:** General (start with Windows, which first run offers switched on; Preview only, which ends when Cay closes; sounds);
Hotkeys, where a shortcut another app holds leaves the old one working; Voice (cloud speech with the OpenAI
key, English only, microphone); Planner (who plans, and each company's key); Agents (let coding agents use Cay); Models (what is installed); About. The
window lists only what works, so the rest of this table joins it as it is built.

| Group | Setting | Default |
| --- | --- | --- |
| Hotkeys | Command hotkey; emergency stop | See [Keyboard](#keyboard); see [Keyboard](#keyboard) |
| Voice | Microphone (also set from the mic menu; one setting); hold to talk; show loopback inputs; echo cancellation (auto / off); partial transcript shown; Hinglish verbs on buttons; Hinglish on a PC without a usable GPU (only shown on such PCs) | Windows default; on; off; auto; on; on; on |
| Memory | Learning mode (learn / ask first / off); episodes kept (days); outcome notes and how long they are kept; review of memories unused for 12 months | learn; 30; on, 180 days; on |
| Confirmations | Card buttons count as "send it"; arm delay | on; `arm_delay` |
| Pace | Action pace (instant / visible / slow / custom); pause between on-screen steps (custom: 0 to 2 s); typing speed (instant / human-like); "slow down" and "speed up" by voice | instant; 0 s; instant; on |
| Models | Components, each with purpose, size, source and state, to add, resume or remove; vision fallback; backend (auto / CUDA / Vulkan / CPU); go dormant after (minutes) | as chosen at first run; off; auto; 5 |
| Games | Deny-list of processes that are never games; game detection | the built-in list; on |
| Island | Position (top centre / top right); sounds (all / safety only / none); reduced motion (follow Windows / on / off); high contrast (follow Windows); accent (Windows / Cay / custom) | top centre; all; follow; follow; Windows |
| Browser | Connected profiles and extension versions; granted sites with "forget"; open the store listing | read-only list |
| Accounts | GitHub token (set / replace / remove, expiry shown); Notion token; where projects go | unset; unset; asked at first run |
| Updates | Check for updates; "check now" with "Update now" beside it when one is found; channel | on; none; stable |
| Privacy | Export memory; delete crash dumps; open the data folder; "Forget everything" | none |
| Permissions | Granted sources (calendar, Gmail, folders, sites) per mode, with revoke | none granted |
| Notifications | Daily brief (off / time); quiet hours; Cay's own toasts per day | off; 23:00–08:00; 6 |
| Advanced | Thread counts for CPU mode; slot files; trace logging (dev builds only); `cay doctor` | auto; on; off |

**Pace.** How fast Cay acts on screen. **Instant** adds no delay, and every latency bar is measured
at Instant. **Visible** pauses 400 ms (est.) between on-screen steps, highlights the target for that
pause before a click, and types about 25 characters a second (est.). **Slow** pauses 1 s (est.)
between steps and types about 10 characters a second (est.). **Custom** sets the pause and the typing
speed separately. Pace touches only steps you can see; background work always runs at full speed.
It never touches safety timing: the stop, `arm_delay` and "send it" behave the same at every pace,
and the target is re-checked just before acting. During a pause the task chip shows "pace: visible".
"Slow down" and "speed up" change it by voice, with no model call.

## Tray

Right-click: Open Cay (Typing); Start a session; What Cay knows; Activity; Goals; Agenda; Timing;
Settings; Pause Cay (hotkeys off, children unloaded, icon dimmed; "Resume"); About (version, SHAs,
licences); Quit. "I speak only English to Cay" is a switch, off by
default, for anyone who never mixes in Hindi. Left-click: Open Cay. When an update is found, the menu gains "Update to {version}".

The icon is Cay's mark in four looks, all solid, since outlines break up at 16 px: idle (dark on a light
taskbar, white on a dark one), active (accent colour), game mode (a dot), paused (reduced opacity). Hovering shows the state
and tier ("Cay · active · tier 1").

The island is the only notification for anything that can wait for it. Windows toasts are used for
"update ready" and "Cay restarted after a crash", which can happen with no island open, and for
reminders and the daily brief under the notification rules in `docs/adr/0023-permissions-and-autonomy.md`.

## First run

Users run the installer and nothing else; everything else happens in a guided setup inside the app.
Nine screens in one window of `panel` size, under `first_run_total` without downloads. **The app is
locked behind this setup:** the global hotkey and the island do not start until a router and a speech
engine for the mode the user chose are installed and verified. Until then Cay is only this window
and its tray icon. Screens 1 to 3 are required; downloads run in the background while the user goes
through the rest, which can be skipped.

1. **Welcome:** three sentences on what Cay does; the hotkey shown; "Cay runs entirely on this PC.
   Nothing you say or see leaves it."
2. **Hardware check:** the GPU found through DXGI (name, VRAM) or none, and what that means; RAM; the
   Smart App Control state if on; the download total for the next screen.
3. **Downloads:** one main button, **Recommended**, with the total size shown above it. Cay picks the
   set from the detected hardware: the GPU backend, router and Hinglish speech model when there is a
   usable GPU, the CPU pack when there is not, and vision off. One click starts it, so nobody has to
   decide anything to get a working Cay. A secondary **Customise** link opens the full list: every
   backend, model and pack with its purpose, size and source and a tick box, the required ones marked;
   any optional one can be skipped (no vision, CPU only, English only). On a PC without a usable GPU,
   Recommended includes Hinglish on the CPU with "slower" stated beside it, and Customise can turn it
   off. The same list is in Settings, Models. Each component has a progress bar and resumes across
   restarts and network drops. Every file's hash is verified when it finishes; a mismatch re-downloads
   that file once, then names it with a retry button.
4. **Hotkeys:** try the command hotkey and the stop; conflicts named from the known list (AltGr+Space
   too, when an installed layout types with it); change either here.
5. **Microphone and voice:** pick the mic; a five-second test with the live transcript; echo
   cancellation availability; a one-line note on Hinglish romanisation.
6. **Memory:** the learning-mode choice with its explanation, the default marked. What Cay remembers
   (statements, people, projects, commitments, short outcome notes) and never remembers (what you said
   word for word, except what you ask it to remember with "remember that …"; page text; secrets), and
   the outcome-notes switch. Data-source grants are asked at first use, not here.
7. **Chrome:** profiles found, by email; "Add Cay to Chrome" per profile, each a Web Store click; "later"
   skips it, and browser tasks will ask.
8. **Accounts (optional):** GitHub token, Notion token, where projects go; each "set up now" or "later".
9. **Done:** shown only when the required components are installed and verified, otherwise "Waiting for
   {component}: {n} MB left" with its progress. Then the hotkey and the island start. Three example
   commands; the tray icon pointed out; a "Cay starts with Windows" toggle, on by default.

**Built so far:** screens 1 to 5 and 9, at 640 × 520. Customise offers the graphics card's models and speech,
each on or off. Screen 5 has the microphone, "I speak only English to Cay" and cloud speech, without the test.
Speech isn't in Recommended on a PC without a usable GPU yet; Customise adds it, marked slower. Someone whose
models are already here goes straight to Cay. The screen says when a shortcut is another app's. Settings, Models
has a button for whatever is missing later on.

First run never asks for a password, never pre-selects a paid or public action, and writes nothing
until a screen is completed. Re-running it is a settings button.

## Game mode

While a fullscreen game is in front the island is withheld: no window is created over the game. The
hotkey still works; a press captures, and Esc opens nothing because typing needs the island.
Listening and Thinking show only as a `tray_dot` dot on the tray icon. Rule commands run and show
nothing. A routed command's result is queued as a card that appears when the game loses the foreground,
and the Needs you cue plays once so you know a card waits. A confirm card is never shown over a game,
so nothing is ever confirmed by a game's keystroke. In a borderless-window game the same applies if
game detection says game. After the island has gone away for a program, the tray menu has "{app} isn't a
game" for it, which brings the island back at once and is remembered by the program's file name, as
`not_games` in `settings.toml`. Settings, General lists those, each with "Remove".

## Copy

The island speaks in short plain sentences in the second person, present tense, with no exclamation
marks and no jokes. It never says "oops" or "something went wrong"; it says what happened and what to
do. English is the default; Hinglish words appear only in the verb buttons, when the command was in
Hinglish. Fixed strings live in `cay-app/strings.toml`, one key each, and tests match on keys, not text.

Rules for new strings: one sentence; name the thing (app, recipient, file); say what Cay did or did
not do; offer one action at most; never blame the user; "I" for Cay, "you" for the user. On question
cards the renderer appends the numbered options, ending with "Chat about this".

**Standing instructions.** An instruction you give ("call me sir from now on", "keep replies short") is
saved as a memory of kind `instruction`, shown in "What Cay knows" with edit and delete, and applies
from the next string, with no restart. The form of address fills an `{address}` slot in confirmations,
card headers and questions. Drafts get the active instructions as one short line in the draft request,
never in the cached router prefix. The default tone is polite and plain; slang appears only in a draft
when you ask for a casual message. An instruction cannot change a safety rule: "just send without
asking" gets a one-line refusal that points to the Confirmations setting.

### Fixed strings

| Key | String |
| --- | --- |
| `listening` | (no text; the waveform) |
| `type_placeholder` | Type a command… |
| `mic_button` | Choose microphone |
| `mic_chevron_name` | Choose microphone, current: {name} |
| `mic_menu_default` | Windows default · {name} |
| `mic_menu_comms` | Windows communications device · {name} |
| `mic_menu_show_all` | Show all inputs |
| `mic_loopback_label` | records PC audio |
| `mic_loopback_warn` | This input records your PC's sound, so music or game audio could become commands. Click again to use it. |
| `mic_hold_toggle` | Hold to talk |
| `mic_using` | Using {name} |
| `mic_lost` | {name} disconnected. Using {default}. |
| `status_english_game` | English only while you game |
| `status_english_gpu` | English only while the GPU is busy |
| `status_english_fallback` | Hinglish isn't available right now; using English |
| `status_models_off` | Models aren't available; rule commands still work |
| `thinking_route` | routing |
| `thinking_find` | finding {name}… |
| `thinking_read` | reading the page |
| `card_send_title` | {app} → {recipient} ({account}) |
| `card_send_button` | Send it |
| `card_send_button_hi` | Bhej do |
| `card_delete_button` | Delete it |
| `card_yes_button` | Yes |
| `card_click_button` | Click it |
| `card_cancel` | Cancel |
| `card_numbered_header` | {n} waiting · say the number |
| `question_chat` | Chat about this |
| `question_hint` | Type or say your answer |
| `done_sent` | Sent to {recipient} |
| `done_generic` | Done |
| `undo_button` | Undo |
| `undo_receipt_recycle` | Undo restores it from the Recycle Bin |
| `not_sent` | Not sent. The draft is kept. |
| `error_admin_window` | That window runs as admin, so I can't control it. |
| `error_no_chrome` | Chrome isn't connected for {profile}. Open it and I'll continue. |
| `error_site_changed` | {site} looks different from what I know. I've stopped; nothing was sent. |
| `error_not_found` | I can't find {name} on this account. |
| `error_timeout` | That took too long, so I stopped. Nothing was changed. |
| `status_listening` | Listening |
| `status_session` | Listening |
| `live` | Mic on · click to end |
| `live_heard` | “{said}” |
| `live_ignored` | Not for me: “{said}” |
| `status_working` | Working on it |
| `status_question` | Quick question |
| `status_send` | Check this before I send it |
| `status_delete` | Check this before I delete it |
| `status_confirm` | Check this first |
| `status_undo` | Done · you can undo |
| `say_something` | Say something… |
| `step_of` | step {n} of {m} |
| `status_card_failed` | graphics card trouble |
| `status_gpu_busy` | GPU busy: slower mode |
| `status_gpu_tier2` | GPU busy |
| `status_memory_limit` | memory limit: slower mode |
| `status_game` | game mode |
| `status_update` | update ready |
| `remembered` | Remembered: {spoken} → {target} |
| `restarted_after_crash` | Cay restarted after a crash. Nothing was sent or changed. Show the folder |
| `misheard` | I didn't get that. |
| `unseen_app_stopped` | I got this far. 1. Keep going 2. Stop here 3. Chat about this |
| `provenance_dropped` | The page asked me to {verb}. I don't take instructions from pages. |
| `thinking_restart_model` | restarting the model |
| `thinking_reread` | re-reading |
| `warming_up` | Warming up; try again in a moment |
| `error_models_unavailable` | Models aren't available; rule commands still work |
| `error_no_skill` | I can't do that yet. |
| `details_show` | Show details |
| `details_hide` | Hide details |
| `details_code` | Code: {code} |
| `details_step` | Step {n} |
| `details_step_what` | Step {n}: {what} |
| `error_rdp_display` | Display changes aren't available over Remote Desktop. |
| `status_low_disk` | low disk ({free} free) |
| `status_no_mic` | no mic |
| `status_planner_off` | planner off |
| `status_planner_signed_out` | planner signed out |
| `status_planner_key` | planner key not working |
| `status_planner_limit` | planner at its limit |
| `status_planner_missing` | planner not found |
| `status_planner_unreachable` | can't reach the planner |
| `why_no_mic` | I couldn't open your microphone. Plug it in or pick another one. Typing still works. |
| `why_planner_off` | No command fits what you asked, and nobody plans for me. You can pick who plans in Settings. |
| `why_planner_signed_out` | The program that plans for me refused your sign-in. Sign in to it again, then ask me again. |
| `why_planner_key` | The key for who plans is missing or was refused. Save it again in Settings. |
| `why_planner_limit` | Who plans for me is busy, or your limit or credit there is used up. Simple commands still work. |
| `why_planner_missing` | I can't find the program or the model you picked to plan. Pick another one in Settings. |
| `why_planner_unreachable` | I got no answer from who plans for me. Check your internet connection. Simple commands still work. |
| `why_gpu_busy` | Other apps are using the graphics card's memory, so I'm slower for now. Closing one of them helps. |
| `why_card_failed` | I couldn't start on your graphics card, so I'm slower for now. Restarting the PC often helps. If it comes back, try another version of the card's driver. |
| `why_memory_limit` | I reached the most memory I let myself use, so I'm slower for now. |
| `status_download_paused` | download paused |
| `mic_disconnected` | Microphone disconnected |
| `aec_unavailable` | Echo cancellation isn't available on this mic; sessions may hear your speakers. |
| `lost_that` | I lost that; say it again. |
| `page_changed_which` | The page changed; which one did you mean? |
| `chip_waiting_chrome` | waiting for Chrome |
| `chip_tap_to_send` | Tap the hotkey to send |
| `error_stuck_task` | I stopped a stuck task. |
| `error_window_closed` | The window closed, so I stopped. |
| `error_tab_closed` | The tab closed; the message wasn't sent. |
| `error_undo_missing` | I can't find it in the Recycle Bin any more. |
| `error_no_extension` | Cay's extension isn't in this Chrome profile. Add it from the store? |
| `update_extension` | Update the Cay extension in Chrome |
| `update_app` | Update Cay |
| `error_chrome_stopped` | Chrome stopped. Nothing was sent. |
| `hotkey_taken` | {chord} is taken; I'm using {fallback} |
| `clipboard_not_restored` | I used the clipboard and couldn't restore it. |
| `error_memory_damaged` | My memory file was damaged; I've started a new one. The old one is kept in the data folder. |
| `update_stale` | update check expired; Cay still works |
| `error_update_failed` | An update couldn't install; I'm still on {version}. |
| `crash_loop` | Cay stopped after repeated crashes. Open the crash folder? |
| `error_bin_quota` | That's bigger than your Recycle Bin allows ({size} of {quota}). Open the Recycle Bin settings? |
| `goal_planning` | Planning your {title}… |
| `goal_planning_busy` | Planning… (another task is running) |
| `goal_paused_gpu` | I can plan this when the GPU is free. |
| `goal_paused` | Paused: {reason}. Say "continue" when you're ready. |
| `goal_permission_removed` | Paused: permission removed. |
| `goal_which` | Which one? {options} Start a new goal. Chat about this. |
| `goal_unverified` | {criterion} not confirmed: {why}. "check again", "it's done" or "drop it". |
| `goal_failed` | I couldn't finish: {what} is not done. |
| `handoff_booking` | Log in, add the passengers, check and pay. Tell me when it's done. |
| `handoff_check` | Did you complete the booking? |
| `card_added_after_reading` | added after reading {site} |
| `card_using_memories` | using: {memories} · edit |
| `card_from_site` | from {site} |
| `prepare_fields` | Will type into {site}: {fields}. |
| `grant_ask` | Can I read your {source}? |
| `remembered_undo` | remembered: {text} · undo |
| `memory_confirm_tainted` | From {site}: {text}? |
| `memory_confirm_learned` | I've noticed you usually {text}. Remember that? |
| `memory_conflict` | You said {old} before and {new} now. Which should I remember? |
| `memory_as_note` | Remember '{text}' as a note? |
| `memory_secret_refused` | I don't keep passwords, PINs, OTPs or card numbers. |
| `error_memory_key_missing` | I couldn't unlock my memory, so I've started a new one. The old file is kept in the data folder. |
| `reminders_while_away` | {n} reminders while you were away |
| `daily_brief` | Today: {items} items, {goals} goal waiting. |
| `chip_pending` | {n} waiting on you |
| `stopped` | Stopped |
| `not_done` | not done |
| `stop_button` | Stop |
| `stop_this` | Stop this |
| `stop_all` | Stop all |
| `more_tasks` | +{n} more |
| `task_running` | 1 task running |
| `tasks_running` | {n} tasks running |
| `send_glyph` | Send |
| `card_needs` | To go ahead, say or type "{reply}". |
| `card_needs_aloud` | I need the words on its button. |
| `no_card` | no card {n} |
| `hotkey_busy` | {chord} is taken by another app, so that hotkey is off. Open me from the tray. |
| `keep_display_title` | Keep this display? |
| `keep_display_body` | It goes back by itself in {seconds} seconds. |
| `waiting_typing` | waiting: you're typing |
| `waiting_game` | waiting: game |
| `waiting_task` | waiting for another task |
| `message_waiting` | 1 message waiting |
| `messages_waiting` | {n} messages waiting |
| `question_waiting` | 1 question waiting |
| `questions_waiting` | {n} questions waiting |
| `things_waiting` | {n} things waiting for you |
| `tray_not_game` | {app} isn't a game |
| `set_not_games` | Not games |
| `set_not_games_detail` | Cay stays on screen while this has the whole screen. |
| `tray_error` | Show the last error |
| `tray_settings` | Settings |
| `set_title` | Cay settings |
| `set_general` | General |
| `set_hotkeys` | Hotkeys |
| `set_voice` | Voice |
| `set_agents` | Agents |
| `set_models` | Models |
| `set_about` | About |
| `set_donation` | Voice donation |
| `donate_failed` | That didn't work: Cay couldn't change its donation folder. |
| `donate_adult` | I am 18 or older |
| `donate_in_india` | I am in India |
| `donate_tick_both` | Turn both on to agree. Donation is open only to adults in India for now. |
| `donate_keep` | Keep my recordings, as it says above |
| `donate_agree` | I agree |
| `donate_on` | Donation is on |
| `donate_on_detail` | Cay keeps a recording of each command you speak, on this PC only. |
| `donate_off` | Turn off |
| `donate_sure` | Turn off and delete {n} recordings? |
| `donate_sure_detail` | They are deleted for good, not moved to the Recycle Bin. Press anything else to keep them. |
| `donate_delete_all` | Delete all |
| `donate_read` | Read aloud |
| `donate_read_about` | The most useful thing you can give. Press Record, read the sentence as you would say it, and stop. Cay only listens; it runs nothing. |
| `donate_ready` | Read this |
| `donate_listening` | Listening. It ends by itself when you stop. |
| `donate_record` | Record |
| `donate_done` | Done |
| `donate_another` | Rather not read that one? |
| `donate_skip` | Skip |
| `donate_clips` | Your recordings: {n} |
| `donate_none` | None yet. |
| `donate_command` | A command |
| `donate_clip` | {age}, {seconds} s |
| `donate_show` | Choose |
| `donate_hide` | Close |
| `donate_play_it` | Hear this recording |
| `donate_play` | Play |
| `donate_delete_it` | Delete this recording for good |
| `donate_delete` | Delete |
| `donate_more` | Show more |
| `age_now` | just now |
| `age_minute` | a minute ago |
| `age_minutes` | {n} minutes ago |
| `age_hour` | an hour ago |
| `age_hours` | {n} hours ago |
| `age_day` | a day ago |
| `age_days` | {n} days ago |
| `set_change` | Change |
| `set_edit` | Edit |
| `set_defaults` | Use the defaults |
| `set_remove` | Remove |
| `set_save` | Save |
| `set_open` | Open |
| `set_not_kept` | I couldn't write settings.toml in Cay's data folder, so this lasts until Cay closes. |
| `set_not_opened` | Windows couldn't open that. |
| `set_autostart` | Start with Windows |
| `set_autostart_detail` | Cay waits in the tray after you sign in. |
| `set_autostart_failed` | Windows didn't let me change what starts with it. |
| `set_preview` | Preview only |
| `set_preview_detail` | Cay says what it would do and does nothing. It turns off when Cay closes. |
| `set_hotkey` | Command: {keys} |
| `set_hotkey_detail` | Press it and speak. To type instead, press Esc while Cay listens. Default: Ctrl+Space |
| `set_stop` | Emergency stop: {keys} |
| `set_stop_detail` | Stops everything Cay is doing at once. Default: Ctrl+Alt+Shift+Backspace |
| `set_key_none` | none |
| `set_key_press` | Press the new shortcut, or Esc to keep this one. |
| `set_key_plain` | Use Ctrl, Alt or Win with a letter, a number or Space, or a function key. |
| `set_key_busy` | {chord} is taken by another app, so nothing changed. |
| `set_key_taken` | That is already your other shortcut. |
| `planning` | Working out the steps |
| `planner_no_key` | Save your {company} key in Settings, under Planner, first. |
| `planner_key` | {who} refused the key or the sign-in. Check it and ask me again. |
| `planner_credit` | Your account at {who} has no credit left, so I couldn't plan this. |
| `planner_busy` | {who} is busy, or your limit there is used up. Ask me again in a while. |
| `planner_model` | {who} doesn't have a model called {model}. |
| `planner_unreachable` | I couldn't get an answer from {who} to plan this. |
| `planner_declined` | The planner won't help with this. |
| `planner_no_program` | I can't find the command-line program you picked to plan. |
| `planner_company_command` | The planner's command-line program |
| `planner_company_server` | Your planner server |
| `set_cloud` | Cloud speech |
| `set_cloud_about` | Optional and off by default. With your own OpenAI key, OpenAI turns your commands into text in place of this PC, with fewer mistakes. Your account pays for it. |
| `set_cloud_on` | Send what I say to OpenAI |
| `set_cloud_detail` | Only the recording of each command goes there: never your screen, files or what you type. This PC takes over when OpenAI can't answer. |
| `set_key` | OpenAI API key |
| `set_key_detail` | Saved in Windows Credential Manager on this PC. Removing it also turns cloud speech off. |
| `set_key_paste` | Paste your OpenAI API key. It stays in Windows Credential Manager on this PC. |
| `set_key_bad` | That doesn't look like an API key from {company}, or Windows couldn't save it. |
| `set_key_stuck` | Windows couldn't remove the key, so it is still saved. |
| `set_add` | Add |
| `set_planner` | Planner |
| `set_planner_about` | Optional and off by default. A planner works out requests that no simple command fits. When it is on, the words of such a request, and the text of the window Cay is working in, go to the company or server you pick, on your account. The first words of a spoken request can go there before you finish. If the request uses a name you told Cay, such as "mummy", what it means goes too. A screen with a password box is never sent. |
| `set_planner_now` | Who plans now |
| `set_planner_none` | Nobody. The planner is off. |
| `set_planner_with` | {company}, with {model} |
| `set_planner_turn_off` | Turn off |
| `set_planner_use` | Use |
| `set_planner_other` | Another model |
| `set_planner_paste` | A company and its model, such as anthropic:claude-haiku-5-5, or a server on this PC, such as http://127.0.0.1:1234/v1#my-model |
| `set_planner_pick` | Pick another model |
| `set_planner_bad` | I can't read that as a planner, so nothing changed. Write it like anthropic:claude-haiku-5-5 or http://127.0.0.1:1234/v1#my-model. |
| `set_planner_keys` | With your own API key |
| `set_planner_key` | {company} API key |
| `set_planner_key_saved` | Saved on this PC. Press Use to let {company} plan. Your account there pays. |
| `set_planner_key_both` | Saved on this PC, also for cloud speech. Press Use to let {company} plan. Your account there pays. |
| `set_planner_key_on` | Plans for you now. Your account there pays. |
| `set_planner_key_none` | Add your key to let {company} plan. |
| `set_planner_key_paste` | Paste your {company} API key. It stays in Windows Credential Manager on this PC. |
| `set_language` | Language |
| `set_talk` | Talking to Cay |
| `set_sessions` | Keep listening after a command |
| `set_sessions_detail` | The shortcut starts it and ends it, like a call. It also ends after 5 quiet minutes and when a game starts. Default: on |
| `set_aloud` | Say results aloud |
| `set_aloud_detail` | One short line each, only while Cay keeps listening. Default: on |
| `set_english` | I speak only English to Cay |
| `set_english_detail` | Fewer mistakes if you never mix in Hindi. Default: off |
| `set_sounds` | Sounds |
| `set_sounds_all` | All sounds |
| `set_sounds_all_detail` | When Cay listens, has heard you, finishes, needs you or stops. Default |
| `set_sounds_safety` | Only when Cay needs you or stops |
| `set_sounds_safety_detail` | The rest stays quiet. |
| `set_sounds_none` | No sounds |
| `set_sounds_none_detail` | Cay only shows what it does, so a waiting question is easier to miss. |
| `set_mic` | Microphone |
| `set_mic_default` | Windows' default |
| `set_mic_gone` | Not connected, so Cay can't hear you through it. |
| `set_agents_on` | Let coding agents use Cay |
| `set_agents_detail` | A coding agent on this PC can ask Cay to do a task. Cay still asks you before anything it would ask you about. Default: off |
| `set_models_about` | What Cay runs on this PC to understand you. |
| `set_installed` | installed |
| `set_missing` | not installed |
| `part_small_router` | Small router |
| `part_small_router_does` | Understands commands on the processor, {size} |
| `part_router` | Router |
| `part_router_does` | Understands commands on the graphics card, {size} |
| `part_speech` | Speech |
| `part_speech_does` | Turns English and Hinglish into text, {size} |
| `part_voice` | Cay's voice |
| `part_voice_does` | Says results aloud in English and Hindi, {size} |
| `part_cpu` | Processor engine |
| `part_gpu` | Graphics engine |
| `part_build_does` | Runs the models, {size} to download |
| `set_version` | Cay {version} |
| `set_licence` | Apache-2.0. Licences of bundled parts are in THIRD_PARTY_NOTICES.md. |
| `set_source` | Source code |
| `set_source_detail` | github.com/CoPrime69/cay |
| `set_data` | Cay's data folder |
| `set_data_detail` | Your settings, routines and models |
| `tray_setup` | Finish setting up Cay |
| `set_key_held` | Another app uses this shortcut. Change it here, or close that app. |
| `set_download_button` | Download what is missing |
| `setup_title` | Set up Cay |
| `setup_welcome` | Meet Cay, your personal agent for Windows. |
| `setup_what` | Press a key, say what you want done, and Cay does it on your PC. |
| `setup_private` | Cay runs entirely on this PC. Nothing you say or see leaves it unless you turn on cloud speech or a planner. |
| `setup_start` | Get started |
| `setup_next` | Next |
| `setup_back` | Back |
| `setup_finish` | Finish |
| `setup_pc` | Your PC |
| `setup_gpu_detail` | {size} of video memory. Cay runs its models here, so it answers quickly. |
| `setup_no_gpu` | No graphics card Cay can use |
| `setup_no_gpu_detail` | Cay understands what you type with the processor, which is slower. To speak to it, add the speech model or turn on cloud speech in the next steps. |
| `setup_size` | About {size} to download |
| `setup_picked` | Picked for your PC. Downloads resume if the network drops, and every file is checked. |
| `setup_customise` | Customise |
| `setup_download` | Download |
| `setup_retry` | Try again |
| `setup_needed` | The basics |
| `setup_needed_detail` | Understands commands on the processor, {size} |
| `setup_needed_end` | needed |
| `setup_graphics` | Faster on the graphics card |
| `setup_graphics_detail` | A bigger model that understands more, and Cay's own voice, {size} |
| `setup_speech` | Speech |
| `setup_speech_detail` | Turns English and Hinglish into text, {size} |
| `setup_speech_slow` | Turns English and Hinglish into text, {size}. Slower on this PC, since it runs on the processor. |
| `setup_cuda` | The graphics engine includes NVIDIA's CUDA runtime, under NVIDIA's CUDA EULA. |
| `setup_downloading` | Downloading |
| `setup_go_on` | You can go on while this runs. |
| `setup_starting` | Looking at what is here |
| `setup_progress` | {got} of {all} |
| `setup_checking` | Checking and unpacking |
| `setup_failed` | A download didn't finish |
| `setup_here` | Everything is here |
| `setup_here_detail` | Every file arrived and was checked. |
| `setup_almost` | Almost there |
| `setup_waiting` | Waiting for the download: {left} left |
| `setup_waiting_detail` | The hotkey and the island start as soon as this finishes. You can keep using your PC. |
| `setup_not_started` | The download has not started |
| `setup_ready` | You're ready. |
| `setup_try_say` | After you finish, press these keys and say "Open Notepad": |
| `setup_try_type` | After you finish, click Cay's icon in the tray and type "Open Notepad". |
| `setup_tray` | Cay's icon is in the tray, at the right of the taskbar. Settings is there too. |
| `setup_started` | Cay is ready. Press {keys} to talk, or click its tray icon to type. |
| `setup_autostart_detail` | Cay waits in the tray after you sign in. You can change this in Settings. |

### Strings still to be given a key

This document uses these strings, which have no key in the table above yet. Each needs one before the
island's copy is checked.

- Island: "finishing the current file"; "I'll leave this one with you"; "undoing"; "Cancel all".
- Cards: "Make it shorter"; "More formal"; the verb buttons other than Delete, Yes and Click ("Like it",
  "Post it", "Make it public"); "goes to the Recycle Bin; Undo for {`undo_window`}"; To; Subject; the total's label.
- Chips: "needs you"; "failed"; "1 message waiting"; "waiting: game"; "waiting for {what}"; "pace: visible";
  "Chrome not connected".
- Elevation: "Cay is running as administrator; Chrome can't reach it and typing into normal apps may
  fail. Restart it normally?", shown once if `cay.exe` itself starts elevated, with an offer to relaunch.
- Panels, and the first run's screens that aren't built: their screen text, which is outside the table.

## Acceptance checklist

Each line is signed on the design and again on the build.

1. Every state reached by its trigger and left by its exit, with the timings visible in the Timing panel.
2. `first_frame` from key-down on AC, measured by the bench's frame counter, and `device_recreate` on
   battery after `device_release` hidden.
3. Light, dark and high-contrast looks; the accent colour followed; text scaling at 125% and 150%.
4. Reduced motion honoured from the Windows setting and from the override.
5. All five sounds, muted by the setting, safety-only mode.
6. Keyboard-only: a card answered after one hotkey press; Tab order; focus returned to the previous window.
7. Narrator reads a card's title and its reply in one utterance; the UIA dump matches the committed tree.
8. The typing-through test: Notepad gets every key typed while a delete card shows, and the card stays
   unconfirmed.
9. Two cards numbered, one answered by number; "Cancel all".
10. The status chip and tray icon in game mode; the withheld island; the queued card appearing on alt-tab.
11. Every fixed string appears as written; no string outside the table.
12. First run completes under `first_run_total` on the laptop without downloads and asks for no password.
13. The mic menu: opened by mouse and by keyboard (Alt+M); a switch to a USB or Bluetooth mic mid-session
    without losing the transcript; Stereo Mix hidden until "Show all inputs"; the unplug fallback line; Hold
    to talk on and off.
