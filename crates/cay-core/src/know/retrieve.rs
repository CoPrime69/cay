//! Retrieval: an in-memory index over the opened memories, notes, entities and open agenda items,
//! built at key-down and dropped at Dormant. No SQL query can filter by a sealed field, so all of it
//! happens here: structured matches first, then BM25 over the words with the romanisation lexicon,
//! then rank and cut to the path's budget. Tainted rows can be found for a card, and never enter a
//! prompt.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use cay_skill_api::ids::AliasId;
use cay_skill_api::predicates::{Predicates, label_of};

use super::{EntityId, KnowError, MemKind, Meta, Uid};
use crate::memory::seal::wipe_string;
use crate::memory::{Column, Memory, Reading, RowKey, Sealer, Table};
use crate::router::alias::{Alias, Aliases, Snap};
use crate::router::normalise::{Lexicon, normalise};

/// The kind the entity names go under in the name matcher.
const ENTITY: &str = "entity";
/// Names of up to this many words are looked for in a request.
const MAX_NAME_WORDS: usize = 3;
/// BM25's usual constants.
const K1: f32 = 1.2;
const B: f32 = 0.75;
/// How many lexical hits become candidates.
const LEXICAL_TOP: usize = 20;
/// Rank weights (est.).
const W_STRUCTURAL: f32 = 3.0;
const W_LEXICAL: f32 = 1.0;
const W_RECENCY: f32 = 0.5;
const W_USES: f32 = 0.5;
const RECENCY_MS: f32 = 90.0 * 24.0 * 60.0 * 60.0 * 1000.0;
/// A rough count for prompt budgets: one token per four characters of a line, plus its break.
const CHARS_PER_TOKEN: usize = 4;
/// How often the build looks at its deadline.
const DEADLINE_EVERY: usize = 64;

/// Which call the lines are for, and so how many tokens they may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetrievalPath {
    Fast,
    Planning,
}

impl RetrievalPath {
    pub fn budget_tokens(self) -> u16 {
        match self {
            RetrievalPath::Fast => 40,
            RetrievalPath::Planning => 600,
        }
    }
}

/// A request. `domain` is known once a route line's skill or a goal template names it.
#[derive(Clone, Copy)]
pub struct RetrievalQuery<'a> {
    pub words: &'a [String],
    pub entities: &'a [EntityId],
    pub domain: Option<&'a str>,
    pub path: RetrievalPath,
    /// Unix milliseconds.
    pub now: i64,
}

impl fmt::Debug for RetrievalQuery<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetrievalQuery")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// One line for a prompt, such as `m1 home city: Jodhpur`. Its `Debug` hides the text.
#[derive(Clone)]
pub struct MemLine {
    pub uid: Uid,
    pub text: String,
    /// Confirmed from untrusted text: never accept it as a recipient or an account.
    pub from_untrusted: bool,
}

impl Drop for MemLine {
    fn drop(&mut self) {
        wipe_string(std::mem::take(&mut self.text));
    }
}

impl fmt::Debug for MemLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemLine")
            .field("uid", &self.uid)
            .field("from_untrusted", &self.from_untrusted)
            .finish_non_exhaustive()
    }
}

/// The lines for one call; never a pending, tainted, superseded or expired row.
#[derive(Debug, Clone, Default)]
pub struct ContextBlock {
    pub lines: Vec<MemLine>,
    pub tokens: u16,
}

/// Finds what to tell a model.
pub trait Retriever {
    fn context(&self, q: &RetrievalQuery<'_>, budget_tokens: u16) -> ContextBlock;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    Memory,
    Note,
    Agenda,
}

struct IndexRow {
    uid: Uid,
    table: RowKind,
    subjects: Vec<EntityId>,
    kind: Option<MemKind>,
    domain: String,
    sensitive: bool,
    valid_to: Option<i64>,
    tainted: bool,
    from_untrusted: bool,
    uses: u32,
    last_used: i64,
    text: String,
}

/// The decrypted index. Dropping it overwrites what it holds.
pub struct MemIndex {
    rows: Vec<IndexRow>,
    postings: HashMap<String, Vec<(u32, u16)>>,
    lengths: Vec<u32>,
    average_length: f32,
    names: Aliases,
    entity_names: HashMap<EntityId, String>,
    lexicon: Arc<Lexicon>,
}

impl fmt::Debug for MemIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MemIndex({} rows)", self.rows.len())
    }
}

