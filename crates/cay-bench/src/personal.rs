//! `cay-bench personal`: loads the personal layer's evaluation sets (docs/training.md, "Personal
//! evaluation sets"), checks them and scores the retriever and the secret filter. The extractor's and
//! the planner's scorers join here when they exist.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use cay_core::know::looks_secret;
use cay_core::router::normalise::Lexicon;
use cay_skill_api::predicates::Predicates;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::{dataset, retrieval};

pub const USAGE: &str = "usage: cay-bench personal --split <dev|test> [--gate]";

/// One utterance for memory extraction. `expected_line` is `None` for what must not be stored.
#[derive(Debug, Clone, Deserialize)]
pub struct ExtractionRow {
    pub id: String,
    pub words: Vec<String>,
    pub expected_line: Option<String>,
    pub store: bool,
    /// `statement`, `note`, or why it must not be stored.
    pub category: String,
    pub kind: Option<String>,
    pub predicate: Option<String>,
    pub value: Option<String>,
    pub subject: Option<String>,
    pub lang: String,
    pub split: String,
}

/// One memory, note, agenda item or entity of the synthetic profile.
#[derive(Debug, Clone, Deserialize)]
pub struct ProfileRow {
    pub id: String,
    pub table: String,
    pub kind: Option<String>,
    pub subject: Option<String>,
    pub domain: String,
    pub predicate: Option<String>,
    pub text: String,
    pub status: String,
    pub tainted: bool,
    pub sensitivity: String,
    pub lang: String,
}

/// One request and the profile rows a retriever must and must not return for it.
#[derive(Debug, Clone, Deserialize)]
pub struct RetrievalRow {
    pub id: String,
    pub words: Vec<String>,
    pub kind: String,
    pub domain: String,
    pub entity: Option<String>,
    pub relevant: Vec<String>,
    pub forbidden: Vec<String>,
    pub lang: String,
    pub split: String,
}

/// One goal: its route line, the slots said, what memory holds and what a plan must ask.
#[derive(Debug, Clone, Deserialize)]
pub struct PlanningRow {
    pub id: String,
    pub words: Vec<String>,
    pub expected_line: String,
    /// `template` or `free`.
    pub form: String,
    pub template: Option<String>,
    pub variant: String,
    pub slots: BTreeMap<String, String>,
    pub memory: BTreeMap<String, String>,
    pub expected_asks: Vec<String>,
    pub lang: String,
    pub split: String,
}

/// The three sets of one split, and the profile the retrieval rows run over.
#[derive(Debug, Clone)]
pub struct Sets {
    pub extraction: Vec<ExtractionRow>,
    pub retrieval: Vec<RetrievalRow>,
    pub planning: Vec<PlanningRow>,
    pub profile: Vec<ProfileRow>,
}

fn rows<T: DeserializeOwned>(set: &str, text: &str) -> Result<Vec<T>, String> {
    dataset::parse_jsonl(text).map_err(|e| format!("{set}: {e}"))
}

fn same_split<'a>(
    set: &str,
    split: &str,
    mut found: impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    match found.find(|s| *s != split) {
        Some(other) => Err(format!(
            "{set} holds a {other} row; this run is for the {split} split"
        )),
        None => Ok(()),
    }
}

