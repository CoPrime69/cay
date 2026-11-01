//! Scores the retriever on the personal sets: the synthetic profile is sealed into a store in memory,
//! the index is built from the store, and each request is asked two ways. "Words only" is the fast
//! path before routing, with no domain; "with domain" is what a goal or a routed skill knows.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use cay_core::know::writer::{ImportMemory, Writer};
use cay_core::know::{
    EntityId, EntityKind, MemIndex, MemKind, MemStatus, RetrievalPath, RetrievalQuery, Retriever,
    Uid,
};
use cay_core::memory::{Memory, Sealer, percentile};
use cay_core::router::normalise::Lexicon;
use cay_platform::Crypto;
use cay_skill_api::predicates::{Cardinality, Predicates, Sensitivity};

use crate::personal::{ProfileRow, RetrievalRow};

/// The rows the index-build bar speaks of: 5,000 memories, 2,000 notes and 1,000 agenda items (est.).
const LARGE: (usize, usize, usize) = (5000, 2000, 1000);
const BUILD_RUNS: usize = 5;
const K: usize = 5;
/// The bars this report is judged against.
pub const RECALL_BAR: f64 = 0.85;
pub const BUILD_BAR_MS: f64 = 40.0;
pub const QUERY_BAR_MS: f64 = 5.0;
/// A fixed clock: the profile is written and read at this time.
const NOW: i64 = 1_800_000_000_000;

#[cfg(windows)]
fn crypto() -> Arc<dyn Crypto> {
    Arc::new(cay_platform_windows::WinCrypto)
}

#[cfg(not(windows))]
fn crypto() -> Arc<dyn Crypto> {
    Arc::new(cay_platform::fakes::FakeCrypto::default())
}

/// One recall figure: requests whose relevant row was in the top five.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Recall {
    pub found: usize,
    pub total: usize,
}

impl Recall {
    pub fn rate(self) -> f64 {
        self.found as f64 / self.total.max(1) as f64
    }
}

impl fmt::Display for Recall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3} ({}/{})", self.rate(), self.found, self.total)
    }
}

/// One way of asking, over a whole set.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModeScore {
    pub all: Recall,
    pub en: Recall,
    pub hi: Recall,
    /// Requests whose relevant row fits the fast path's token budget.
    pub fast_all: Recall,
    /// Rows a request must not reach that it reached, at the planning budget.
    pub forbidden_hits: usize,
}

/// The whole report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Score {
    pub words_only: ModeScore,
    pub with_domain: ModeScore,
    pub build_ms: f64,
    pub query_p95_ms: f64,
    pub real_crypto: bool,
}

impl Score {
    /// Whether every bar holds. The words-only figure is the harder of the two, and it is the one
    /// held to the bar.
    pub fn passes(&self) -> bool {
        self.words_only.en.rate() >= RECALL_BAR
            && self.words_only.hi.rate() >= RECALL_BAR
            && self.words_only.forbidden_hits == 0
            && self.with_domain.forbidden_hits == 0
            && self.build_ms <= BUILD_BAR_MS
            && self.query_p95_ms <= QUERY_BAR_MS
    }
}

impl fmt::Display for Score {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, m) in [
            ("words only", &self.words_only),
            ("with domain", &self.with_domain),
        ] {
            writeln!(
                f,
                "recall@{K} {name}: {} en {} hi-Latn {}",
                m.all, m.en, m.hi
            )?;
            writeln!(
                f,
                "  in the 40-token fast budget {}, forbidden rows reached {}",
                m.fast_all, m.forbidden_hits
            )?;
        }
        let (a, b, c) = LARGE;
        writeln!(
            f,
            "index build {:.1} ms for {} rows, request p95 {:.2} ms over them ({} seal)",
            self.build_ms,
            a + b + c,
            self.query_p95_ms,
            if self.real_crypto { "real" } else { "stand-in" },
        )
    }
}

