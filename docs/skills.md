# Adding a skill

A skill is a Rust implementation of `Skill` in `cay-skills` plus one TOML manifest under `skills/`
(composites under `skills/chains/`). The manifest, not the model, decides how much supervision an action
gets, so get its class right first. The types and every rule below live in
`crates/cay-skill-api/src/manifest.rs`.

## 1. Write the manifest

Name the file after the id: `skills/<id>.toml`. Copy a neighbour and change it.

| Field | Meaning |
| --- | --- |
| `id` | Dotted, lowercase: `family.verb` (`whatsapp.send`). Parts are `[a-z][a-z0-9_]*`. |
| `short` | One unused symbol of `0-9a-zA-Z`. The router emits it; keep it stable within a release. |
| `summary` | One line, shown when Cay offers numbered guesses. |
| `examples` | At least one; give an English and a romanised Hinglish one. |
| `phrases` | Exact L0 phrases. Only for a skill with no required arguments. |
| `patterns` | L0 slot patterns, such as `switch audio to {device}`. Each `{slot}` must be an argument, and every brace must belong to a slot. |
| `route` | `skill`, `extension`, `uia`, `vision` or `composite`. |
| `site` | The origin; required for `extension`, not allowed for any other route. |
| `side_effect` | The class (below). Plain skills only; a composite's class is computed from its steps. |
| `undo` | `none`, `log` or `custom`. |
| `timeout_ms` | The whole `run()`, above 0; default 8000. |
| `locks` | `input`, `console`, `model`, `tab:{profile}/{tab}`, `window:{hwnd}`. `model` comes alone: a step holds no other lock while its model call runs. |
| `needs_foreground` | `run()` needs the foreground (it types, clicks or brings a window forward), so `locks` must include `input`. A composite lists those steps in `foreground` instead. |
| `only_opens` | `run()` only opens something or brings it forward and presses nothing, so it doesn't wait for the user to stop typing when they just asked for it. It runs without `input` in its `ctx.locks`, so a press would fail. Only with `read` and `needs_foreground`. |
| `trigger_ok` | May a trigger run it? Only with `read` or `local_write`. |
| `languages` | The examples' languages, such as `["en", "hi-Latn"]`; for the eval generator, not the runtime. |
| `drafts` | May Cay write the text? Needs a `span` argument named `text` and `external_send`, so the text waits for "send it". |
| `chainable` | May plan lines follow it? Default true for `read` and `local_write`; a send never. |
| `[args]` | In route-line order, each a `kind` plus an optional `description`. `kind` is `span`, `name`, `enum` (needs `values`, none empty or holding `\|`, a newline or a final `>`, which route lines use), `elem`, `int` (`min` ≤ `max`), `dur`, `ref` or `flag`; `optional = true` allowed. `snap` (on `name` only) is an alias table: `whatsapp_chat`, `instagram_thread`, `email`, `phone`, `steam_account`, `audio_device`, `folder`, `app`, `notion_page`. |
| `[verify]` | `kind` (`dom_contains`, `dom_attr`, `path_exists`, `path_gone`, `process_running`, `api_returns`, `topology`, `device_default`, `custom`) and an optional `arg`. Required for plain skills; not allowed on a composite, whose steps verify themselves. |
| `[[steps]]` | Composites only: `skill` and `args`. A value is `$arg` (the composite's argument), `$n` or `$n.field` (the output of earlier step `n`, from 0), `alias:<name>`, or a literal; a literal for an `enum` argument must be one of its `values`. A step cannot be a composite. |

Unknown fields, and blank examples, phrases or patterns, are errors. When a value is a judgement call (a class,
a lock, a timeout), choose the more supervised option and give the reason in a comment at the top of the file.

## 2. Pick the class

| `side_effect` | What Cay does |
| --- | --- |
| `read` | Just does it. |
| `local_write` | Does it; Undo offered for 30 s when the skill has an undo. |
| `destructive` | Preview with sizes; waits for "yes" (in a voice session, the card's verb). Deletes go to the Recycle Bin. |
| `external_send` | Shows recipient, channel, account and the full text; sends only on "send it". |
| `public` | Preview, then "yes". |
| `runtime` | Generic clicks and keystrokes only (`click`, `notion.click`, `t16.step`): the classifier picks the class per action from the element, which `check` reports in `Precheck::looked_at`; with none the step stays `Unknown`. Never chainable, never `trigger_ok`, never a composite step. |
| `purchase` | Never shipped; the classifier uses it to name what Cay refuses. |

When unsure, pick the higher class.

## 3. Test

- `cargo test -p cay-skill-api` loads every file under `skills/` and validates the whole set
  (`tests/skills.rs`). A new rule in `Manifest::validate` or `ManifestSet::new` gets a failing-case unit test
  in `manifest.rs`.
- If a v1 task, chain or trigger needs the skill, add its id to `every_v1_skill_exists`.
- Give each example a row in `crates/cay-core/tests/data/manifest_examples.tsv`: the route line the router
  should emit for it, or `none: <why>` when no single plan carries it. `cargo test -p cay-core --test grammar`
  fails for an example without exactly one row, and checks that each line parses to the skill and passes the
  generated grammar (docs/architecture.md, "Route lines").

## App notes

`skills/app_notes.txt` holds optional facts about an app's screen, as data: `title_contains`, and any of
`channel` (the name on the card), `send_key` (`enter` or `ctrl_enter`) and `entry` (`type` or `paste`). Cay works
an app with no note. A window's title picks the note, so its page can pick one too: add no field that could change
who a send goes to or what the card asks for. Unknown fields are errors.

## A send's live reading

A skill declared `external_send` must report `Precheck::target` as `Fingerprint::Chat`, read live from the screen or
the page: the sha256 of the recipient and of the account (a blank account is allowed where the app shows none),
and whether the compose box is empty. The executor compares it again after "send it", under the locks, and names
the change if it moved. A declared send with no chat is refused, and the conformance test
`a_declared_send_reports_a_live_chat` in `crates/cay-core/src/screen/tests.rs` holds `screen.send` to this. A skill
that drives real input takes `Ctx::turns`: `give_back` before any read or wait, then `ensure` right before every
press. `ensure` can wait as long as the user types, so a read before it that took more than 100 ms is done again.

A skill the trained routers have not seen says `taught = false`, keeps `short = "0"` and sits beside its code too
(`crates/cay-skills/src/files/`, `memory.*.toml`).

`screen.send`'s manifest sits beside its code in `crates/cay-core/src/screen/`, not in `skills/`: everything in `skills/`
is routed, and joining it needs training templates and a new data lock, which come with the router path.