fn wipe_rows(rows: &mut Vec<IndexRow>, postings: &mut HashMap<String, Vec<(u32, u16)>>) {
    for row in rows.drain(..) {
        wipe_string(row.text);
        wipe_string(row.domain);
    }
    for (term, _) in postings.drain() {
        wipe_string(term);
    }
}

impl Drop for MemIndex {
    fn drop(&mut self) {
        wipe_rows(&mut self.rows, &mut self.postings);
        for (_, name) in self.entity_names.drain() {
            wipe_string(name);
        }
    }
}

fn uid_of(bytes: Vec<u8>) -> Option<Uid> {
    bytes.try_into().ok().map(Uid)
}

/// What a row's predicate adds to its words: the label, the domain and the vocabulary's terms.
fn predicate_terms(preds: &Predicates, lexicon: &Lexicon) -> HashMap<String, Vec<String>> {
    preds
        .iter()
        .map(|p| {
            let mut text = format!("{} {}", label_of(&p.id), p.domain);
            for term in &p.terms {
                text.push(' ');
                text.push_str(term);
            }
            (p.id.clone(), normalise(&text, lexicon))
        })
        .collect()
}

/// One more of a word in row `index`, which is the last row its list can have.
fn count_word(posts: &mut Vec<(u32, u16)>, index: u32) {
    match posts.last_mut() {
        Some((row, count)) if *row == index => *count = count.saturating_add(1),
        _ => posts.push((index, 1)),
    }
}

struct Builder<'a> {
    sealer: &'a Sealer,
    lexicon: &'a Lexicon,
    terms: HashMap<String, Vec<String>>,
    rows: Vec<IndexRow>,
    postings: HashMap<String, Vec<(u32, u16)>>,
    lengths: Vec<u32>,
    deadline: Option<Instant>,
}

/// A build that gives up holds as much opened text as one that finishes.
impl Drop for Builder<'_> {
    fn drop(&mut self) {
        wipe_rows(&mut self.rows, &mut self.postings);
    }
}

impl Builder<'_> {
    fn late(&self) -> bool {
        self.rows.len().is_multiple_of(DEADLINE_EVERY)
            && self.deadline.is_some_and(|d| Instant::now() >= d)
    }

    fn push(&mut self, row: IndexRow, predicate: Option<&str>) {
        let index = self.rows.len() as u32;
        let mut words = normalise(&row.text, self.lexicon);
        let extra = predicate.and_then(|p| self.terms.get(p));
        self.lengths
            .push((words.len() + extra.map_or(0, Vec::len)) as u32);
        for word in words.drain(..) {
            match self.postings.get_mut(&word) {
                Some(posts) => {
                    count_word(posts, index);
                    wipe_string(word);
                }
                None => {
                    self.postings.insert(word, vec![(index, 1)]);
                }
            }
        }
        for term in extra.into_iter().flatten() {
            match self.postings.get_mut(term) {
                Some(posts) => count_word(posts, index),
                None => {
                    self.postings.insert(term.clone(), vec![(index, 1)]);
                }
            }
        }
        self.rows.push(row);
    }
}