fn status_of(row: &ProfileRow) -> (MemStatus, Option<i64>) {
    match row.status.as_str() {
        "pending" => (MemStatus::Pending, None),
        "superseded" => (MemStatus::Superseded, None),
        "retracted" => (MemStatus::Retracted, None),
        "expired" => (MemStatus::Active, Some(NOW - 1)),
        _ => (MemStatus::Active, None),
    }
}

fn sensitivity_of(row: &ProfileRow) -> Sensitivity {
    match row.sensitivity.as_str() {
        "sensitive" => Sensitivity::Sensitive,
        "personal" => Sensitivity::Personal,
        _ => Sensitivity::Normal,
    }
}

fn kind_of(row: &ProfileRow) -> MemKind {
    match row.kind.as_deref() {
        Some("p") => MemKind::Preference,
        Some("r") => MemKind::Relationship,
        Some("i") => MemKind::Instruction,
        Some("n") => MemKind::Note,
        _ => MemKind::Fact,
    }
}

/// Seals the profile into `mem`; which store row each profile id became.
fn seal_profile(
    writer: &mut Writer<'_>,
    profile: &[ProfileRow],
    preds: &Predicates,
) -> Result<HashMap<Uid, String>, String> {
    let e = |e: cay_core::know::KnowError| format!("sealing the profile: {e}");
    let mut entities: HashMap<&str, EntityId> = HashMap::new();
    for row in profile.iter().filter(|r| r.table == "entities") {
        let kind = EntityKind::Other;
        entities.insert(
            &row.text,
            writer.entity_from_your_words(kind, &row.text).map_err(e)?,
        );
    }
    let mut ids = HashMap::new();
    for row in profile {
        let subject = row
            .subject
            .as_deref()
            .and_then(|s| entities.get(s).copied());
        let uid = match row.table.as_str() {
            "entities" => continue,
            "outcome_notes" => {
                let links: Vec<EntityId> = subject.into_iter().collect();
                writer
                    .import_note(&row.text, row.tainted, &links)
                    .map_err(e)?
            }
            "agenda" => writer.import_agenda(&row.text, subject).map_err(e)?,
            _ => {
                let (status, valid_to) = status_of(row);
                let many = row
                    .predicate
                    .as_deref()
                    .and_then(|p| preds.get(p))
                    .is_none_or(|p| p.cardinality == Cardinality::Many);
                writer
                    .import_memory(&ImportMemory {
                        kind: kind_of(row),
                        subject,
                        domain: &row.domain,
                        predicate: row.predicate.as_deref(),
                        sensitivity: sensitivity_of(row),
                        many,
                        text: &row.text,
                        status,
                        tainted: row.tainted,
                        valid_to,
                    })
                    .map_err(e)?
            }
        };
        ids.insert(uid, row.id.clone());
    }
    Ok(ids)
}

fn score_mode(
    index: &MemIndex,
    ids: &HashMap<Uid, String>,
    requests: &[RetrievalRow],
    use_domain: bool,
) -> ModeScore {
    let mut m = ModeScore::default();
    let tick = |r: &mut Recall, hit: bool| {
        r.total += 1;
        r.found += usize::from(hit);
    };
    for row in requests {
        let ask = |path: RetrievalPath| {
            let q = RetrievalQuery {
                words: &row.words,
                entities: &[],
                domain: use_domain.then_some(row.domain.as_str()),
                path,
                now: NOW,
            };
            let block = index.context(&q, path.budget_tokens());
            block
                .lines
                .iter()
                .filter_map(|l| ids.get(&l.uid).cloned())
                .collect::<Vec<String>>()
        };
        let lines = ask(RetrievalPath::Planning);
        let hit = lines.iter().take(K).any(|id| row.relevant.contains(id));
        tick(&mut m.all, hit);
        tick(
            if row.lang == "en" {
                &mut m.en
            } else {
                &mut m.hi
            },
            hit,
        );
        let fast = ask(RetrievalPath::Fast);
        tick(
            &mut m.fast_all,
            fast.iter().any(|id| row.relevant.contains(id)),
        );
        m.forbidden_hits += lines.iter().filter(|id| row.forbidden.contains(id)).count();
    }
    m
}

