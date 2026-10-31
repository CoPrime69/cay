//! Accuracy and latency metrics. Every bar Cay is measured against uses these definitions;
//! docs/evals.md explains each one.
//!
//! Text metrics take text that is already in Latin script. Romanising Devanagari spans is a
//! separate step that this crate does not do yet, so a Devanagari word in a reference or a
//! hypothesis is compared as written.

use crate::lexicon::Lexicon;

/// z for a two-sided 95% interval (the 0.975 quantile of the standard normal).
const Z_95: f64 = 1.959_963_984_540_054;

/// Edit operations over a reference length: a word error rate or a character error rate.
///
/// Rates over a corpus are summed counts, not a mean of per-line rates, so a long line
/// weighs more than a short one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ErrorRate {
    /// Substitutions, deletions and insertions (Levenshtein distance).
    pub edits: usize,
    /// Tokens in the reference.
    pub reference_len: usize,
}

impl ErrorRate {
    /// `edits / reference_len`; `None` when the reference is empty. Can exceed 1 when the
    /// hypothesis has many insertions.
    pub fn rate(self) -> Option<f64> {
        (self.reference_len > 0).then(|| self.edits as f64 / self.reference_len as f64)
    }
}

impl std::ops::Add for ErrorRate {
    type Output = ErrorRate;
    fn add(self, other: ErrorRate) -> ErrorRate {
        ErrorRate {
            edits: self.edits + other.edits,
            reference_len: self.reference_len + other.reference_len,
        }
    }
}

/// Lowercases `text`, removes punctuation, splits on whitespace and maps each word through
/// `lexicon`. Apostrophes are deleted ("don't" becomes "dont"); every other punctuation mark
/// becomes a space ("ok,bhejo" becomes "ok bhejo").
pub fn normalise(text: &str, lexicon: &Lexicon) -> Vec<String> {
    strip_punctuation(&text.to_lowercase())
        .split_whitespace()
        .map(|w| lexicon.canonical(w).to_string())
        .collect()
}

/// Deletes apostrophes and turns every other punctuation mark into a space. Also deletes the
/// byte order mark, which Windows tools put at the start of UTF-8 files and which would
/// otherwise stick to the first word.
pub(crate) fn strip_punctuation(text: &str) -> String {
    text.chars()
        .filter(|&c| !matches!(c, '\'' | '\u{2019}' | '\u{FEFF}'))
        .map(|c| if is_punctuation(c) { ' ' } else { c })
        .collect()
}

/// ASCII punctuation, the General Punctuation block, Latin-1 punctuation and the Devanagari
/// danda and double danda. Devanagari vowel signs and other combining marks are kept.
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}')
        || matches!(
            c,
            '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '\u{0964}' | '\u{0965}'
        )
}

/// Word error rate of `hypothesis` against `reference`, both normalised with `lexicon`.
pub fn wer(reference: &str, hypothesis: &str, lexicon: &Lexicon) -> ErrorRate {
    let r = normalise(reference, lexicon);
    let h = normalise(hypothesis, lexicon);
    ErrorRate {
        edits: edit_distance(&r, &h),
        reference_len: r.len(),
    }
}

/// Character error rate over the normalised words joined by single spaces, so a missing
/// word boundary costs one edit. Characters are Unicode scalar values.
pub fn cer(reference: &str, hypothesis: &str, lexicon: &Lexicon) -> ErrorRate {
    let chars = |t: &str| normalise(t, lexicon).join(" ").chars().collect::<Vec<_>>();
    let (r, h) = (chars(reference), chars(hypothesis));
    ErrorRate {
        edits: edit_distance(&r, &h),
        reference_len: r.len(),
    }
}

/// Levenshtein distance with unit costs, in O(len(b)) memory.
fn edit_distance<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(x != y);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// A count out of a total, such as Latin-script words out of all words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Share {
    pub count: usize,
    pub total: usize,
}

impl Share {
    /// `count / total`; `None` when `total` is 0.
    pub fn ratio(self) -> Option<f64> {
        (self.total > 0).then(|| self.count as f64 / self.total as f64)
    }
}