impl MemIndex {
    /// Builds the index from the store's active rows. A row that will not open is left out and
    /// counted by the sealer. `Ok(None)` when `deadline` passed first: that command goes on with
    /// keyed facts and aliases only.
    pub fn build(
        mem: &Memory,
        sealer: &Sealer,
        preds: &Predicates,
        lexicon: Arc<Lexicon>,
        deadline: Option<Instant>,
    ) -> Result<Option<MemIndex>, KnowError> {
        if !sealer.is_unlocked() {
            return Err(KnowError::Sealed);
        }
        let mut b = Builder {
            sealer,
            lexicon: &lexicon,
            terms: predicate_terms(preds, &lexicon),
            rows: Vec::new(),
            postings: HashMap::new(),
            lengths: Vec::new(),
            deadline,
        };
        if !(add_memories(mem, &mut b)? && add_notes(mem, &mut b)? && add_agenda(mem, &mut b)?) {
            return Ok(None);
        }
        let (names, entity_names) = name_table(mem, sealer, &lexicon)?;
        let rows = std::mem::take(&mut b.rows);
        let postings = std::mem::take(&mut b.postings);
        let lengths = std::mem::take(&mut b.lengths);
        drop(b);
        let average_length =
            lengths.iter().map(|&n| n as f32).sum::<f32>() / lengths.len().max(1) as f32;
        Ok(Some(MemIndex {
            rows,
            postings,
            lengths,
            average_length,
            names,
            entity_names,
            lexicon,
        }))
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn lexical(&self, words: &[String]) -> HashMap<u32, f32> {
        let mut scores: HashMap<u32, f32> = HashMap::new();
        let n = self.rows.len() as f32;
        let mut seen = HashSet::new();
        for word in words {
            if !seen.insert(word) {
                continue;
            }
            let Some(posts) = self.postings.get(word) else {
                continue;
            };
            let df = posts.len() as f32;
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            for &(row, tf) in posts {
                let tf = f32::from(tf);
                let norm = 1.0 - B + B * self.lengths[row as usize] as f32 / self.average_length;
                *scores.entry(row).or_default() += idf * tf * (K1 + 1.0) / (tf + K1 * norm);
            }
        }
        scores
    }

    /// Entities named in the words, by whole name or fuzzily as L0 matches.
    fn named(&self, words: &[String]) -> HashSet<EntityId> {
        let mut out = HashSet::new();
        for size in 1..=MAX_NAME_WORDS {
            for window in words.windows(size) {
                let refs: Vec<&str> = window.iter().map(String::as_str).collect();
                match self.names.snap(&refs, ENTITY) {
                    Snap::One(id, _) => {
                        out.insert(EntityId(id.0));
                    }
                    Snap::Several(ids) => {
                        out.extend(ids.iter().map(|(id, _)| EntityId(id.0)));
                    }
                    Snap::None => {}
                }
            }
        }
        out
    }

    /// Rows for a prompt, best first, with every filter applied.
    fn ranked(&self, q: &RetrievalQuery<'_>) -> Vec<usize> {
        let words = normalise(&q.words.join(" "), &self.lexicon);
        let lexical = self.lexical(&words);
        let mut hits: Vec<(u32, f32)> = lexical.iter().map(|(&r, &s)| (r, s)).collect();
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let top = hits.first().map_or(1.0, |h| h.1).max(f32::EPSILON);
        // With no domain from a route or a goal, the request's best lexical hit says what was asked.
        let domain = q.domain.or_else(|| {
            hits.first()
                .map(|h| self.rows[h.0 as usize].domain.as_str())
        });
        let mut named = self.named(&words);
        named.extend(q.entities.iter().copied());
        let lexical_top: HashSet<u32> = hits.iter().take(LEXICAL_TOP).map(|h| h.0).collect();

        let mut scored: Vec<(usize, f32)> = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let about_named = row.subjects.iter().any(|s| named.contains(s));
            let in_domain = row.table == RowKind::Memory
                && row.subjects.is_empty()
                && q.domain.is_some_and(|d| d == row.domain);
            let instruction = row.kind == Some(MemKind::Instruction);
            let structural = about_named || in_domain || instruction;
            if !structural && !lexical_top.contains(&(i as u32)) {
                continue;
            }
            if row.tainted
                || row.valid_to.is_some_and(|t| t <= q.now)
                || (row.sensitive && domain != Some(row.domain.as_str()))
            {
                continue;
            }
            let age = (q.now - row.last_used).max(0) as f32;
            let score = W_STRUCTURAL * f32::from(u8::from(structural))
                + W_LEXICAL * lexical.get(&(i as u32)).map_or(0.0, |s| s / top)
                + W_RECENCY * (-age / RECENCY_MS).exp()
                + W_USES * (1.0 + row.uses as f32).ln();
            scored.push((i, score));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        scored.into_iter().map(|(i, _)| i).collect()
    }

    /// Notes and agenda items the request points at, tainted ones included: found to open on a card,
    /// never for a prompt.
    pub fn for_card(&self, q: &RetrievalQuery<'_>) -> Vec<Uid> {
        let words = normalise(&q.words.join(" "), &self.lexicon);
        let named = self.named(&words);
        let mut hits: Vec<(u32, f32)> = self.lexical(&words).into_iter().collect();
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let by_name = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.subjects.iter().any(|s| named.contains(s)))
            .map(|(i, _)| i as u32);
        let mut seen = HashSet::new();
        by_name
            .chain(hits.into_iter().map(|h| h.0))
            .filter(|&i| seen.insert(i))
            .map(|i| &self.rows[i as usize])
            .filter(|r| r.table != RowKind::Memory)
            .map(|r| r.uid)
            .collect()
    }
}

