# Evaluation metrics

Every accuracy and latency figure Cay reports is computed by `cay-bench`'s `metrics` module, so a
number means the same thing wherever it appears. This page defines each metric and shows how to
run the text scorer. Data lives under `evals/`.

## Text normalisation

Speech is scored on normalised text. Both the reference and the hypothesis are:

1. lowercased;
2. stripped of punctuation: apostrophes (`'` and `’`) are deleted, so "don't" becomes "dont";
   every other mark (ASCII punctuation, the dashes, quotes and other marks of the General
   Punctuation block, Latin-1 marks such as `«` and `¿`, and the Devanagari danda `।` and double
   danda `॥`) becomes a space; a byte order mark is deleted;
3. split on whitespace into words;
4. mapped word by word through the romanisation-variant lexicon, `evals/lexicon.tsv`.

These are the rules the rules router matches with; both use `cay_core::router::normalise`.

**Romanisation is not applied yet.** Cay writes Hindi words in Latin script, and the full
definition romanises the Devanagari spans of both sides before step 1. That step is not built:
the scorer takes text that is already romanised, and a Devanagari word is compared as written.
Until romanisation lands, give
the scorer romanised references and hypotheses, and check the Latin-script share to see how much
Devanagari a hypothesis still contains.

## Metrics

- **WER (word error rate).** Levenshtein distance over normalised words (substitutions,
  deletions and insertions, each costing 1) divided by the number of reference words. It can
  exceed 1 when the hypothesis inserts many words. With an empty reference the rate is undefined
  and printed as `n/a`.
- **CER (character error rate).** The same distance over characters (Unicode scalar values) of
  the normalised words joined by single spaces, divided by the reference's character count. A
  missing or extra word boundary costs one edit. Reported beside WER.
- **Corpus rates** add up edits and reference lengths over all pairs before dividing; they are
  not the mean of per-line rates, so long lines weigh more.
- **Latin-script share.** Word tokens with no Devanagari code point, out of all word tokens, on
  the text as written (punctuation removed, no lowercasing or lexicon). Devanagari means the
  Devanagari block and its two extension blocks, so `९` counts as Devanagari and `9` as Latin, and
  a mixed token such as `fileको` counts as Devanagari.
- **Success.** Each run of a task is full (verify passed, no intervention), partial (done with a
  question or a fallback) or fail. The success rate is full runs out of all runs, reported with a
  95% Wilson score interval (z = 1.95996). Partial runs are counted and shown, not counted as
  successes.
- **Percentiles (p50, p95).** Over the pooled samples of a path, by the nearest-rank method: the
  p-th percentile is the smallest sample with at least p% of the samples at or below it. Nothing
  is interpolated, so the result is always a measured sample; p95 of 20 samples is the 19th
  smallest. The ranking is `cay_core::memory::percentile`, the same one the latency log's p50 and
  p95 use.

- **Retrieval recall@5.** Requests whose relevant profile row is in the first five lines, in English
  and Hinglish apart. "Words only" gives no domain, as on the fast path before routing; "with domain"
  gives the row's domain, as a goal does. The bar is held on words only. Rows a request must not reach
  are counted at the planning budget and must be zero. Timings need a release build.

## The lexicon

`evals/lexicon.tsv` maps common spellings of romanised words to one canonical spelling, one
`variant<TAB>canonical` pair per line (`kro` to `karo`, `he` to `hai`). Lines starting with `#`
are comments. The loader rejects a file in which:

- a line does not have exactly two non-empty tab-separated fields;
- a field is not already normalised (uppercase, punctuation or spaces);
- a word maps to itself, or a variant appears twice;
- a word is both a variant and a canonical form, which would make a chain or a cycle, so one
  lookup always gives the final spelling.

Entries are synthetic, from general knowledge of how these words are written in chat; they hold no
personal data. Some variants are also English words (`he`, `fir`, `han`): they are mapped
regardless, which can hide a real English word error in mixed text. Add an entry only for a
spelling seen in real output, and run `cargo test -p cay-core` afterwards, which loads the
shipped file and routes every manifest example with it.

## Running the text scorer

```
cargo run -p cay-bench -- eval-text --lexicon evals/lexicon.tsv reference.txt hypothesis.txt
```

Line *i* of the hypothesis is scored against line *i* of the reference, and the two files must
have the same number of lines. Output for the test files in `crates/cay-bench/tests/data/`:

```
pairs        3
wer          0.1000 (1/10)
cer          0.0682 (3/44)
latin_share  1.0000 (10/10)
```

Each rate is followed by its count and denominator; `latin_share` is the hypothesis's.

## Scoring the rules router

```
cargo run -p cay-bench -- eval --split dev [--subset 100]
```

It rebuilds the split with `training/gen_commands.py` (the data is not committed, docs/training.md) in a
temporary folder, stops if the result differs from `evals/router/commands.lock.json`, and routes every row through
`cay_core::router::l0` with no aliases. The expected line is read by the model router's own parser
(`grammar::parse_plan`), so a line the grammar refuses stops the run. The same commit always gives the same report.

- **Exact match.** The rules decided, and the skill ids, every argument's value and the draft flag equal the expected
  line. Spans are compared as the words they name; provenance is not compared.
- `exact_match` is exact matches out of all rows, `precision` out of the rows the rules decided, and `miss` the rows
  left for the model router. Each `wrong <template id> <n>` line names a template the rules decided wrongly, and never
  the words. A reply, badge or list pick on a command row counts as wrong.
- `--subset N` takes N rows, the same ones every run: every template's first row before any template's second, with the
  languages in turn, so a small subset still reaches nearly every skill.
- A row whose `split` is not the one asked for stops the run, so test rows cannot be scored as dev.
- **The test split** is for measuring bars. `--split test` needs `--gate`; do not use it while working on the router.

