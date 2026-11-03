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

## The router's prompt

`cay_core::prompt` builds what the router reads, and the fine-tune trains on the same bytes:

- **The prefix** is one instruction line, one line per skill (`id | name | summary | args | 2 examples`) and the rules.
  It comes only from the manifests. `evals/router/prefix.txt` holds a copy for the Python tools, and a test fails when it
  goes stale: rerun `cargo run -p cay-bench -- router-assets --prefix evals/router/prefix.txt` and commit the file.
- **The suffix** is the context and the numbered transcript:
  `context: app=- window=- list=0 | transcript: 1:turn 2:wifi 3:off`. A row with elements adds
  `elements: a button Save; b link Home page | ` before the transcript. `evals/router/suffix_cases.json` holds the Rust
  and Python builders to the same bytes. App and window stay `-` until the coordinator fills them.

## Training the router's fine-tune

`training/router_lora.py` trains a LoRA on the train split, merges it into the base model, converts it to GGUF and
quantises it to Q4_K_M with the pinned llama.cpp build. `training/router_lora.toml` pins the base model and the build and
holds the settings. Only the train split reaches training: `dev.jsonl` and `test.jsonl` are deleted right after the
lock check, and a row of another split stops the run.

Weights and data are never committed. `evals/router/lora.lock.json` records the base revision, the data's hashes, the
settings, the metrics, the adapter's and the GGUF's SHA-256 and, when given, the `cay-bench eval-router` report.

The prefix is the same for every row, so its KV cache is read once under `no_grad` and reused. Each step costs about
80 tokens of gradient instead of 2,400, which is what makes this fit a 6 GB card. The cache is rebuilt every
`refresh_every` steps. A run starts by comparing the cached pass with a full one on one row, and stops if the line's mean
negative log-likelihood differs by more than 0.5. In float32 the two match to 0.0004; bf16's rounding alone moves it by
up to about 0.25.

### On a laptop GPU

```
uv venv <venv> --python 3.12
uv pip install --python <venv>/Scripts/python.exe "torch==2.11.0" --index-url https://download.pytorch.org/whl/cu128
uv pip install --python <venv>/Scripts/python.exe -r training/requirements-lora.txt
<venv>/Scripts/python.exe training/router_lora.py all --profile laptop --run <run folder> --base <base model folder> \
  --llama-src <llama.cpp b11714 source> --llama-bin <folder with b11714 llama-quantize>
```

`--base` is filled from the pinned URLs if empty. The `laptop` profile uses batch 1 and 8 accumulated steps, because the attention matrices kept for the backward pass grow with batch x row length x prefix. To stop,
press Ctrl-C, create a file named `STOP` in the run folder, or pass `--max-minutes`: the run checkpoints and exits with
code 3, and the same command resumes from the newest checkpoint. A checkpoint with other data, prefix or settings is
refused. A checkpoint can move to another machine: copy the run folder and use the `kaggle` or `laptop` profile there, since
both see as many rows per update. It carries on at the same count of rows. For Srota the rows of that epoch come in another
order, so a few may repeat or be missed; run `data` there first to remake the audio. The `smoke` profile runs 4 steps on 6 rows on the CPU, to prove the pipeline, not the model.

### On Kaggle

The token stays in the Kaggle CLI's own configuration, never in a file that is uploaded.

```
python training/router_lora.py package --out <folder> --owner <kaggle user> --slug cay-router-lora
cd <folder>
kaggle datasets create -p dataset       # later runs: kaggle datasets version -p dataset -m "<what changed>"
kaggle kernels push -p kernel           # a private T4 kernel with the internet on; the run starts at once
kaggle kernels status <kaggle user>/cay-router-lora-run
kaggle kernels output <kaggle user>/cay-router-lora-run -p <run folder>
```

The dataset is private and holds only the manifests, the generator's inputs and these tools. The output holds the
adapter, `router-Q4_K_M.gguf`, `record.json` and `metrics.jsonl`. The `kaggle` profile uses batch 4 and 2 accumulated steps. A session stops
itself after 10 hours and keeps its checkpoints in the output. To continue one, add
`"kernel_sources": ["<kaggle user>/cay-router-lora-run"]` to `kernel/kernel-metadata.json` and push again: the new version
copies the attached checkpoints and resumes.

### Recording a run

```
cargo run -p cay-bench -- eval-router --split dev --server <llama-server> --model <run folder>/router-Q4_K_M.gguf \
  --device CUDA0 > <report>
python training/router_lora.py record --profile kaggle --run <run folder> --eval-report <report>
```

Then commit `evals/router/lora.lock.json`.

### Extra phrasings

`training/templates_extra.toml` and `templates_extra2.toml` add train-only phrasings, and the second adds names of several words. They are rendered with train entities into `extra.jsonl`
beside `train.jsonl`, and any row that matches dev or test is dropped, so dev, test and the lock are unchanged. Writing
them after reading dev's failures means dev now reads high: quote the test split as the honest number.

## Personal evaluation sets