impl Retriever for MemIndex {
    fn context(&self, q: &RetrievalQuery<'_>, budget_tokens: u16) -> ContextBlock {
        let mut block = ContextBlock::default();
        for i in self.ranked(q) {
            let row = &self.rows[i];
            let name = row
                .subjects
                .iter()
                .filter_map(|s| self.entity_names.get(s))
                .find(|n| !row.text.contains(n.as_str()));
            let k = block.lines.len() + 1;
            let text = match name {
                Some(name) => format!("m{k} {name} {}", row.text),
                None => format!("m{k} {}", row.text),
            };
            let cost = text.chars().count().div_ceil(CHARS_PER_TOKEN) as u16 + 1;
            if block.tokens + cost > budget_tokens {
                break;
            }
            block.tokens += cost;
            block.lines.push(MemLine {
                uid: row.uid,
                text,
                from_untrusted: row.from_untrusted,
            });
        }
        block
    }
}

fn add_memories(mem: &Memory, b: &mut Builder<'_>) -> Result<bool, KnowError> {
    let mut stmt = mem.conn.prepare(
        "SELECT uid, subject_id, meta_enc, text_enc, tainted, uses, last_used, updated FROM memories
         WHERE status = 'active'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if b.late() {
            return Ok(false);
        }
        let Some(uid) = uid_of(r.get(0)?) else {
            continue;
        };
        let key = RowKey::Uid(&uid.0);
        let meta = b.sealer.open(
            Table::Memories,
            Column::Meta,
            key,
            r.get_ref(2)?.as_blob().unwrap_or_default(),
        );
        let Some(mut meta_bytes) = meta else {
            continue;
        };
        let parsed: Option<Meta> = serde_json::from_slice(&meta_bytes).ok();
        cay_platform::wipe(&mut meta_bytes);
        let Some(meta) = parsed else {
            continue;
        };
        let sealed = r.get_ref(3)?.as_blob().unwrap_or_default();
        let Reading::Value(text) = b.sealer.read(Table::Memories, Column::Text, key, sealed) else {
            continue;
        };
        let subject: Option<i64> = r.get(1)?;
        let last_used: Option<i64> = r.get(6)?;
        let row = IndexRow {
            uid,
            table: RowKind::Memory,
            subjects: subject.map(EntityId).into_iter().collect(),
            kind: Some(meta.kind),
            domain: meta.domain,
            sensitive: meta.sensitive,
            valid_to: meta.valid_to,
            tainted: r.get(4)?,
            from_untrusted: meta.from_untrusted,
            uses: r.get(5)?,
            last_used: last_used.unwrap_or(r.get(7)?),
            text: text.to_string(),
        };
        b.push(row, meta.predicate.as_deref());
    }
    Ok(true)
}