impl std::ops::Add for Share {
    type Output = Share;
    fn add(self, other: Share) -> Share {
        Share {
            count: self.count + other.count,
            total: self.total + other.total,
        }
    }
}

/// Latin-script share: word tokens with no Devanagari code point, out of all word tokens.
///
/// Words are the whitespace-separated tokens left after punctuation is removed as in
/// [`normalise`]; no lowercasing or lexicon is applied. Devanagari is the Devanagari block
/// and its two extension blocks, so Devanagari digits count as Devanagari and ASCII digits
/// as Latin. A mixed token such as "fileको" counts as Devanagari.
pub fn latin_share(text: &str) -> Share {
    let stripped = strip_punctuation(text);
    let words = stripped.split_whitespace();
    let (count, total) = words.fold((0, 0), |(latin, all), w| {
        (latin + usize::from(!w.chars().any(is_devanagari)), all + 1)
    });
    Share { count, total }
}

/// Devanagari, Devanagari Extended and Devanagari Extended-A.
fn is_devanagari(c: char) -> bool {
    matches!(c, '\u{0900}'..='\u{097F}' | '\u{A8E0}'..='\u{A8FF}' | '\u{11B00}'..='\u{11B5F}')
}

/// A closed interval of proportions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
}

/// The 95% Wilson score interval for `successes` out of `runs`. `None` when `runs` is 0 or
/// `successes > runs`. Bounds are clamped so rounding never takes them outside [0, 1] or past
/// the observed proportion.
pub fn wilson_95(successes: u64, runs: u64) -> Option<Interval> {
    if runs == 0 || successes > runs {
        return None;
    }
    let n = runs as f64;
    let p = successes as f64 / n;
    let z2 = Z_95 * Z_95;
    let denominator = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denominator;
    let half_width = Z_95 * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denominator;
    Some(Interval {
        low: (centre - half_width).clamp(0.0, p),
        high: (centre + half_width).clamp(p, 1.0),
    })
}

/// How one run of a task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Verify passed with no intervention.
    Full,
    /// Done, but with a question or a fallback.
    Partial,
    Fail,
}

/// Outcomes of repeated runs of one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub full: u64,
    pub partial: u64,
    pub fail: u64,
}

impl Tally {
    pub fn record(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Full => self.full += 1,
            Outcome::Partial => self.partial += 1,
            Outcome::Fail => self.fail += 1,
        }
    }

    pub fn runs(&self) -> u64 {
        self.full + self.partial + self.fail
    }

    /// The 95% Wilson interval of the full-success rate. A partial success is not a success.
    pub fn full_interval(&self) -> Option<Interval> {
        wilson_95(self.full, self.runs())
    }
}

