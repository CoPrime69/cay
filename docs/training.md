# Router training data

`training/gen_commands.py` builds the router's synthetic command set: English and romanised Hinglish commands,
each paired with the route line the router should emit for it. The fine-tune trains on `train`, thresholds and
day-to-day accuracy checks use `dev`, and pass/fail bars are measured on `test` only. Every row is synthetic;
nothing a user said or typed is in it.

## Running it

```
python training/gen_commands.py                 # writes training/data/{train,dev,test}.jsonl
python training/gen_commands.py --out <folder>  # somewhere else
python training/gen_commands.py --lock <file>   # write the lock elsewhere, leaving the committed one alone
python -m unittest discover -s training         # the generator's tests
```

Python 3.12, standard library only. The run prints the row counts per split and language and each file's
SHA-256. The same inputs and seed always give the same bytes.

**What is committed:** the generator, its templates and entity pools (`training/templates.toml`), its settings
(`evals/router/generator.toml`: seed, rows per split, holdout shares, variant rate) and
`evals/router/commands.lock.json`, which records the generator version, the seed, the row counts and the
SHA-256 of each output file. The data itself is not committed (`training/data/` is ignored): commit the hash,
not the data. A run rewrites the lock file unless `--lock` names another; a change to a manifest, template, pool, the lexicon or a setting
changes the hashes, and the tests fail until the new lock file is committed. Bump `GENERATOR_VERSION` when a
code change alters the output.

## Inputs

- **Manifests** (`skills/**/*.toml`): the skill set, each skill's short id, its arguments in route-line order
  with their kinds, enum values and int bounds, and its `drafts`, `chainable` and `trigger_ok` flags. Every
  manifest skill must have at least three templates in each of its `languages`, and three of each form
  (with `draft = true` or without) it has there.
- **Templates** (`training/templates.toml`): commands with `{slot}` words, such as
  `"{chat:contact} ko whatsapp pe bolo {text:message}"`. A template can also give a plan of 2-3 lines (triggers
  and chains), `t16.step` actions, switch flags that are on, or `draft = true`. The file's header lists the
  keys. Loading refuses a template whose line would be wrong: a missing required argument, a literal that is not
  an enum value, a line after a send, a trigger wrapping a skill triggers cannot run, `>` on a skill that does
  not draft, or optional arguments that would read as other arguments.
- **Entity pools** (same file): made-up or common first names, and generic app, folder, game, profile, device,
  page and label names, plus free-text pools (messages, briefs, prompts, queries). An entity lives in exactly one
  pool. No real contacts, addresses or numbers.
- **Lexicon** (`evals/lexicon.tsv`): each Hinglish word that has spelling variants is written as one of them at
  the configured rate (`kholo` as `kolo`, `karo` as `kro`), so training sees the spellings speech-to-text and
  people actually produce. English rows are not respelled.

Around each command the generator may add a carrier word ("please", "zara", "abhi"), which moves every word
position.

## Rows

Each line of a `.jsonl` file is one object:

```json
{"utterance": "Nisha ko instagram pe bolo abhee call pe hoon",
 "words": ["Nisha", "ko", "instagram", "pe", "bolo", "abhee", "call", "pe", "hoon"],
 "expected_line": "i|1|6-9", "skill": "instagram.send", "lang": "hi-Latn",
 "template_id": "instagram.send/hi-Latn/00", "entity_ids": {"thread": "contact:22", "text": "message.hi-Latn:23"},
 "elements": [], "split": "test"}
```

| Field | Meaning |
| --- | --- |
| `utterance` | The command as the router sees it: `words` joined by single spaces. |
| `words` | The numbered transcript: word *n* is position *n* (from 1) in the line's spans. |
| `expected_line` | The exact route line, lines joined by `\n`. |
| `skill` | The template's skill. In a trigger plan this is the trigger; in a chain, the skill the template is for. |
| `lang` | `en` or `hi-Latn`. |
| `template_id` | `<skill>/<lang>/<n>`, the template's position in its list. |
| `entity_ids` | Slot -> entity (`pool:index`, or `pool.lang:index` for a per-language pool). |
| `elements` | The current element list (`id`, `role`, `name`) for `click`, `notion.click` and `t16.step`, else empty. |
| `split` | `train`, `dev` or `test`. |

## Route lines

A line is the skill's short id, then one `|`-separated field per argument given, in manifest order:

| Kind | Field | Example |
| --- | --- | --- |
| `name`, `span` | a word span, `4` or `2-5` (from 1, inclusive) | `7|2|3-6` for "whatsapp mom I'm on my way" |
| `enum` | the value | `w|off` |
| `int` | the number | `V|30` |
| `dur` | `30m`, `1h`, `3d`, or a clock time `at 18:30` | `2|at 18:30` |
| `ref` | `$n`, the output of plan line *n* (from 0) | `4|$0` |
| `elem` | an element id from `elements` | `c|b` |
| `flag` | a negated name `-<span>`, or a switch's name | `g|2|-8|wifi` |

- A skill with no arguments given is its short id alone (`A`).
- Spans cover the entity's own words only: "switch steam to my alt account" gives `S|5`, not the words "my" or
  "account".
- An omitted optional argument has no field. Where leaving out different optional arguments would give fields
  of the same shapes, a reader gives each field to the earliest argument that can take it, so templates give
  optional arguments in manifest order (`classroom.read` with an assignment also names the course).
- `>` at the end of the last line means Cay writes the text from the words given (a brief), for skills with
  `drafts = true`: `m|2|4-6>` for "mail Rahul that I'll be late".
- A plan has 1-3 lines. A trigger line comes first and the action it runs is the next line: "turn wifi on in
  1 hour" is `1|1h` then `w|on`. A process-exit trigger refers to the line that starts the process:
  `L|2-3`, `4|$0`, `w|on`. Only a chainable skill may be followed by another line.
- `t16.step` carries one or two actions instead of arguments: `k<id>` (click), `t<id>|<span>` (type the span
  into the element), `e` (Enter), `su` and `sd` (scroll up and down): `T|tb|5-6|e`.

## The split rule

The data is split **by template and by entity**, so a test score measures commands the router has not seen:

- **Templates.** For each skill, language and form (the line ends with `>` or not), one template goes to
  test, one to dev and the rest to train, chosen by the seed, so every split has each form a skill has.
- **Entities.** Each pool is shuffled by the seed; `holdout.test` of it (20%) is test-only and `holdout.dev`
  (15%) dev-only, at least one entity each. A test contact, app, folder, game, profile, device, page or element
  label never appears in train, and an element list holds only labels of its own split. No entity is also
  part of a template's own words (no app called Notion beside the Notion skills), and no held-out named entity
  is said in another split inside a longer entity or free text (no profile "college" beside a folder "college
  assignments"), except button labels, text boxes, account nicknames and assignment numbers, which are
  everyday words.
- **Utterances.** No utterance appears twice in a split, and none, after lowercasing and mapping lexicon
  variants to their canonical spelling, appears in two splits.

By default each language has 5,000 train, 500 dev and 1,000 test rows. The rows are spread evenly over the
skills, round robin; a skill with few distinct commands (no arguments, one test template) gives what it has
and the others fill the rest.

The tests check that every manifest skill appears in every split and language, that every expected line parses
back (with a small parser of the format above, written for the tests) to the template's skills and arguments
with each span on the entity's words, that templates, entities and utterances are disjoint across splits for a
range of seeds, that every split has each form (with `>` or without) of each skill, that a fixed seed gives
identical bytes, and that the committed lock file matches the inputs. CI runs them in the `gates` job.