`training/gen_personal.py` builds three more sets beside the router data, for the memory and planning layer: memory
extraction, memory retrieval and goal planning. All synthetic, in English and romanised Hinglish, with the same split rule
below. Nothing from a real person's life is in them.

```
python training/gen_personal.py                 # writes training/data/personal/
python -m unittest discover -s training         # the generators' tests
cargo run --release -p cay-bench -- personal --split dev  # checks a split against the lock and scores retrieval
```

**What is committed:** the generator, its templates, pools and predicate list (`training/personal.toml`), its settings
(`evals/personal/generator.toml`) and `evals/personal/personal.lock.json` with each file's row counts and SHA-256; not
the data. Names come from the router data's contact pool, and each person stays in the split that data gave them,
because one fine-tune trains on both; these sets' other entity pools share nothing with the router's. The predicate list
is the extraction lines' vocabulary until the shipped one exists, and three of the goal templates' slots
(`bill_due`, `deadline`, `appointment`) are this set's own choice until the shipped templates exist.

| File | Rows per language (train, dev, test) | One row is |
| --- | --- | --- |
| `extraction.<split>.jsonl` | 50, 50, 100 | a sentence, whether to store it and the line that stores it |
| `retrieval.<split>.jsonl` | 40, 40, 70 | a request and the profile rows it must and must not reach |
| `planning.<split>.jsonl` | 20, 20, 35 | a goal, its route line and what a plan must ask |
| `profile.jsonl` | one file, about 285 rows | the memories, notes, agenda items and entities the requests run over |

Every row has `id`, `utterance`, `words`, `lang`, `template_id`, `entity_ids` and `split`, as the router rows do, except that
a profile row is not a request. Beyond those:

- **Extraction.** `store` says whether it should be stored, `expected_line` is `+|<kind>|<predicate short id>|<value
  span>|<subject span>` or null, and `kind` is `p` preference, `f` fact, `r` relationship, `i` instruction or `n` note.
  `predicate`, `value` (canonical, such as `3A` for "third AC") and `subject` give the same answer in words. A note has an
  empty predicate and always an explicit cue. `category` is `statement`, `note`, or why nothing is stored: `temporary`,
  `secret`, `no_predicate`, `command` or `question`. The secrets are placeholders.
- **Retrieval.** `relevant` lists the profile ids a request must find; `forbidden` lists the ones that sound close and must
  never reach a prompt: stale, pending, expired, retracted or tainted rows, or a sensitive row of another `domain`. A
  profile row carries `table`, `subject`, `domain`, `predicate`, `text`, `status`, `tainted`, `sensitivity` and `lang`.
- **Planning.** `form` is `template` or `free`. `expected_line` is `>|<template short id>|<slot spans>`, in the template's slot
  order, with a slot not said left empty and trailing ones left out, or `>|*|<span of the goal>`. `slots` maps each slot to its
  span and `said` to its words. `memory` is what the context holds for this row, by predicate, and `expected_asks` what
  a plan must ask: a required slot neither said nor remembered, or a date said too vaguely to use. `variant` is `full`,
  `memory_fills`, `missing_fact` or `ambiguous`.

Scoring these needs what they measure: the extractor and the planner (the merged fine-tune) and the retriever. The bars
live with those; `cay-bench personal` only loads and checks the data today.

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

## The Srota fine-tune

`training/srota_finetune.py` teaches Srota to write romanised Hinglish itself, so the runtime romanising step has
nothing left to do: a LoRA on the decoder's attention, with the audio encoder frozen. It runs on a free Kaggle T4
(`training/srota_kaggle_kernel.py`), and all data is downloaded inside the kernel. If no checkpoint passes its bars,
Srota ships as published with the runtime step.

### Data