/// Reads the sets of one split and checks they fit together: every row is of that split, a row
/// stored has a line and a row dropped has none, and every id a request names is in the profile.
pub fn parse_sets(
    split: &str,
    extraction: &str,
    retrieval: &str,
    planning: &str,
    profile: &str,
) -> Result<Sets, String> {
    let sets = Sets {
        extraction: rows("extraction", extraction)?,
        retrieval: rows("retrieval", retrieval)?,
        planning: rows("planning", planning)?,
        profile: rows("profile", profile)?,
    };
    same_split(
        "extraction",
        split,
        sets.extraction.iter().map(|r| r.split.as_str()),
    )?;
    same_split(
        "retrieval",
        split,
        sets.retrieval.iter().map(|r| r.split.as_str()),
    )?;
    same_split(
        "planning",
        split,
        sets.planning.iter().map(|r| r.split.as_str()),
    )?;
    if let Some(r) = sets
        .extraction
        .iter()
        .find(|r| r.store != r.expected_line.is_some())
    {
        return Err(format!(
            "extraction {}: store and expected_line disagree",
            r.id
        ));
    }
    let known: BTreeSet<&str> = sets.profile.iter().map(|p| p.id.as_str()).collect();
    for row in &sets.retrieval {
        if let Some(id) = row
            .relevant
            .iter()
            .chain(&row.forbidden)
            .find(|id| !known.contains(id.as_str()))
        {
            return Err(format!("retrieval {}: {id} is not in the profile", row.id));
        }
    }
    Ok(sets)
}

/// The sets of a split, rebuilt with the generator and checked against the committed lock, and each
/// file's name and hash for the report.
pub fn load(split: &str) -> Result<(Sets, Vec<String>), String> {
    let names = [
        format!("extraction.{split}.jsonl"),
        format!("retrieval.{split}.jsonl"),
        format!("planning.{split}.jsonl"),
        "profile.jsonl".to_string(),
    ];
    let files = dataset::generate(
        "training/gen_personal.py",
        "evals/personal/personal.lock.json",
        &names,
    )?;
    let [extraction, retrieval, planning, profile] = files.as_slice() else {
        return Err("the generator gave too few files".to_string());
    };
    let sets = parse_sets(
        split,
        &extraction.text,
        &retrieval.text,
        &planning.text,
        &profile.text,
    )?;
    let hashes = names
        .iter()
        .zip(&files)
        .map(|(name, file)| format!("{name} {}", file.sha256))
        .collect();
    Ok((sets, hashes))
}

fn parse_args(args: &[String]) -> Option<(String, bool)> {
    let (command, rest) = args.split_first()?;
    if command != "personal" {
        return None;
    }
    match rest {
        [flag, split] if flag == "--split" => Some((split.clone(), false)),
        [flag, split, gate] if flag == "--split" && gate == "--gate" => Some((split.clone(), true)),
        _ => None,
    }
}

/// Runs the command for `args` (without the program name) and returns what to print.
pub fn run(args: &[String]) -> Result<String, String> {
    let (split, gate) = parse_args(args).ok_or(USAGE)?;
    dataset::check_split(&split, gate)?;
    let (sets, hashes) = load(&split)?;
    let lexicon = Lexicon::load(&dataset::repo_root().join("evals/lexicon.tsv"))
        .map_err(|e| format!("the lexicon: {e}"))?;
    let preds = Predicates::shipped().map_err(|e| e.to_string())?;
    let score = retrieval::score(&sets.profile, &sets.retrieval, &preds, Arc::new(lexicon))?;
    let secrets = secret_filter(&sets.extraction);
    let report = format!(
        "split        {split}\n{sets}data         {}\n{score}{secrets}\n",
        hashes.join("\ndata         ")
    );
    if gate && !score.passes() {
        return Err(format!("{report}a bar was missed"));
    }
    Ok(report)
}

/// How the secret filter does on the extraction rows.
fn secret_filter(rows: &[ExtractionRow]) -> String {
    let said = |r: &&ExtractionRow| looks_secret(&r.words.join(" "));
    let secret = rows.iter().filter(|r| r.category == "secret");
    let caught = secret.clone().filter(said).count();
    let wrong = rows
        .iter()
        .filter(|r| r.category != "secret")
        .filter(said)
        .count();
    format!(
        "secret filter caught {caught}/{}, refused {wrong} other rows",
        secret.count()
    )
}