fn add_notes(mem: &Memory, b: &mut Builder<'_>) -> Result<bool, KnowError> {
    let mut stmt = mem
        .conn
        .prepare("SELECT uid, text_enc, tainted, entity_ids, created FROM outcome_notes")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if b.late() {
            return Ok(false);
        }
        let Some(uid) = uid_of(r.get(0)?) else {
            continue;
        };
        let sealed = r.get_ref(1)?.as_blob().unwrap_or_default();
        let Reading::Value(text) = b.sealer.read(
            Table::OutcomeNotes,
            Column::Text,
            RowKey::Uid(&uid.0),
            sealed,
        ) else {
            continue;
        };
        let ids: String = r.get(3)?;
        let ids: Vec<i64> = serde_json::from_str(&ids).unwrap_or_default();
        let row = IndexRow {
            uid,
            table: RowKind::Note,
            subjects: ids.into_iter().map(EntityId).collect(),
            kind: None,
            domain: String::new(),
            sensitive: false,
            valid_to: None,
            tainted: r.get(2)?,
            from_untrusted: false,
            uses: 0,
            last_used: r.get(4)?,
            text: text.to_string(),
        };
        b.push(row, None);
    }
    Ok(true)
}

fn add_agenda(mem: &Memory, b: &mut Builder<'_>) -> Result<bool, KnowError> {
    let mut stmt = mem.conn.prepare(
        "SELECT uid, title_enc, tainted, entity_id, updated FROM agenda WHERE status = 'open'",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if b.late() {
            return Ok(false);
        }
        let Some(uid) = uid_of(r.get(0)?) else {
            continue;
        };
        let sealed = r.get_ref(1)?.as_blob().unwrap_or_default();
        let Reading::Value(text) =
            b.sealer
                .read(Table::Agenda, Column::Title, RowKey::Uid(&uid.0), sealed)
        else {
            continue;
        };
        let entity: Option<i64> = r.get(3)?;
        let row = IndexRow {
            uid,
            table: RowKind::Agenda,
            subjects: entity.map(EntityId).into_iter().collect(),
            kind: None,
            domain: String::new(),
            sensitive: false,
            valid_to: None,
            tainted: r.get(2)?,
            from_untrusted: false,
            uses: 0,
            last_used: r.get(4)?,
            text: text.to_string(),
        };
        b.push(row, None);
    }
    Ok(true)
}

/// Entity names and the aliases that point at an entity, as a name table whose ids are entity ids.
fn name_table(
    mem: &Memory,
    sealer: &Sealer,
    lexicon: &Lexicon,
) -> Result<(Aliases, HashMap<EntityId, String>), KnowError> {
    let mut rows = Vec::new();
    let mut names = HashMap::new();
    let mut add = |id: i64, spoken: String| {
        rows.push(Alias {
            id: AliasId(id),
            kind: ENTITY.to_string(),
            display: spoken.clone(),
            spoken,
            negative: false,
        });
    };
    let mut stmt = mem.conn.prepare("SELECT id, uid, name_enc FROM entities")?;
    let mut q = stmt.query([])?;
    while let Some(r) = q.next()? {
        let id: i64 = r.get(0)?;
        let Some(uid) = uid_of(r.get(1)?) else {
            continue;
        };
        let sealed = r.get_ref(2)?.as_blob().unwrap_or_default();
        if let Reading::Value(name) =
            sealer.read(Table::Entities, Column::Name, RowKey::Uid(&uid.0), sealed)
        {
            names.insert(EntityId(id), name.to_string());
            add(id, name.to_string());
        }
    }
    let mut stmt = mem.conn.prepare(
        "SELECT id, entity_id, spoken_enc FROM aliases WHERE entity_id IS NOT NULL AND negative = 0",
    )?;
    let mut q = stmt.query([])?;
    while let Some(r) = q.next()? {
        let id: i64 = r.get(0)?;
        let sealed = r.get_ref(2)?.as_blob().unwrap_or_default();
        if let Reading::Value(spoken) =
            sealer.read(Table::Aliases, Column::Spoken, RowKey::Rowid(id), sealed)
        {
            add(r.get(1)?, spoken.to_string());
        }
    }
    Ok((Aliases::new(rows, lexicon), names))
}

#[cfg(test)]
mod tests {
    use cay_skill_api::args::ArgValue;
    use cay_skill_api::predicates::Sensitivity;
    use proptest::prelude::*;

