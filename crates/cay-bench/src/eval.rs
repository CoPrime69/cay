//! `cay-bench eval`: the rules router's accuracy over a split of the synthetic command set.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::UNIX_EPOCH;

use cay_core::grammar::{LocalNow, Mode, Request, parse_plan};
use cay_core::router::alias::Aliases;
use cay_core::router::l0::{self, Context, L0Result, Rules};
use cay_core::router::normalise::Lexicon;
use cay_skill_api::args::ArgValue;
use cay_skill_api::ids::{ElemId, ListVersion, ShortId};
use cay_skill_api::manifest::{ArgName, ManifestSet};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::skill::{Element, ElementList};
use cay_skill_api::text::{Transcript, Word};
use serde::Deserialize;

use crate::dataset;
use crate::metrics::Share;

pub const USAGE: &str =
    "usage: cay-bench eval --split <dev|test> [--subset <n>] [--data <file.jsonl>] [--gate]";

/// One line of a split's `.jsonl` file (docs/training.md, "Rows").
#[derive(Debug, Clone, Deserialize)]
pub struct Row {
    pub words: Vec<String>,
    pub expected_line: String,
    pub lang: String,
    pub template_id: String,
    pub elements: Vec<RowElement>,
    pub split: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RowElement {
    pub id: String,
    pub role: String,
    pub name: String,
}

/// What the rules did with one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A plan equal to the expected line: skill ids, argument values and the draft flag.
    Exact,
    /// Decided, and not what was expected.
    Wrong,
    /// Not decided: the model router would take it.
    Miss,
}

/// Counts over a set of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub exact: usize,
    pub wrong: usize,
    pub miss: usize,
}

/// The scores of one run; `Display` prints them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub split: String,
    /// Where the rows came from.
    pub data: String,
    pub all: Tally,
    pub by_lang: BTreeMap<String, Tally>,
    /// Template id → how many of its rows the rules decided wrongly.
    pub wrong_templates: BTreeMap<String, usize>,
}

/// The indexes to score: all of them, or `subset` evenly spaced ones, so the same subset comes back
/// every run and both languages (each a block of the file) are represented.
pub fn pick(len: usize, subset: Option<usize>) -> Vec<usize> {
    let n = subset.map_or(len, |n| n.min(len));
    (0..n).map(|i| i * len / n).collect()
}

/// What the rules make of one row, against its expected line read by the model router's own parser.
pub fn score(row: &Row, set: &ManifestSet, rules: &Rules) -> Result<Verdict, String> {
    let words = row
        .words
        .iter()
        .map(|w| Word {
            w: w.clone(),
            t0: None,
            t1: None,
        })
        .collect();
    let transcript = Transcript {
        words,
        script_share: 1.0,
        utt_id: 0,
    };
    let list = element_list(row)?;
    let request = Request {
        transcript: &transcript,
        list: list.as_ref(),
        mode: Mode::Route {
            chain: true,
            triggers: true,
        },
        bridge: true,
        // Only a clock time reads this, and the rules never produce one.
        now: LocalNow {
            utc: UNIX_EPOCH,
            offset_s: 0,
        },
    };
    let expected = parse_plan(&row.expected_line, set, &request, PlanSource::L0)
        .map_err(|e| format!("{}: {e}", row.template_id))?;
    Ok(
        match l0::route(&transcript, rules, &Aliases::empty(), &Context::default()) {
            L0Result::Miss => Verdict::Miss,
            L0Result::Plan(plan) if same_plan(&plan, &expected) => Verdict::Exact,
            _ => Verdict::Wrong,
        },
    )
}