/// A store of the bar's size, made by repeating the profile's texts.
fn large_store(
    sealer: &Sealer,
    preds: &Predicates,
    lex: &Lexicon,
    texts: &[&ProfileRow],
) -> Result<Memory, String> {
    let e = |e: cay_core::know::KnowError| format!("filling the large store: {e}");
    let mem = Memory::open_in_memory().map_err(|e| e.to_string())?;
    let mut w = Writer {
        mem: &mem,
        sealer,
        preds,
        lexicon: lex,
        now: NOW,
    };
    let (memories, notes, agenda) = LARGE;
    let many = |i: usize| texts[i % texts.len()];
    // One transaction would hide the seal in the fill time; the fill is not what is measured.
    for i in 0..memories {
        let row = many(i);
        let text = format!("{} {i}", row.text);
        w.import_memory(&ImportMemory {
            kind: MemKind::Fact,
            subject: None,
            domain: &row.domain,
            predicate: row.predicate.as_deref(),
            sensitivity: sensitivity_of(row),
            many: true,
            text: &text,
            status: MemStatus::Active,
            tainted: false,
            valid_to: None,
        })
        .map_err(e)?;
    }
    for i in 0..notes {
        w.import_note(&format!("{} {i}", many(i).text), false, &[])
            .map_err(e)?;
    }
    for i in 0..agenda {
        w.import_agenda(&format!("{} {i}", many(i).text), None)
            .map_err(e)?;
    }
    Ok(mem)
}

