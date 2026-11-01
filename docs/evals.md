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