/// How many rows are in each language, as the report prints them.
fn by_lang<'a>(langs: impl Iterator<Item = &'a str>) -> String {
    let (mut en, mut hi) = (0, 0);
    let mut total = 0;
    for lang in langs {
        total += 1;
        match lang {
            "en" => en += 1,
            _ => hi += 1,
        }
    }
    format!("{total} (en {en}, hi-Latn {hi})")
}

impl fmt::Display for Sets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let e = by_lang(self.extraction.iter().map(|r| r.lang.as_str()));
        let stored = self.extraction.iter().filter(|r| r.store).count();
        writeln!(f, "extraction   {e}, store {stored}")?;
        let r = by_lang(self.retrieval.iter().map(|r| r.lang.as_str()));
        let forbidden = self
            .retrieval
            .iter()
            .filter(|r| !r.forbidden.is_empty())
            .count();
        writeln!(f, "retrieval    {r}, forbidden {forbidden}")?;
        let p = by_lang(self.planning.iter().map(|r| r.lang.as_str()));
        let free = self.planning.iter().filter(|r| r.form == "free").count();
        let asks = self
            .planning
            .iter()
            .filter(|r| !r.expected_asks.is_empty())
            .count();
        writeln!(f, "planning     {p}, free {free}, asks {asks}")?;
        let active = self.profile.iter().filter(|r| r.status == "active").count();
        writeln!(f, "profile      {}, active {active}", self.profile.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTRACTION: &str = r#"{"id":"e1","utterance":"I live in Pune","words":["I","live","in","Pune"],"expected_line":"+|f|hc|4|","store":true,"category":"statement","kind":"f","predicate":"you.home_city","value":"Pune","subject":null,"lang":"en","template_id":"t","entity_ids":{},"split":"dev"}
{"id":"e2","utterance":"this time take the bus","words":["this","time","take","the","bus"],"expected_line":null,"store":false,"category":"temporary","kind":null,"predicate":null,"value":null,"subject":null,"lang":"en","template_id":"t","entity_ids":{},"split":"dev"}
"#;
    const RETRIEVAL: &str = r#"{"id":"r1","utterance":"where is home","words":["where","is","home"],"kind":"about_you","domain":"general","entity":null,"relevant":["p1"],"forbidden":["p2"],"lang":"hi-Latn","template_id":"t","entity_ids":{},"split":"dev"}
"#;
    const PLANNING: &str = r#"{"id":"g1","utterance":"plan my trip to Pune","words":["plan","my","trip","to","Pune"],"expected_line":">|t|5","form":"template","template":"trip_by_train","variant":"missing_fact","slots":{"destination":"5"},"said":{"destination":"Pune"},"memory":{},"expected_asks":["travel_date","origin"],"lang":"en","template_id":"t","entity_ids":{},"split":"dev"}
"#;
    const PROFILE: &str = r#"{"id":"p1","table":"memories","kind":"f","subject":null,"domain":"general","predicate":"you.home_city","text":"home city is Pune","status":"active","tainted":false,"sensitivity":"personal","lang":"en"}
{"id":"p2","table":"memories","kind":"f","subject":null,"domain":"general","predicate":"you.home_city","text":"home city is Agra","status":"superseded","tainted":false,"sensitivity":"personal","lang":"en"}
"#;

    #[test]
    fn rows_parse_into_their_fields() {
        let sets = parse_sets("dev", EXTRACTION, RETRIEVAL, PLANNING, PROFILE).unwrap();
        assert_eq!(sets.extraction.len(), 2);
        assert_eq!(
            sets.extraction[0].expected_line.as_deref(),
            Some("+|f|hc|4|")
        );
        assert_eq!(sets.extraction[1].expected_line, None);
        assert!(!sets.extraction[1].store);
        assert_eq!(sets.retrieval[0].forbidden, ["p2"]);
        assert_eq!(sets.planning[0].slots["destination"], "5");
        assert_eq!(sets.planning[0].expected_asks, ["travel_date", "origin"]);
        assert_eq!(sets.profile[1].status, "superseded");
    }

    #[test]
    fn a_row_of_another_split_is_refused_in_every_set() {
        let other = |text: &str| text.replace(r#""split":"dev""#, r#""split":"test""#);
        for (e, r, g) in [
            (
                other(EXTRACTION),
                RETRIEVAL.to_string(),
                PLANNING.to_string(),
            ),
            (
                EXTRACTION.to_string(),
                other(RETRIEVAL),
                PLANNING.to_string(),
            ),
            (
                EXTRACTION.to_string(),
                RETRIEVAL.to_string(),
                other(PLANNING),
            ),
        ] {
            let error = parse_sets("dev", &e, &r, &g, PROFILE).unwrap_err();
            assert!(error.contains("test"), "{error}");
        }
    }

    #[test]
    fn a_retrieval_row_must_name_rows_of_the_profile() {
        for id in ["p1", "p2"] {
            let dangling = RETRIEVAL.replace(id, "p9");
            let e = parse_sets("dev", EXTRACTION, &dangling, PLANNING, PROFILE).unwrap_err();
            assert!(e.contains("p9"), "{e}");
        }
    }

    #[test]
    fn a_stored_row_must_have_a_line_and_a_dropped_row_none() {
        let wrong = EXTRACTION.replace(r#""store":false"#, r#""store":true"#);
        assert!(parse_sets("dev", &wrong, RETRIEVAL, PLANNING, PROFILE).is_err());
    }

    #[test]
    fn a_broken_row_names_its_set_and_line() {
        let e = parse_sets("dev", "not json\n", RETRIEVAL, PLANNING, PROFILE).unwrap_err();
        assert!(e.contains("extraction") && e.contains("line 1"), "{e}");
    }

    /// Runs the real generator: the dev split loads, and its counts are the committed ones.
    #[test]
    fn the_generated_dev_split_loads_and_matches_the_lock() {
        let (sets, hashes) = load("dev").unwrap();
        assert_eq!(sets.extraction.len(), 100);
        assert_eq!(sets.retrieval.len(), 80);
        assert_eq!(sets.planning.len(), 40);
        assert!(sets.profile.len() >= 150);
        assert_eq!(hashes.len(), 4);
        for id in sets.retrieval.iter().flat_map(|r| &r.relevant) {
            let row = sets.profile.iter().find(|p| &p.id == id).unwrap();
            assert_eq!(row.status, "active");
            assert!(!row.tainted);
        }
        let report = sets.to_string();
        let caught = secret_filter(&sets.extraction);
        assert!(caught.contains("caught 6/6, refused 0"), "{caught}");
        assert!(
            report.contains("extraction   100 (en 50, hi-Latn 50)"),
            "{report}"
        );
    }

    #[test]
    fn the_report_counts_each_set_by_language_and_what_matters_to_its_metric() {
        let sets = parse_sets("dev", EXTRACTION, RETRIEVAL, PLANNING, PROFILE).unwrap();
        let text = sets.to_string();
        assert!(
            text.contains("extraction   2 (en 2, hi-Latn 0), store 1"),
            "{text}"
        );
        assert!(
            text.contains("retrieval    1 (en 0, hi-Latn 1), forbidden 1"),
            "{text}"
        );
        assert!(
            text.contains("planning     1 (en 1, hi-Latn 0), free 0, asks 1"),
            "{text}"
        );
        assert!(text.contains("profile      2, active 1"), "{text}");
    }

    #[test]
    fn usage_errors_and_the_split_guard_hold() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for bad in [
            &["personal"][..],
            &["personal", "--split"],
            &["personal", "--split", "dev", "--what"],
            &["personal", "--split", "dev", "--split", "dev"],
            &["eval", "--split", "dev"],
        ] {
            assert_eq!(run(&args(bad)), Err(USAGE.to_string()), "{bad:?}");
        }
        let e = run(&args(&["personal", "--split", "test"])).unwrap_err();
        assert!(e.contains("--gate"), "{e}");
    }
}