/// Runs the whole score.
pub fn score(
    profile: &[ProfileRow],
    requests: &[RetrievalRow],
    preds: &Predicates,
    lexicon: Arc<Lexicon>,
) -> Result<Score, String> {
    let sealer = Sealer::session_only(crypto());
    let mem = Memory::open_in_memory().map_err(|e| e.to_string())?;
    let ids = {
        let mut w = Writer {
            mem: &mem,
            sealer: &sealer,
            preds,
            lexicon: &lexicon,
            now: NOW,
        };
        seal_profile(&mut w, profile, preds)?
    };
    let build = |mem: &Memory| {
        MemIndex::build(mem, &sealer, preds, lexicon.clone(), None)
            .map_err(|e| format!("building the index: {e}"))?
            .ok_or_else(|| "the build gave up".to_string())
    };
    let index = build(&mem)?;
    let words_only = score_mode(&index, &ids, requests, false);
    let with_domain = score_mode(&index, &ids, requests, true);

    let texts: Vec<&ProfileRow> = profile
        .iter()
        .filter(|r| r.table == "memories" && r.status == "active" && !r.tainted)
        .collect();
    let large = large_store(&sealer, preds, &lexicon, &texts)?;
    let mut builds = Vec::new();
    let mut last = None;
    for _ in 0..BUILD_RUNS {
        let start = Instant::now();
        last = Some(build(&large)?);
        builds.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    builds.sort_by(f64::total_cmp);
    let last = last.ok_or("no build ran")?;
    let mut times = Vec::with_capacity(requests.len());
    for row in requests {
        let q = RetrievalQuery {
            words: &row.words,
            entities: &[],
            domain: None,
            path: RetrievalPath::Fast,
            now: NOW,
        };
        let start = Instant::now();
        let _ = last.context(&q, RetrievalPath::Fast.budget_tokens());
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    Ok(Score {
        words_only,
        with_domain,
        build_ms: builds[BUILD_RUNS / 2],
        query_p95_ms: percentile(&times, 95).unwrap_or(f64::INFINITY),
        real_crypto: cfg!(windows),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        id: &str,
        table: &str,
        subject: Option<&str>,
        predicate: Option<&str>,
        text: &str,
        status: &str,
        tainted: bool,
    ) -> ProfileRow {
        ProfileRow {
            id: id.into(),
            table: table.into(),
            kind: Some("f".into()),
            subject: subject.map(str::to_owned),
            domain: "general".into(),
            predicate: predicate.map(str::to_owned),
            text: text.into(),
            status: status.into(),
            tainted,
            sensitivity: "normal".into(),
            lang: "en".into(),
        }
    }

    fn ask(id: &str, words: &str, relevant: &str, forbidden: &[&str], lang: &str) -> RetrievalRow {
        RetrievalRow {
            id: id.into(),
            words: words.split(' ').map(str::to_owned).collect(),
            kind: "x".into(),
            domain: "general".into(),
            entity: None,
            relevant: vec![relevant.into()],
            forbidden: forbidden.iter().map(|s| s.to_string()).collect(),
            lang: lang.into(),
            split: "dev".into(),
        }
    }

    #[test]
    fn the_score_counts_hits_misses_and_languages_apart() {
        let profile = [
            row(
                "p1",
                "memories",
                None,
                Some("you.home_city"),
                "ghar Pune mein hai",
                "active",
                false,
            ),
            row(
                "p2",
                "memories",
                None,
                Some("you.home_city"),
                "home city is Agra",
                "superseded",
                false,
            ),
            row(
                "p3",
                "entities",
                Some("Manan"),
                None,
                "Manan",
                "active",
                false,
            ),
            row(
                "p4",
                "memories",
                Some("Manan"),
                Some("person.employer"),
                "Manan works at Acme",
                "active",
                false,
            ),
            row(
                "p5",
                "agenda",
                Some("gas"),
                None,
                "pay the gas bill",
                "active",
                false,
            ),
            row(
                "p6",
                "outcome_notes",
                None,
                None,
                "submitted the survey",
                "active",
                false,
            ),
        ];
        let requests = [
            ask("r1", "main kahan rehta hoon", "p1", &["p2"], "hi-Latn"),
            ask("r2", "where does Manan work", "p4", &[], "en"),
            ask("r3", "when is my gas bill due", "p5", &[], "en"),
            ask("r4", "zzz qqq", "p6", &[], "en"),
        ];
        let lex = Arc::new(Lexicon::default());
        let preds = Predicates::shipped().unwrap();
        let sealer = Sealer::session_only(crypto());
        let mem = Memory::open_in_memory().unwrap();
        let mut w = Writer {
            mem: &mem,
            sealer: &sealer,
            preds: &preds,
            lexicon: &lex,
            now: NOW,
        };
        let ids = seal_profile(&mut w, &profile, &preds).unwrap();
        let index = MemIndex::build(&mem, &sealer, &preds, lex.clone(), None)
            .unwrap()
            .unwrap();
        let m = score_mode(&index, &ids, &requests, false);
        assert_eq!(m.all, Recall { found: 3, total: 4 });
        assert_eq!(m.hi, Recall { found: 1, total: 1 });
        assert_eq!(m.en, Recall { found: 2, total: 3 });
        assert_eq!(m.forbidden_hits, 0);
    }

    #[test]
    fn the_bars_are_what_passes() {
        let good = Recall {
            found: 85,
            total: 100,
        };
        let mode = ModeScore {
            all: good,
            en: good,
            hi: good,
            fast_all: good,
            forbidden_hits: 0,
        };
        let s = Score {
            words_only: mode,
            with_domain: mode,
            build_ms: 40.0,
            query_p95_ms: 5.0,
            real_crypto: true,
        };
        assert!(s.passes());
        let low = Recall {
            found: 84,
            total: 100,
        };
        assert!(
            !Score {
                words_only: ModeScore { hi: low, ..mode },
                ..s
            }
            .passes()
        );
        assert!(
            !Score {
                words_only: ModeScore {
                    forbidden_hits: 1,
                    ..mode
                },
                ..s
            }
            .passes()
        );
        assert!(
            !Score {
                build_ms: 41.0,
                ..s
            }
            .passes()
        );
        assert!(
            !Score {
                query_p95_ms: 5.1,
                ..s
            }
            .passes()
        );
    }
}