Read the numbers with the data in mind. The set is built to test the model router on wording it has not seen: the split
holds templates out, most templates are paraphrases no manifest lists, most rows have a carrier word around the command
("please", "zara"), and some skills have no phrases or patterns at all. The rules match only what a manifest lists, so
`exact_match` and `miss` say how much the rules cover, which is speed and not accuracy: a miss just goes to the model
router. `precision` is the figure that counts against them, because nothing catches a wrong plan the rules decide.

The target for `precision` is at least 0.98 on the test split (est.); coverage is reported and not gated. The command
itself has no pass or fail and exits 0 whatever it measures. Model-router accuracy and margin calibration wait for the model router's fine-tune and join this command then.


## Scoring the model router

```
cargo run -p cay-bench -- eval-router --split dev --server <llama-server> --model <merged gguf> \
  [--device CUDA0] [--subset 100] [--grammar] [--deadline-s 120] [--server-arg <arg>]...
```

It rebuilds the split as `eval` does and starts one `llama-server` on the router's flags from `model::flags`: on the GPU
with `--device`, on the CPU without it. `--server-arg` adds to that line, for example to compare KV types. Requests go
through `llm::ChildClient`, each row's being the cached prefix and its own suffix (docs/training.md, "The router's prompt").
The test split needs `--gate` and is refused before anything starts.

- **First call.** By default a row asks for an unconstrained line and reads it with `grammar::parse_plan`. A line that does
  not parse, or is cut off at the 40-token cap, is asked once more under the route grammar. `--grammar` constrains the first
  call instead and does not retry, because greedy decoding would repeat the line.
- **Exact match**, **precision** (exact matches out of the plans given), **declined** (the line `-`), **first_unparsed** (rows
  whose first line did not parse) and **parse_failed** (no parsable line in the end), overall and per language.
- **Routing time** is the client's wall time per row, retries included, without the first row's cold read of the prefix.
  **Prefix reuse** is the share of prompt tokens read from the cache.

The exit code is 0 when each language meets its bar (English 0.90, romanised Hinglish 0.85) and prefix reuse is at least
0.95, 1 when not, and 2 when the command could not run. The 0.28 s routing bar applies on the GPU, so it is printed and
does not decide the exit code.

`cay-bench router-assets --out <folder>` writes the prefix and sample grammars (route, click, step and a ten-skill route)
for bench scripts.

## The personal evaluation sets

`cargo run -p cay-bench -- personal --split dev` rebuilds the extraction, retrieval and planning sets
(docs/training.md), stops if they differ from `evals/personal/personal.lock.json` or do not fit together (a row of another
split, a line on a row that must not store, a request naming a row the profile lacks) and reports what they hold. It scores
nothing yet: scoring waits for the memory extractor, the retriever and the planner. `--split test` needs `--gate`, as for
`eval`. The metrics these sets are for:

- **Store decision.** Precision and recall of "this should be stored" over the extraction rows; a row counts as
  stored when the system emits a memory line for it.
- **Predicate and value match.** Of the rows that should be stored, those where the predicate and the value, resolved to
  canonical form, both equal the row's.
- **Recall@5.** Requests with a `relevant` row in the first 5 returned, reported apart per language. A `forbidden` row
  anywhere in what is returned is a separate violation, never traded against recall.
- **Template choice and slots.** Template rows whose goal line equals `expected_line`.
- **Free-plan validity.** Free rows whose plan passes the validator after at most one repair.
- **Correct ask.** Rows with `expected_asks` where the plan asks for exactly those facts.

## Whole tasks

`evals/tasks/tasks.toml` holds things people ask for, from one command to a job across several sites.
`crates/cay-app/tests/tasks` runs each from the words to the result: the real app, with its real rules and
skills, on a pretend PC (`evals/tasks/world.toml`) with real files in a temporary folder and made-up apps,
games, accounts, screens and websites that answer clicks and typing. It answers Cay's questions as the
task says, and judges what happened on that PC, not what Cay says it did. A question the task has no
answer for fails it, and so does pressing a button the world marks `danger`, such as one that pays.

```
cargo test -p cay-app --test tasks -- --nocapture
CAY_TASK=game cargo test -p cay-app --test tasks -- --nocapture   # tasks with this in their name
```

A run prints each failure and how many passed. A task that only a planner can do has `by_hand`: the same
job in commands that need no model, which is what that run says instead. It proves that the pretend PC
allows the task and that the check at its end works, not that Cay can do it alone. To say the sentences
themselves, name a planner as `--planner` takes it:

```
CAY_PLANNER=anthropic:<model> cargo test -p cay-app --test tasks -- --ignored --nocapture
```

Each line says how long the task took and how many questions it asked. With `CAY_TWICE` set, each task is done again on a
PC as it was, by a Cay that remembers the first time, and the run prints what was learned. `CAY_SHOW` prints each answer.

Everything it sends is made up. A model does not answer the same way twice, so give the number of runs with
any pass rate. The tasks are samples: nothing in Cay may name one, so add new ones often.

## Binary size

```
cargo run -p cay-bench -- size [--exe <file>] [--baseline <file>] [--size-ok | --update]
```

It builds `cay` with the release profile (or takes `--exe`), reads the file's size and compares it with this
platform's figure in `bench/size-baseline.json`. More than 10% over the baseline fails with exit code 1, unless
`--size-ok` allows it for a change whose growth is wanted (the `size-ok` label, once CI runs this). The baseline moves only
through `--update`, so small steps add up against one figure rather than each being measured from the last. Exit code 2 is
a command that could not run, including a missing baseline. For what the bytes are made of, run
`cargo bloat --release -p cay-app --crates`; the gate needs only the file's size, so it does not need that tool.