fn element_list(row: &Row) -> Result<Option<ElementList>, String> {
    if row.elements.is_empty() {
        return Ok(None);
    }
    let bad_id = || format!("{}: an element id is not one symbol", row.template_id);
    let elems = row
        .elements
        .iter()
        .map(|e| {
            let mut chars = e.id.chars();
            let symbol = chars.next().filter(|_| chars.next().is_none());
            let id = symbol.and_then(ShortId::parse).ok_or_else(bad_id)?;
            Ok(Element {
                id: ElemId(id),
                role: e.role.clone(),
                name: e.name.clone(),
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(Some(ElementList {
        version: ListVersion(1),
        url: String::new(),
        elems,
    }))
}

/// Equal in what "exact match" counts: skills, argument values and the draft flag. Provenance is not
/// part of it: the parser gives a router-chosen value the whole command, the rules the slot's words.
fn same_plan(a: &Plan, b: &Plan) -> bool {
    fn values(l: &PlanLine) -> impl Iterator<Item = (&ArgName, &ArgValue)> {
        l.args.0.iter().map(|(name, arg)| (name, arg.value()))
    }
    let same_line = |(x, y): (&PlanLine, &PlanLine)| x.skill == y.skill && values(x).eq(values(y));
    a.wants_draft == b.wants_draft
        && a.lines.len() == b.lines.len()
        && a.lines.iter().zip(&b.lines).all(same_line)
}

/// Scores the subset of `rows`. Fails on a row of another split, so the test file cannot be passed
/// off as dev.
pub fn evaluate(
    rows: &[Row],
    split: &str,
    subset: Option<usize>,
    data: &str,
    set: &ManifestSet,
    rules: &Rules,
) -> Result<Report, String> {
    if let Some(other) = rows.iter().find(|r| r.split != split) {
        return Err(format!(
            "{data} holds a {} row; this run is for the {split} split",
            other.split
        ));
    }
    let mut report = Report {
        split: split.to_string(),
        data: data.to_string(),
        all: Tally::default(),
        by_lang: BTreeMap::new(),
        wrong_templates: BTreeMap::new(),
    };
    for i in pick(rows.len(), subset) {
        let row = &rows[i];
        let verdict = score(row, set, rules)?;
        report.all.add(verdict);
        report
            .by_lang
            .entry(row.lang.clone())
            .or_default()
            .add(verdict);
        if verdict == Verdict::Wrong {
            *report
                .wrong_templates
                .entry(row.template_id.clone())
                .or_default() += 1;
        }
    }
    Ok(report)
}

/// One row per line. An error names the line and never quotes it.
pub fn parse_rows(text: &str) -> Result<Vec<Row>, String> {
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str(line).map_err(|e| {
                format!(
                    "line {}: {:?} error, column {}",
                    i + 1,
                    e.classify(),
                    e.column()
                )
            })
        })
        .collect()
}

struct Options {
    split: String,
    subset: Option<usize>,
    data: Option<String>,
    gate: bool,
}

fn parse_args(args: &[String]) -> Option<Options> {
    let (command, mut rest) = args.split_first()?;
    if command != "eval" {
        return None;
    }
    let (mut split, mut subset, mut data, mut gate) = (None, None, None, false);
    while let Some((flag, tail)) = rest.split_first() {
        rest = tail;
        if flag == "--gate" && !gate {
            gate = true;
            continue;
        }
        let (value, tail) = rest.split_first()?;
        rest = tail;
        match flag.as_str() {
            "--split" if split.is_none() => split = Some(value.clone()),
            "--subset" if subset.is_none() => {
                subset = Some(value.parse().ok().filter(|&n: &usize| n > 0)?);
            }
            "--data" if data.is_none() => data = Some(value.clone()),
            _ => return None,
        }
    }
    Some(Options {
        split: split?,
        subset,
        data,
        gate,
    })
}

/// Runs the command for `args` (without the program name) and returns what to print.
pub fn run(args: &[String]) -> Result<String, String> {
    let options = parse_args(args).ok_or(USAGE)?;
    match (options.split.as_str(), options.gate) {
        ("dev", false) | ("test", true) => {}
        ("test", false) => {
            return Err(
                "the test split measures the bars, not day-to-day work: use --split dev, \
                        or pass --gate when running a gate"
                    .to_string(),
            );
        }
        ("dev", true) => return Err("--gate is only for --split test".to_string()),
        (other, _) => return Err(format!("{other} is not an evaluation split: use dev")),
    }
    let (rows, data) = match &options.data {
        Some(path) => (
            std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?,
            format!("{path} (not checked against the lock)"),
        ),
        None => dataset::router_split(&options.split)?,
    };
    let root = repo_root();
    let set = ManifestSet::load_dir(&root.join("skills")).map_err(|e| e.to_string())?;
    let lexicon_path = root.join("evals/lexicon.tsv");
    let lexicon = Lexicon::load(&lexicon_path).map_err(|e| e.to_string())?;
    let rules = Rules::new(&set, lexicon);
    let rows = parse_rows(&rows)?;
    let report = evaluate(&rows, &options.split, options.subset, &data, &set, &rules)?;
    Ok(report.to_string())
}

impl Tally {
    fn add(&mut self, verdict: Verdict) {
        match verdict {
            Verdict::Exact => self.exact += 1,
            Verdict::Wrong => self.wrong += 1,
            Verdict::Miss => self.miss += 1,
        }
    }

    fn rows(self) -> usize {
        self.exact + self.wrong + self.miss
    }

    /// Exact matches out of all rows.
    fn exact_match(self) -> Share {
        Share {
            count: self.exact,
            total: self.rows(),
        }
    }
}

fn rate(share: Share) -> String {
    let value = share
        .ratio()
        .map_or("n/a".to_string(), |v| format!("{v:.4}"));
    format!("{value} ({}/{})", share.count, share.total)
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = self.all;
        writeln!(f, "{:<12} {}", "split", self.split)?;
        writeln!(f, "{:<12} {}", "data", self.data)?;
        writeln!(f, "{:<12} {}", "rows", all.rows())?;
        writeln!(f, "{:<12} {}", "exact_match", rate(all.exact_match()))?;
        let decided = Share {
            count: all.exact,
            total: all.exact + all.wrong,
        };
        writeln!(f, "{:<12} {}", "precision", rate(decided))?;
        let missed = Share {
            count: all.miss,
            total: all.rows(),
        };
        writeln!(f, "{:<12} {}", "miss", rate(missed))?;
        for (lang, tally) in &self.by_lang {
            writeln!(f, "{lang} exact_match {}", rate(tally.exact_match()))?;
        }
        for (template, count) in &self.wrong_templates {
            writeln!(f, "wrong {template} {count}")?;
        }
        Ok(())
    }
}

/// The repository root, for the manifests, the lexicon and the generator.
fn repo_root() -> &'static Path {
    dataset::repo_root()
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use proptest::prelude::*;

    use super::*;

    fn skills() -> &'static ManifestSet {
        static SET: OnceLock<ManifestSet> = OnceLock::new();
        SET.get_or_init(|| ManifestSet::load_dir(&repo_root().join("skills")).unwrap())
    }

    fn rules() -> &'static Rules {
        static R: OnceLock<Rules> = OnceLock::new();
        R.get_or_init(|| {
            let lexicon = Lexicon::load(&repo_root().join("evals/lexicon.tsv")).unwrap();
            Rules::new(skills(), lexicon)
        })
    }

    fn row(words: &str, line: &str) -> Row {
        Row {
            words: words.split(' ').map(String::from).collect(),
            expected_line: line.into(),
            lang: "en".into(),
            template_id: "t/en/00".into(),
            elements: Vec::new(),
            split: "dev".into(),
        }
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_rules_hit_equal_to_the_expected_line_is_exact() {
        let v = score(&row("turn wifi off", "w|off"), skills(), rules());
        assert_eq!(v, Ok(Verdict::Exact));
    }

    #[test]
    fn a_hit_on_another_value_is_wrong() {
        let v = score(&row("turn wifi off", "w|on"), skills(), rules());
        assert_eq!(v, Ok(Verdict::Wrong));
    }

    #[test]
    fn a_hit_on_another_skill_is_wrong() {
        let v = score(&row("turn wifi off", "b|off"), skills(), rules());
        assert_eq!(v, Ok(Verdict::Wrong));
    }

    #[test]
    fn a_span_is_compared_by_the_words_it_names() {
        // "open {app}": word 2 is the name the rules take; word 1 is not.
        let exact = score(&row("open Spotify", "o|2"), skills(), rules());
        let wrong = score(&row("open Spotify", "o|1"), skills(), rules());
        assert_eq!((exact, wrong), (Ok(Verdict::Exact), Ok(Verdict::Wrong)));
    }

    #[test]
    fn an_utterance_the_rules_leave_is_a_miss() {
        let v = score(&row("please do the thing", "w|off"), skills(), rules());
        assert_eq!(v, Ok(Verdict::Miss));
    }

    #[test]
    fn a_reply_on_a_command_row_is_wrong() {
        // The closed reply vocabulary comes first, so a command row that reads as a reply is decided.
        let v = score(&row("yes", "w|off"), skills(), rules());
        assert_eq!(v, Ok(Verdict::Wrong));
    }

    #[test]
    fn a_plan_of_more_lines_is_not_equal_to_its_first_line() {
        // The rules give only the first line, the same as the expected one.
        let said = "start Voidfall on steam";
        let one = score(&row(said, "L|2"), skills(), rules());
        let three = score(&row(said, "L|2\n4|$0\nw|on"), skills(), rules());
        assert_eq!((one, three), (Ok(Verdict::Exact), Ok(Verdict::Wrong)));
    }

    #[test]
    fn an_argument_the_rules_left_out_makes_it_wrong() {
        let said = "create a github repo called demo";
        let same = score(&row(said, "r|6"), skills(), rules());
        let more = score(&row(said, "r|6|private"), skills(), rules());
        assert_eq!((same, more), (Ok(Verdict::Exact), Ok(Verdict::Wrong)));
    }

    #[test]
    fn the_draft_flag_counts() {
        // Same skill and arguments as the rules' plan, but the expected line drafts.
        let said = "whatsapp Rahul hello";
        let plain = score(&row(said, "7|2|3"), skills(), rules());
        let drafted = score(&row(said, "7|2|3>"), skills(), rules());
        assert_eq!((plain, drafted), (Ok(Verdict::Exact), Ok(Verdict::Wrong)));
    }

    #[test]
    fn an_expected_line_the_grammar_cannot_read_stops_the_run() {
        let e = score(&row("turn wifi off", "w|sideways"), skills(), rules());
        assert!(e.unwrap_err().contains("t/en/00"));
    }

    #[test]
    fn an_element_id_that_is_not_a_symbol_stops_the_run() {
        let mut r = row("click Save", "c|a");
        r.elements = vec![RowElement {
            id: "toolong".into(),
            role: "button".into(),
            name: "Save".into(),
        }];
        assert!(score(&r, skills(), rules()).is_err());
    }

    #[test]
    fn a_row_with_elements_reads_its_element_line() {
        let mut r = row("press Save", "c|a");
        r.elements = vec![RowElement {
            id: "a".into(),
            role: "button".into(),
            name: "Save".into(),
        }];
        assert!(score(&r, skills(), rules()).is_ok());
    }

    #[test]
    fn evaluate_counts_by_language_and_names_wrong_templates_only() {
        let mut hi = row("wifi band karo", "w|off");
        hi.lang = "hi-Latn".into();
        hi.template_id = "t/hi/00".into();
        let mut wrong = row("turn wifi off", "w|on");
        wrong.template_id = "bad/en/01".into();
        let rows = [
            row("turn wifi off", "w|off"),
            wrong,
            row("do the thing please", "w|off"),
            hi,
        ];
        let r = evaluate(&rows, "dev", None, "here", skills(), rules()).unwrap();
        assert_eq!(
            r.all,
            Tally {
                exact: 2,
                wrong: 1,
                miss: 1
            }
        );
        assert_eq!(
            r.by_lang["en"],
            Tally {
                exact: 1,
                wrong: 1,
                miss: 1
            }
        );
        assert_eq!(
            r.by_lang["hi-Latn"],
            Tally {
                exact: 1,
                wrong: 0,
                miss: 0
            }
        );
        assert_eq!(r.wrong_templates.len(), 1);
        assert_eq!(r.wrong_templates["bad/en/01"], 1);
    }

    #[test]
    fn evaluate_refuses_a_row_of_another_split() {
        // Passing the test file with --split dev must not put test rows in the day-to-day loop.
        let mut r = row("turn wifi off", "w|off");
        r.split = "test".into();
        let e = evaluate(&[r], "dev", None, "here", skills(), rules()).unwrap_err();
        assert!(e.contains("test"), "{e}");
    }

    #[test]
    fn evaluate_scores_only_the_subset() {
        let rows = vec![row("turn wifi off", "w|off"); 10];
        let r = evaluate(&rows, "dev", Some(4), "here", skills(), rules()).unwrap();
        assert_eq!(r.all.exact, 4);
    }

    #[test]
    fn the_report_prints_rates_with_their_counts() {
        let mut by_lang = BTreeMap::new();
        by_lang.insert(
            "en".to_string(),
            Tally {
                exact: 3,
                wrong: 1,
                miss: 4,
            },
        );
        let mut wrong_templates = BTreeMap::new();
        wrong_templates.insert("net.wifi/en/00".to_string(), 1);
        let text = Report {
            split: "dev".into(),
            data: "somewhere".into(),
            all: Tally {
                exact: 3,
                wrong: 1,
                miss: 4,
            },
            by_lang,
            wrong_templates,
        }
        .to_string();
        assert!(text.contains("rows         8"), "{text}");
        assert!(text.contains("exact_match  0.3750 (3/8)"), "{text}");
        assert!(text.contains("precision    0.7500 (3/4)"), "{text}");
        assert!(text.contains("miss         0.5000 (4/8)"), "{text}");
        assert!(text.contains("en exact_match 0.3750 (3/8)"), "{text}");
        assert!(text.contains("wrong net.wifi/en/00 1"), "{text}");
    }

    #[test]
    fn no_decisions_print_as_not_available() {
        let text = Report {
            split: "dev".into(),
            data: "x".into(),
            all: Tally {
                exact: 0,
                wrong: 0,
                miss: 2,
            },
            by_lang: BTreeMap::new(),
            wrong_templates: BTreeMap::new(),
        }
        .to_string();
        assert!(text.contains("precision    n/a (0/0)"), "{text}");
    }

    #[test]
    fn rows_parse_line_by_line_and_a_bad_line_names_its_number() {
        let line = r#"{"utterance":"turn wifi off","words":["turn","wifi","off"],"expected_line":"w|off","skill":"net.wifi","lang":"en","template_id":"t","entity_ids":{},"elements":[],"split":"dev"}"#;
        let rows = parse_rows(&format!("{line}\n{line}\n")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].words[2], "off");
        let e = parse_rows(&format!("{line}\nnot json\n")).unwrap_err();
        assert!(e.contains("line 2"), "{e}");
    }

    #[test]
    fn usage_errors_name_the_command() {
        for bad in [
            &[][..],
            &["eval"],
            &["eval", "--split"],
            &["eval", "--split", "dev", "--subset"],
            &["eval", "--split", "dev", "--subset", "0"],
            &["eval", "--split", "dev", "--subset", "lots"],
            &["eval", "--split", "dev", "--what"],
            &["eval", "--split", "dev", "--split", "dev"],
            &["other", "--split", "dev"],
        ] {
            assert_eq!(run(&args(bad)), Err(USAGE.to_string()), "{bad:?}");
        }
    }

    #[test]
    fn the_train_split_is_not_an_evaluation_split() {
        let e = run(&args(&["eval", "--split", "train"])).unwrap_err();
        assert!(e.contains("train"), "{e}");
    }

    #[test]
    fn the_test_split_needs_the_gate_flag() {
        let e = run(&args(&["eval", "--split", "test"])).unwrap_err();
        assert!(e.contains("--gate"), "{e}");
        let e = run(&args(&["eval", "--split", "dev", "--gate"])).unwrap_err();
        assert!(e.contains("--gate"), "{e}");
    }

    #[test]
    fn a_data_file_is_scored_as_given_and_named_in_the_report() {
        let dir = std::env::temp_dir().join(format!("cay-bench-eval-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("dev.jsonl");
        let line = r#"{"words":["turn","wifi","off"],"expected_line":"w|off","lang":"en","template_id":"t","elements":[],"split":"dev"}"#;
        std::fs::write(&path, format!("{line}\n{line}\n")).unwrap();
        let path_text = path.to_str().unwrap();
        let text = run(&args(&["eval", "--split", "dev", "--data", path_text])).unwrap();
        assert!(text.contains("rows         2"), "{text}");
        assert!(text.contains(path_text), "{text}");
        assert!(text.contains("not checked"), "{text}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_data_file_is_an_error_naming_it() {
        let e = run(&args(&[
            "eval",
            "--split",
            "dev",
            "--data",
            "no-such.jsonl",
        ]))
        .unwrap_err();
        assert!(e.contains("no-such.jsonl"), "{e}");
    }

    proptest! {
        #[test]
        fn a_subset_is_the_right_size_in_order_and_in_range(len in 0usize..3000, n in 1usize..3000) {
            let picked = pick(len, Some(n));
            prop_assert_eq!(picked.len(), n.min(len));
            prop_assert!(picked.windows(2).all(|w| w[0] < w[1]));
            prop_assert!(picked.iter().all(|&i| i < len));
        }

        #[test]
        fn a_subset_takes_both_halves_evenly(half in 1usize..2000, n in 1usize..2000) {
            // The rows of a language are one block, so even spacing keeps the languages balanced.
            let picked = pick(half * 2, Some(n));
            let first = picked.iter().filter(|&&i| i < half).count();
            prop_assert!(first.abs_diff(picked.len() - first) <= 1);
        }
    }

    #[test]
    fn no_subset_takes_every_row() {
        assert_eq!(pick(3, None), [0, 1, 2]);
    }
}
