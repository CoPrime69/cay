//! `cay-bench eval-text`: scores line-aligned reference and hypothesis files.

use std::fmt;
use std::path::Path;

use crate::metrics::{ErrorRate, Share, cer, latin_share, wer};
use cay_core::router::normalise::Lexicon;

pub const USAGE: &str =
    "usage: cay-bench eval-text --lexicon <lexicon.tsv> <reference.txt> <hypothesis.txt>";

/// Corpus scores for line `i` of the hypothesis against line `i` of the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub pairs: usize,
    pub wer: ErrorRate,
    pub cer: ErrorRate,
    /// Latin-script share of the hypothesis, as written (before normalisation).
    pub latin: Share,
}

/// Scores each line pair and sums the counts. Fails when the line counts differ.
pub fn evaluate(reference: &str, hypothesis: &str, lexicon: &Lexicon) -> Result<Report, String> {
    let (r, h): (Vec<&str>, Vec<&str>) =
        (reference.lines().collect(), hypothesis.lines().collect());
    if r.len() != h.len() {
        return Err(format!(
            "the reference has {} lines and the hypothesis {}; they must pair line by line",
            r.len(),
            h.len()
        ));
    }
    let mut report = Report {
        pairs: r.len(),
        wer: ErrorRate::default(),
        cer: ErrorRate::default(),
        latin: Share::default(),
    };
    for (r, h) in r.iter().zip(&h) {
        report.wer = report.wer + wer(r, h, lexicon);
        report.cer = report.cer + cer(r, h, lexicon);
        report.latin = report.latin + latin_share(h);
    }
    Ok(report)
}

/// Runs the command for `args` (without the program name) and returns what to print.
pub fn run(args: &[String]) -> Result<String, String> {
    let [command, flag, lexicon, reference, hypothesis] = args else {
        return Err(USAGE.to_string());
    };
    if command != "eval-text" || flag != "--lexicon" {
        return Err(USAGE.to_string());
    }
    let read = |path: &str| std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"));
    let lexicon = Lexicon::load(Path::new(lexicon)).map_err(|e| format!("{lexicon}: {e}"))?;
    let report = evaluate(&read(reference)?, &read(hypothesis)?, &lexicon)?;
    Ok(report.to_string())
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn rate(
            f: &mut fmt::Formatter<'_>,
            name: &str,
            value: Option<f64>,
            n: usize,
            d: usize,
        ) -> fmt::Result {
            match value {
                Some(v) => writeln!(f, "{name:<12} {v:.4} ({n}/{d})"),
                None => writeln!(f, "{name:<12} n/a ({n}/{d})"),
            }
        }
        writeln!(f, "{:<12} {}", "pairs", self.pairs)?;
        rate(
            f,
            "wer",
            self.wer.rate(),
            self.wer.edits,
            self.wer.reference_len,
        )?;
        rate(
            f,
            "cer",
            self.cer.rate(),
            self.cer.edits,
            self.cer.reference_len,
        )?;
        rate(
            f,
            "latin_share",
            self.latin.ratio(),
            self.latin.count,
            self.latin.total,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn evaluates_line_pairs_as_one_corpus() {
        let l = Lexicon::parse("kro\tkaro\n").unwrap();
        let r = evaluate(
            "file band karo\nkholo chrome\n",
            "File band kro\nkholo crome\n",
            &l,
        )
        .unwrap();
        assert_eq!(r.pairs, 2);
        assert_eq!(
            r.wer,
            ErrorRate {
                edits: 1,
                reference_len: 5
            }
        );
        assert_eq!(
            r.cer,
            ErrorRate {
                edits: 1,
                reference_len: 26
            }
        );
        assert_eq!(r.latin, Share { count: 5, total: 5 });
    }

    #[test]
    fn latin_share_is_measured_on_the_hypothesis() {
        let r = evaluate("मेरा file\n", "mera file\n", &Lexicon::default()).unwrap();
        assert_eq!(r.latin, Share { count: 2, total: 2 });
    }

    #[test]
    fn rejects_files_of_different_lengths() {
        let err = evaluate("a\nb\n", "a\n", &Lexicon::default()).unwrap_err();
        assert!(err.contains("2") && err.contains("1"), "{err}");
    }

    #[test]
    fn report_prints_rates_and_counts() {
        let r = Report {
            pairs: 2,
            wer: ErrorRate {
                edits: 1,
                reference_len: 5,
            },
            cer: ErrorRate {
                edits: 0,
                reference_len: 0,
            },
            latin: Share { count: 3, total: 4 },
        };
        assert_eq!(
            r.to_string(),
            "pairs        2\nwer          0.2000 (1/5)\ncer          n/a (0/0)\nlatin_share  0.7500 (3/4)\n"
        );
    }

    #[test]
    fn run_rejects_bad_arguments() {
        for bad in [
            &[][..],
            &["eval"][..],
            &["eval-text", "ref.txt", "hyp.txt"][..],
            &["eval-text", "--lexicon", "lex.tsv", "ref.txt"][..],
            &["eval-text", "--lexicon", "lex.tsv", "a", "b", "c"][..],
        ] {
            assert_eq!(run(&args(bad)), Err(USAGE.to_string()), "{bad:?}");
        }
    }

    #[test]
    fn run_scores_the_fixture_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        let p = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let out = run(&args(&[
            "eval-text",
            "--lexicon",
            &p("lexicon.tsv"),
            &p("reference.txt"),
            &p("hypothesis.txt"),
        ]))
        .unwrap();
        assert!(
            out.starts_with("pairs        3\nwer          0.1000 (1/10)\n"),
            "{out}"
        );
    }

    #[test]
    fn run_reports_a_missing_file() {
        let err = run(&args(&[
            "eval-text",
            "--lexicon",
            "no/such/lexicon.tsv",
            "r",
            "h",
        ]))
        .unwrap_err();
        assert!(err.contains("no/such/lexicon.tsv"), "{err}");
    }
}