    use super::*;
    use crate::know::writer::{ImportMemory, MemoryWriter, Writer};
    use crate::know::{Candidate, EntityKind, MemSource, MemStatus, WriteDecision};
    use crate::memory::known_fixtures::sealer;
    use crate::memory::{LearnMode, Sealer};

    const NOW: i64 = 1_000_000;

    struct T {
        mem: Memory,
        sealer: Sealer,
        preds: Predicates,
        lex: Arc<Lexicon>,
    }

    fn t() -> T {
        T {
            mem: Memory::open_in_memory().unwrap(),
            sealer: sealer(),
            preds: Predicates::shipped().unwrap(),
            lex: Arc::new(Lexicon::parse("kyaa\tkya\n").unwrap()),
        }
    }

    impl T {
        fn w(&self) -> Writer<'_> {
            Writer {
                mem: &self.mem,
                sealer: &self.sealer,
                preds: &self.preds,
                lexicon: &self.lex,
                now: NOW,
            }
        }
        fn index(&self) -> MemIndex {
            MemIndex::build(&self.mem, &self.sealer, &self.preds, self.lex.clone(), None)
                .unwrap()
                .unwrap()
        }
        fn told(&self, predicate: &str, value: ArgValue, subject: Option<EntityId>) -> Uid {
            let c = Candidate {
                kind: MemKind::Fact,
                subject,
                predicate: Some(predicate.into()),
                value: Some(value),
                text: "said".into(),
                source: MemSource::Told,
                tainted: false,
                origin: None,
                explicit: false,
                this_task_only: false,
                valid_to: None,
            };
            match self.w().propose(c, LearnMode::Learn).unwrap() {
                WriteDecision::Stored(u) => u,
                other => panic!("{other:?}"),
            }
        }
    }

    fn ask(index: &MemIndex, text: &str, domain: Option<&str>) -> Vec<Uid> {
        let words: Vec<String> = text.split(' ').map(str::to_owned).collect();
        let q = RetrievalQuery {
            words: &words,
            entities: &[],
            domain,
            path: RetrievalPath::Planning,
            now: NOW,
        };
        index.context(&q, 600).lines.iter().map(|l| l.uid).collect()
    }

    fn raw(t: &T, text: &str, status: MemStatus, tainted: bool, valid_to: Option<i64>) -> Uid {
        t.w()
            .import_memory(&ImportMemory {
                kind: MemKind::Note,
                subject: None,
                domain: "general",
                predicate: None,
                sensitivity: Sensitivity::Normal,
                many: true,
                text,
                status,
                tainted,
                valid_to,
            })
            .unwrap()
    }

    #[test]
    fn words_find_a_statement_through_its_vocabulary_in_either_language() {
        let t = t();
        let u = t.told("food.diet", ArgValue::Enum("vegan".into()), None);
        let other = t.told("travel.seat", ArgValue::Enum("aisle".into()), None);
        let index = t.index();
        for text in [
            "what food do I eat",
            "main kya khana khata hu",
            "main kyaa khana khata hu",
        ] {
            assert_eq!(ask(&index, text, None).first(), Some(&u), "{text}");
        }
        assert!(!ask(&index, "what food do I eat", None).contains(&other));
    }

    #[test]
    fn a_named_entitys_rows_come_first_even_misspelt() {
        let t = t();
        let manan = t
            .w()
            .entity_from_your_words(EntityKind::Person, "Manan")
            .unwrap();
        let other = t
            .w()
            .entity_from_your_words(EntityKind::Person, "Vikram")
            .unwrap();
        let m = t.told(
            "person.employer",
            ArgValue::Text("Acme".into()),
            Some(manan),
        );
        let v = t.told(
            "person.employer",
            ArgValue::Text("Globex".into()),
            Some(other),
        );
        let index = t.index();
        for text in ["where does Manan work", "Mannan kahan kaam karta hai"] {
            let got = ask(&index, text, None);
            assert_eq!(got.first(), Some(&m), "{text}");
            let line_before_other = got.iter().position(|u| *u == v).is_none_or(|p| p > 0);
            assert!(line_before_other);
        }
    }

    #[test]
    fn a_line_says_who_it_is_about() {
        let t = t();
        let manan = t
            .w()
            .entity_from_your_words(EntityKind::Person, "Manan")
            .unwrap();
        t.told(
            "person.employer",
            ArgValue::Text("Acme".into()),
            Some(manan),
        );
        let words = vec!["Manan".to_string()];
        let q = RetrievalQuery {
            words: &words,
            entities: &[],
            domain: None,
            path: RetrievalPath::Fast,
            now: NOW,
        };
        let block = t.index().context(&q, 40);
        assert_eq!(block.lines[0].text, "m1 Manan employer: Acme");
        assert_eq!(block.tokens, 7);
    }

    #[test]
    fn a_domain_brings_its_about_you_rows_with_no_words_in_common() {
        let t = t();
        let u = t.told("travel.train_class", ArgValue::Enum("3A".into()), None);
        let index = t.index();
        assert!(ask(&index, "zzz", None).is_empty());
        assert_eq!(ask(&index, "zzz", Some("travel")), [u]);
    }

    #[test]
    fn an_instruction_always_comes_along() {
        let t = t();
        let c = Candidate {
            kind: MemKind::Instruction,
            subject: None,
            predicate: Some("general.instruction".into()),
            value: Some(ArgValue::Text("reply in Hinglish".into())),
            text: "from now on reply in Hinglish".into(),
            source: MemSource::Told,
            tainted: false,
            origin: None,
            explicit: false,
            this_task_only: false,
            valid_to: None,
        };
        let WriteDecision::Stored(u) = t.w().propose(c, LearnMode::Learn).unwrap() else {
            panic!("should store");
        };
        assert_eq!(ask(&t.index(), "zzz", None), [u]);
    }

    #[test]
    fn pending_superseded_retracted_tainted_and_expired_rows_never_reach_a_prompt() {
        let t = t();
        let good = raw(&t, "marker active", MemStatus::Active, false, None);
        raw(&t, "marker pending", MemStatus::Pending, false, None);
        raw(&t, "marker old", MemStatus::Superseded, false, None);
        raw(&t, "marker gone", MemStatus::Retracted, false, None);
        raw(&t, "marker poison", MemStatus::Active, true, None);
        raw(&t, "marker expired", MemStatus::Active, false, Some(NOW));
        assert_eq!(ask(&t.index(), "marker", None), [good]);
    }

    #[test]
    fn a_tainted_note_opens_on_a_card_and_never_enters_a_prompt() {
        let t = t();
        let links = crate::know::NoteLinks::default();
        let pnr = crate::know::NoteField {
            name: "pnr",
            value: "1234567890",
            source: crate::know::FieldSource::Page {
                pattern: crate::know::FieldPattern::Digits(10),
                card_confirmed: true,
            },
        };
        let WriteDecision::Stored(n) = t.w().add_note("booked PNR {pnr}", &[pnr], &links).unwrap()
        else {
            panic!("should store");
        };
        let index = t.index();
        assert!(ask(&index, "booked", None).is_empty());
        let words = vec!["booked".to_string()];
        let q = RetrievalQuery {
            words: &words,
            entities: &[],
            domain: None,
            path: RetrievalPath::Planning,
            now: NOW,
        };
        assert_eq!(index.for_card(&q), [n]);
    }

    #[test]
    fn a_sensitive_row_stays_out_of_another_domain() {
        let t = t();
        let budget = t.told("money.monthly_budget", ArgValue::Int(3000), None);
        let train = t.told("travel.budget_train", ArgValue::Int(500), None);
        let index = t.index();
        assert!(!ask(&index, "budget", Some("travel")).contains(&budget));
        assert!(ask(&index, "budget", Some("money")).contains(&budget));
        // No domain: the words' best hit decides.
        let got = ask(&index, "train budget", None);
        assert_eq!(got, [train]);
        assert!(ask(&index, "monthly budget", None).contains(&budget));
    }

    #[test]
    fn the_cut_keeps_the_budget_and_the_order() {
        let t = t();
        let manan = t
            .w()
            .entity_from_your_words(EntityKind::Person, "Manan")
            .unwrap();
        for (p, v) in [
            ("person.employer", "Acme"),
            ("person.home_city", "Pune"),
            ("person.birthday", "5 May"),
        ] {
            t.told(p, ArgValue::Text(v.into()), Some(manan));
        }
        let words = vec!["Manan".to_string()];
        let q = RetrievalQuery {
            words: &words,
            entities: &[],
            domain: None,
            path: RetrievalPath::Fast,
            now: NOW,
        };
        let index = t.index();
        let all = index.context(&q, 600);
        assert_eq!(all.lines.len(), 3);
        let cut = index.context(&q, all.tokens - 1);
        assert_eq!(cut.lines.len(), 2);
        assert_eq!(cut.lines[0].uid, all.lines[0].uid);
        assert!(index.context(&q, 0).lines.is_empty());
    }

    #[test]
    fn uses_and_recency_order_equal_rows() {
        let t = t();
        let a = raw(&t, "marker one", MemStatus::Active, false, None);
        let b = raw(&t, "marker two", MemStatus::Active, false, None);
        assert_eq!(ask(&t.index(), "marker", None), [a, b]);
        t.w().touch(b).unwrap();
        assert_eq!(ask(&t.index(), "marker", None), [b, a]);
    }

    #[test]
    fn a_row_that_will_not_open_is_left_out_and_counted() {
        let t = t();
        let u = raw(&t, "marker", MemStatus::Active, false, None);
        let good = raw(&t, "marker too", MemStatus::Active, false, None);
        t.mem
            .conn
            .execute(
                "UPDATE memories SET text_enc = x'00' WHERE uid = ?1",
                [&u.0[..]],
            )
            .unwrap();
        assert_eq!(ask(&t.index(), "marker", None), [good]);
        assert_eq!(t.sealer.unreadable(), 1);
    }

    #[test]
    fn a_passed_deadline_gives_no_index_and_a_locked_sealer_is_refused() {
        let t = t();
        raw(&t, "x", MemStatus::Active, false, None);
        let got = MemIndex::build(
            &t.mem,
            &t.sealer,
            &t.preds,
            t.lex.clone(),
            Some(Instant::now()),
        )
        .unwrap();
        assert!(got.is_none());
        let locked = Sealer::new(
            Arc::new(cay_platform::fakes::FakeCrypto::default()),
            Arc::new(cay_platform::fakes::FakeSecrets::default()),
        );
        let e = MemIndex::build(&t.mem, &locked, &t.preds, t.lex.clone(), None).unwrap_err();
        assert!(matches!(e, KnowError::Sealed));
    }

    #[test]
    fn nothing_prints_a_memory() {
        let t = t();
        raw(&t, "marker words", MemStatus::Active, false, None);
        let index = t.index();
        let words = vec!["marker".to_string()];
        let q = RetrievalQuery {
            words: &words,
            entities: &[],
            domain: None,
            path: RetrievalPath::Fast,
            now: NOW,
        };
        let shown = format!("{index:?} {q:?} {:?}", index.context(&q, 40));
        assert!(!shown.contains("marker"), "{shown}");
    }

    proptest! {
        /// Whatever is asked, a blocked row never comes back, the budget holds and the same input
        /// gives the same lines.
        #[test]
        fn any_request_keeps_the_rules(words in proptest::collection::vec("[a-z]{1,6}|marker|poison", 0..8), budget in 0u16..100) {
            let t = t();
            raw(&t, "marker good", MemStatus::Active, false, None);
            let bad = raw(&t, "marker poison", MemStatus::Active, true, None);
            let index = t.index();
            let q = RetrievalQuery { words: &words, entities: &[], domain: None, path: RetrievalPath::Planning, now: NOW };
            let a = index.context(&q, budget);
            prop_assert!(a.tokens <= budget);
            prop_assert!(a.lines.iter().all(|l| l.uid != bad));
            let b = index.context(&q, budget);
            let ids = |c: &ContextBlock| c.lines.iter().map(|l| l.uid).collect::<Vec<_>>();
            prop_assert_eq!(ids(&a), ids(&b));
        }
    }
}