| Source | Licence | Used |
| --- | --- | --- |
| [HiACC](https://zenodo.org/records/15551669) | CC BY 4.0 | `train_split` in training, `val_split` as dev, `test_split` for scoring only |
| [OpenSLR-104](https://openslr.org/104/) Hindi-English | CC BY-SA 4.0 | the train archive in training, the test archive for scoring only |
| [Kathbath](https://github.com/AI4Bharat/IndicSUPERB) | CC BY 4.0 | the first Hindi clips of the clean train archive, read as a stream |
| [Mann Ki Baat](https://huggingface.co/datasets/ai4bharat/Mann-ki-Baat) | CC BY 4.0 | 6,000 Hindi clips spread over the `Indic-En/hin` file, in training |
| [Svarah](https://huggingface.co/datasets/ai4bharat/Svarah) | CC BY 4.0 | scoring only |
| [Indic Parler-TTS](https://huggingface.co/ai4bharat/indic-parler-tts) and [parler-tts](https://github.com/huggingface/parler-tts) | Apache-2.0 | speaks the synthetic commands in the kernel |
| [IndicXlit](https://github.com/AI4Bharat/IndicXlit) | MIT | the romaniser of the targets and of both sides when scoring; its Latin-to-Devanagari model writes what the TTS reads |

Left out, with the reason in [ADR-0014](adr/0014-licences.md) where it is a licence: `agarwalayushi/hinglish` and its
sources without a licence. Copies of these sets uploaded to Kaggle by other people are not used: where their files came
from cannot be checked. Mann Ki Baat, Svarah and Indic Parler-TTS ask for a Hugging Face sign-in: `package` copies a
read-only token into the private dataset as `hf_token`, and the kernel reads it into `HF_TOKEN`, never into its output.

### Synthetic commands

`srota_tts.py` speaks commands from `gen_commands`' train split and extra phrasings, two Hinglish to one English, with no
digits and at most 10 words, in the kernel's GPU beside the slow downloads, until `tts_minutes` run out; what finished is
kept in `tts_clips.tar`. Targets are the romanised commands in the lexicon's canonical spelling. They repeat so that they
make about 20% of what an epoch sees (never over 30%; `data_report.json` has the share).

The 200 test commands come from the test split, half in each language, with Parler voices and wording that training never
uses (`VOICES` in `srota_data.py`). 100 dev commands from the dev split lead the dev list, so that the best adapter is
also good at them. parler-tts pins an older transformers, so it runs in its own environment.

A Hinglish command is read in `mixed` form: its Hindi words in Devanagari, from IndicXlit's Latin-to-Devanagari model, and
its English words and names in Latin. On the same 20 commands in the smoke run, published Srota's WER was 25% on that, 27%
with every word in Devanagari, and 42% with every word in Latin. The speech rate is about 2.3 clips a second at batch 16.

Targets are the transcripts with their Devanagari spans romanised. `training/romanise_overrides.tsv` sets the spelling
of common short words, because IndicXlit's greedy output for them is often an English look-alike (`key` for के, `caro` for
करो). The table applies to targets, references and hypotheses alike.

A train clip is dropped if its audio hash or normalised transcript matches a clip in HiACC's test or validation split or
OpenSLR-104's test archive. HiACC's own split shares every speaker between train and test, so 20% of its speakers (the
same ones in every run, chosen by hash) leave training, and the bar reads the test clips of those speakers. OpenSLR-104
speakers who are also in its test archive leave training too. `data_report.json` in the run folder counts all of this.
Srota itself was trained on HiACC's train split, so for a model that descends from it those speakers are new only in
this fine-tune; Svarah is the set with speakers neither has seen.

About a quarter of the clips carry a prompt with an entity list, rare words of their own text among rare words of other
clips, so that name biasing keeps working. HiACC comes three times per epoch and clips up to 4 s twice.

### Running it

```
python training/srota_finetune.py package --out <folder> --owner <kaggle user>
cd <folder>
kaggle datasets create -p dataset          # later runs: kaggle datasets version -p dataset -m "<what changed>"
kaggle kernels push -p kernel-smoke        # a little of every source, a few spoken clips, a stop and a resume, scoring on a few clips
kaggle kernels status <kaggle user>/cay-srota-finetune-smoke
kaggle kernels push -p kernel-run          # only after the smoke kernel has passed
kaggle kernels output <kaggle user>/cay-srota-finetune-run -p <run folder>
```

The run uses batch 4 with 4 accumulated steps, for 28,000 steps at most, and it first takes one step on the longest clips, so a run that cannot fit
stops at once. A batch that runs out of memory later is skipped and counted. Training stops itself with its checkpoints in
the output 90 minutes before the session's 6 hours, and scoring leaves its last sets out if it runs over. To go on, write the package again with `--resume`, which attaches the kernel's own last
output, and push `kernel-run`.

### Scoring

`score` decodes HiACC's test clips, the 200 test commands, Svarah and 1,000 of OpenSLR-104's test clips, in that order, with
Srota as published and with the adapter that had the best dev loss, then writes `scores.json` and the hypotheses. WER and CER are `crates/cay-bench`'s definitions with both sides
romanised; the Latin share is read from what the model wrote, before any romanising. The kernel judges WER at most 14% on HiACC's held-out speakers, at least 98% of words in Latin script on HiACC and on the
test commands, WER at most 10% on the test commands, and Svarah WER no more than 0.5 points over Srota as published. The
bars it cannot measure are listed as open in `scores.json`: name recall and the final-transcript time on the target machine.

Weights that descend from OpenSLR-104 or Srota are published under CC BY-SA 4.0 and credit Qwen3-ASR, Srota and every
dataset above (ADR-0014).

### Exporting IndicXlit

`training/indicxlit_export.py` writes `encoder.onnx`, `decoder.onnx` (int8) and `vocab.json` for `cay-stt`'s romanising step, then checks them against the PyTorch port. On 2,000 words from the fine-tune's table: 98.6% the same, 11.4 MB, 21 ms a word at p50 and 38 ms at p95 on one CPU thread on a busy laptop. The port's greedy output is poor on short words, so the runtime should use `training/romanise_overrides.tsv` first. It needs `onnx` and `onnxruntime`, in the training environment only.