/// The `pct`th percentile of pooled `samples` by the nearest-rank method: the smallest sample
/// such that at least `pct`% of the samples are less than or equal to it, so the result is
/// always one of the samples and nothing is interpolated. `None` when `samples` is empty,
/// any sample is NaN, or `pct` is not in 1..=100.
pub fn percentile(samples: &[f64], pct: u8) -> Option<f64> {
    if samples.is_empty() || !(1..=100).contains(&pct) || samples.iter().any(|s| s.is_nan()) {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    // Rank in 1..=n, in integers so 95% of 20 is exactly 19.
    let rank = (usize::from(pct) * sorted.len()).div_ceil(100);
    Some(sorted[rank - 1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn lex(tsv: &str) -> Lexicon {
        Lexicon::parse(tsv).unwrap()
    }

    #[test]
    fn normalise_lowercases_strips_punctuation_and_maps_variants() {
        let l = lex("kro\tkaro\nhe\thai\n");
        assert_eq!(
            normalise("Ye file Kro, please!  He?", &l),
            ["ye", "file", "karo", "please", "hai"]
        );
    }

    #[test]
    fn normalise_deletes_apostrophes_and_splits_on_other_marks() {
        let l = Lexicon::default();
        assert_eq!(normalise("don't ok,bhejo", &l), ["dont", "ok", "bhejo"]);
        assert_eq!(normalise("“kya” — haan…", &l), ["kya", "haan"]);
        assert_eq!(normalise("ये है।", &l), ["ये", "है"]);
        assert_eq!(normalise("don\u{2019}t", &l), ["dont"]);
        assert_eq!(normalise("ok\u{2030}haan\u{2049}", &l), ["ok", "haan"]);
    }

    #[test]
    fn normalise_drops_a_byte_order_mark() {
        let l = Lexicon::default();
        assert_eq!(normalise("\u{FEFF}ye file", &l), ["ye", "file"]);
        assert_eq!(wer("ye file", "\u{FEFF}ye file", &l).edits, 0);
        assert_eq!(latin_share("\u{FEFF} ye"), Share { count: 1, total: 1 });
    }

    #[test]
    fn normalise_keeps_devanagari_vowel_signs() {
        assert_eq!(
            normalise("फ़ाइल खोलो", &Lexicon::default()),
            ["फ़ाइल", "खोलो"]
        );
    }

    #[test]
    fn wer_counts_substitutions_deletions_and_insertions() {
        let l = Lexicon::default();
        // one substitution (b->x), one deletion (d), one insertion (e) over four words.
        let r = wer("a b c d", "a x c e e", &l);
        assert_eq!(
            r,
            ErrorRate {
                edits: 3,
                reference_len: 4
            }
        );
        assert_eq!(r.rate(), Some(0.75));
    }

    #[test]
    fn wer_maps_spelling_variants_before_comparing() {
        let l = lex("kro\tkaro\n");
        assert_eq!(wer("file band karo", "File band kro.", &l).edits, 0);
    }

    #[test]
    fn wer_of_empty_reference_has_no_rate() {
        let r = wer("", "extra words", &Lexicon::default());
        assert_eq!(
            r,
            ErrorRate {
                edits: 2,
                reference_len: 0
            }
        );
        assert_eq!(r.rate(), None);
    }

    #[test]
    fn cer_counts_characters_including_word_boundaries() {
        let l = Lexicon::default();
        let r = cer("ab cd", "abcd", &l);
        assert_eq!(
            r,
            ErrorRate {
                edits: 1,
                reference_len: 5
            }
        );
        assert_eq!(cer("hai", "hei", &l).edits, 1);
    }

    #[test]
    fn corpus_rates_sum_counts() {
        let total = ErrorRate {
            edits: 1,
            reference_len: 2,
        } + ErrorRate {
            edits: 0,
            reference_len: 8,
        };
        assert_eq!(total.rate(), Some(0.1));
    }

    #[test]
    fn latin_share_counts_words_without_devanagari() {
        assert_eq!(
            latin_share("मेरा favourite festival Diwali है"),
            Share { count: 3, total: 5 }
        );
        assert_eq!(latin_share("fileको kholo"), Share { count: 1, total: 2 });
        assert_eq!(latin_share("call 911 ९११ !"), Share { count: 2, total: 3 });
        // Devanagari Extended and Extended-A code points count as Devanagari.
        assert_eq!(
            latin_share("ok a\u{A8F2} b\u{11B00}"),
            Share { count: 1, total: 3 }
        );
        assert_eq!(latin_share("  ...  ").ratio(), None);
        assert_eq!(latin_share("kholo bhejo").ratio(), Some(1.0));
    }

    #[test]
    fn wilson_matches_known_values() {
        // 18/20: the reference interval is [0.6990, 0.9721].
        let i = wilson_95(18, 20).unwrap();
        assert!((i.low - 0.6990).abs() < 5e-4, "{i:?}");
        assert!((i.high - 0.9721).abs() < 5e-4, "{i:?}");
        let zero = wilson_95(0, 10).unwrap();
        assert_eq!(zero.low, 0.0);
        assert!((zero.high - 0.2775).abs() < 5e-4, "{zero:?}");
        assert_eq!(wilson_95(10, 10).unwrap().high, 1.0);
    }

    #[test]
    fn wilson_rejects_impossible_counts() {
        assert_eq!(wilson_95(0, 0), None);
        assert_eq!(wilson_95(3, 2), None);
    }

    #[test]
    fn tally_counts_only_full_runs_as_successes() {
        let mut t = Tally::default();
        for o in [
            Outcome::Full,
            Outcome::Full,
            Outcome::Partial,
            Outcome::Fail,
        ] {
            t.record(o);
        }
        assert_eq!(
            t,
            Tally {
                full: 2,
                partial: 1,
                fail: 1
            }
        );
        assert_eq!(t.runs(), 4);
        assert_eq!(t.full_interval(), wilson_95(2, 4));
        assert_eq!(Tally::default().full_interval(), None);
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let samples: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(percentile(&samples, 95), Some(19.0));
        assert_eq!(percentile(&samples, 50), Some(10.0));
        assert_eq!(percentile(&samples, 100), Some(20.0));
        assert_eq!(percentile(&samples, 1), Some(1.0));
        assert_eq!(percentile(&[0.3, 0.1, 0.2], 50), Some(0.2));
    }

    #[test]
    fn percentile_rejects_bad_input() {
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(percentile(&[1.0, f64::NAN], 50), None);
        assert_eq!(percentile(&[1.0], 0), None);
        assert_eq!(percentile(&[1.0], 101), None);
    }

    fn words() -> impl Strategy<Value = String> {
        prop::collection::vec("[a-z]{1,6}", 0..12).prop_map(|w| w.join(" "))
    }

    proptest! {
        #[test]
        fn identical_texts_have_no_errors(text in "\\PC{0,40}") {
            let l = Lexicon::default();
            prop_assert_eq!(wer(&text, &text, &l).edits, 0);
            prop_assert_eq!(cer(&text, &text, &l).edits, 0);
        }

        #[test]
        fn wer_is_bounded_by_the_longer_side(r in words(), h in words()) {
            let l = Lexicon::default();
            let e = wer(&r, &h, &l);
            let (rn, hn) = (normalise(&r, &l).len(), normalise(&h, &l).len());
            prop_assert_eq!(e.reference_len, rn);
            prop_assert!(e.edits >= rn.abs_diff(hn));
            prop_assert!(e.edits <= rn.max(hn));
            if let Some(rate) = e.rate() {
                prop_assert!(rate >= 0.0);
            }
        }

        #[test]
        fn wer_is_symmetric_in_edits(r in words(), h in words()) {
            let l = Lexicon::default();
            prop_assert_eq!(wer(&r, &h, &l).edits, wer(&h, &r, &l).edits);
        }

        #[test]
        fn normalise_is_idempotent(text in "\\PC{0,40}") {
            let l = lex("kro\tkaro\nhe\thai\n");
            let once = normalise(&text, &l).join(" ");
            prop_assert_eq!(normalise(&once, &l).join(" "), once);
        }

        #[test]
        fn wilson_bounds_lie_in_unit_range_and_contain_p(runs in 1u64..5_000, frac in 0.0f64..=1.0) {
            let successes = (frac * runs as f64).floor() as u64;
            let i = wilson_95(successes, runs).unwrap();
            let p = successes as f64 / runs as f64;
            prop_assert!(0.0 <= i.low && i.low <= p && p <= i.high && i.high <= 1.0, "{:?} p={}", i, p);
        }

        #[test]
        fn percentile_is_a_sample_and_monotonic(
            samples in prop::collection::vec(0.0f64..10.0, 1..200),
            a in 1u8..=100,
            b in 1u8..=100,
        ) {
            let (lo, hi) = (a.min(b), a.max(b));
            let pl = percentile(&samples, lo).unwrap();
            let ph = percentile(&samples, hi).unwrap();
            prop_assert!(samples.contains(&pl));
            prop_assert!(pl <= ph);
            let at_or_below = samples.iter().filter(|&&s| s <= ph).count();
            prop_assert!(at_or_below * 100 >= usize::from(hi) * samples.len());
        }
    }
}
