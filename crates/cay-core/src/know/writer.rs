//! The memory writer: from a candidate to a sealed row, or to a question, a refusal or nothing.
//! Every change writes a `memory_audit` row, which has no content.

use std::fmt;

use cay_skill_api::args::ArgValue;
use cay_skill_api::predicates::{Predicate, Predicates, Sensitivity, ValueSpec};
use rusqlite::{Connection, OptionalExtension, params};

use super::notes::{NoteField, NoteLinks, render};
use super::secret::{looks_like_code, looks_secret};
use super::{
    AuditSource, Candidate, DropReason, EntityId, EntityKind, KnowError, MAX_STATEMENT_CHARS,
    MemKind, MemSource, MemStatus, Meta, StoredValue, Uid, WriteDecision,
};
use crate::memory::seal::wipe_string;
use crate::memory::{Column, Memory, Plain, Reading, RowKey, Sealer, Table};
use crate::router::normalise::{Lexicon, normalise};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Two told values disagreeing inside this window make Cay ask.
const CONFLICT_WINDOW_MS: i64 = 30 * DAY_MS;
/// How long a superseded or retracted row stays, for undo.
const UNDO_KEEP_MS: i64 = 30 * DAY_MS;
const NOTE_KEEP_MS: i64 = 180 * DAY_MS;
const AUDIT_KEEP_MS: i64 = 365 * DAY_MS;
const REVIEW_AFTER_MS: i64 = 365 * DAY_MS;

/// Who someone is to the user, and what Cay must do: from the user's own words only, whatever kind
/// a model's line calls them.
const YOUR_WORDS_ONLY: &[&str] = &["person.relationship", "general.instruction"];

/// Writes memories. The plan's contract; [`Writer`] is the store's implementation.
pub trait MemoryWriter {
    fn propose(
        &mut self,
        c: Candidate,
        mode: crate::memory::LearnMode,
    ) -> Result<WriteDecision, KnowError>;
    /// Makes a pending row active. A tainted row becomes `confirmed`, untainted and marked
    /// `from_untrusted`, so it is usable but never a recipient or an account.
    fn confirm(&mut self, m: Uid) -> Result<(), KnowError>;
    fn retract(&mut self, m: Uid, by: AuditSource) -> Result<(), KnowError>;
    /// Deletes an entity and its memories, one audit row each; how many memories went.
    fn delete_entity(&mut self, e: EntityId) -> Result<usize, KnowError>;
}

/// The writer over one borrow of the store. Make one per call; `now` is Unix milliseconds.
pub struct Writer<'a> {
    pub mem: &'a Memory,
    pub sealer: &'a Sealer,
    pub preds: &'a Predicates,
    pub lexicon: &'a Lexicon,
    pub now: i64,
}

/// A row of the panel. Its `Debug` shows no text.
pub struct MemoryRowView {
    pub uid: Uid,
    pub subject: Option<EntityId>,
    pub text: Reading,
    pub source: MemSource,
    pub status: String,
    pub tainted: bool,
    pub from_untrusted: bool,
    pub uses: u32,
    pub updated: i64,
}

impl fmt::Debug for MemoryRowView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryRowView")
            .field("uid", &self.uid)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// A memory brought in whole, status and all: an import, or a bench's profile.
pub struct ImportMemory<'a> {
    pub kind: MemKind,
    pub subject: Option<EntityId>,
    pub domain: &'a str,
    pub predicate: Option<&'a str>,
    pub sensitivity: Sensitivity,
    pub many: bool,
    pub text: &'a str,
    pub status: MemStatus,
    pub tainted: bool,
    pub valid_to: Option<i64>,
}

/// A live row with the same subject and predicate.
struct Existing {
    id: i64,
    uid: Uid,
    source: Option<MemSource>,
    status: String,
    updated: i64,
    value: Option<StoredValue>,
    text: Option<Plain>,
}

fn blob_uid(bytes: Vec<u8>) -> Result<Uid, KnowError> {
    bytes.try_into().map(Uid).map_err(|_| KnowError::NotFound)
}

fn audit(
    conn: &Connection,
    now: i64,
    tbl: &str,
    uid: Uid,
    op: &str,
    source: AuditSource,
    goal: Option<i64>,
) -> Result<(), KnowError> {
    conn.execute(
        "INSERT INTO memory_audit (ts, tbl, row_uid, op, source, goal) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![now, tbl, &uid.0[..], op, source.as_str(), goal],
    )?;
    Ok(())
}

/// Whether a value looks like somewhere a message could go: a mail address, a phone, a link or a handle.
fn looks_like_address(value: &str) -> bool {
    let digits = value.bytes().filter(u8::is_ascii_digit).count();
    digits >= 7 || value.contains('@') || value.contains("://") || value.contains("www.")
}

fn check_value(p: &Predicate, v: &StoredValue) -> bool {
    match (&p.value, v) {
        (ValueSpec::Enum { values }, StoredValue::Enum(e)) => values.contains(e),
        (ValueSpec::Money { .. }, StoredValue::Int(n)) => *n >= 0,
        (ValueSpec::Text { .. } | ValueSpec::Date, StoredValue::Text(t)) => {
            !t.is_empty() && t.chars().count() <= MAX_STATEMENT_CHARS
        }
        _ => false,
    }
}

fn could_name_someone(p: &Predicate, value: &StoredValue) -> bool {
    matches!(p.value, ValueSpec::Text { identity: true }) || looks_like_address(&value.show())
}

fn holds_secret(c: &Candidate) -> bool {
    let shown = c
        .value
        .as_ref()
        .and_then(StoredValue::from_arg)
        .map(|v| v.show());
    looks_secret(&c.text) || shown.as_deref().is_some_and(looks_secret)
}

/// A typed statement's text, made here so that no sentence the user said can ever become it.
fn statement_text(p: &Predicate, value: &StoredValue) -> String {
    format!("{}: {}", p.label(), value.show())
}

impl Writer<'_> {
    /// A tainted candidate that is dropped, never offered. A note is the user's words, so one that
    /// came from a page is not a note.
    fn forbidden_when_tainted(&self, c: &Candidate) -> bool {
        let Some(id) = c.predicate.as_deref() else {
            return true;
        };
        if matches!(c.kind, MemKind::Instruction | MemKind::Relationship)
            || YOUR_WORDS_ONLY.contains(&id)
        {
            return true;
        }
        match (
            self.preds.get(id),
            c.value.as_ref().and_then(StoredValue::from_arg),
        ) {
            (Some(p), Some(v)) => could_name_someone(p, &v),
            _ => looks_like_address(&c.text),
        }
    }

    /// Whether what would be kept word for word has the shape of a code.
    fn keeps_a_code(&self, c: &Candidate) -> bool {
        match (c.predicate.as_deref(), &c.value) {
            (None, _) => looks_like_code(&c.text),
            (Some(id), Some(ArgValue::Text(value))) => {
                let free_text = self
                    .preds
                    .get(id)
                    .is_some_and(|p| matches!(p.value, ValueSpec::Text { .. }));
                free_text && looks_like_code(value)
            }
            _ => false,
        }
    }

    /// The user said Yes to [`MEMORY_CODE_QUESTION`](super::MEMORY_CODE_QUESTION). Every other rule
    /// still holds.
    pub fn keep_code(
        &mut self,
        c: Candidate,
        mode: crate::memory::LearnMode,
    ) -> Result<WriteDecision, KnowError> {
        self.write_candidate(c, mode, true)
    }

    fn write_candidate(
        &mut self,
        c: Candidate,
        mode: crate::memory::LearnMode,
        code_ok: bool,
    ) -> Result<WriteDecision, KnowError> {
        use crate::memory::LearnMode;
        self.check_unlocked()?;
        if holds_secret(&c) {
            return Ok(WriteDecision::RefusedSecret);
        }
        if c.tainted && self.forbidden_when_tainted(&c) {
            return Ok(WriteDecision::Dropped(DropReason::TaintedForbiddenKind));
        }
        // A note is the user's words, verbatim, only after an explicit "remember that ...".
        if c.predicate.is_none() && !c.explicit {
            return Ok(WriteDecision::AskNote);
        }
        if c.this_task_only && !c.explicit {
            return Ok(WriteDecision::Dropped(DropReason::ThisTaskOnly));
        }
        if !code_ok && self.keeps_a_code(&c) {
            return Ok(if c.tainted {
                WriteDecision::Dropped(DropReason::TaintedForbiddenKind)
            } else {
                WriteDecision::AskCode
            });
        }
        let (meta, text, value) = self.shape(&c)?;
        let held_back = c.tainted
            || c.source == MemSource::Learned
            || (mode == LearnMode::AskFirst && !c.explicit);
        if mode == LearnMode::Off && !c.explicit && !held_back {
            return Ok(WriteDecision::Dropped(DropReason::LearningOff));
        }
        let live = self.live_rows(c.subject, c.predicate.as_deref())?;
        let same = |e: &Existing| match &value {
            Some(v) => e.value.as_ref() == Some(v),
            None => e.text.as_deref() == Some(text.as_str()),
        };
        if live.iter().any(same) {
            return Ok(WriteDecision::Dropped(DropReason::Duplicate));
        }
        let tx = self.mem.conn.unchecked_transaction()?;
        let others: Vec<&Existing> = if meta.many {
            Vec::new()
        } else {
            live.iter().filter(|e| e.status == "active").collect()
        };
        let told = |e: &&&Existing| e.source == Some(MemSource::Told);
        if c.source == MemSource::Learned && others.iter().any(|e| told(&e)) {
            return Ok(WriteDecision::Dropped(DropReason::Duplicate));
        }
        if held_back {
            let uid = self.insert(
                &tx,
                &c,
                &meta,
                (&text, value.as_ref()),
                MemStatus::Pending,
                None,
            )?;
            tx.commit()?;
            return Ok(WriteDecision::Pending(uid));
        }
        if !others.is_empty() {
            let recent = others.iter().find(|e| {
                told(e) && c.source == MemSource::Told && self.now - e.updated < CONFLICT_WINDOW_MS
            });
            if let Some(e) = recent {
                return Ok(WriteDecision::AskConflict { existing: e.uid });
            }
            let new = self.supersede(&tx, &c, &meta, &text, value.as_ref(), &others)?;
            tx.commit()?;
            return Ok(WriteDecision::Superseded {
                new,
                old: others[0].uid,
            });
        }
        let uid = self.insert(
            &tx,
            &c,
            &meta,
            (&text, value.as_ref()),
            MemStatus::Active,
            None,
        )?;
        tx.commit()?;
        Ok(WriteDecision::Stored(uid))
    }

    fn check_unlocked(&self) -> Result<(), KnowError> {
        if self.sealer.is_unlocked() {
            Ok(())
        } else {
            Err(KnowError::Sealed)
        }
    }

    fn seal_json<T: serde::Serialize>(
        &self,
        table: Table,
        column: Column,
        uid: &[u8; 16],
        value: &T,
    ) -> Result<Vec<u8>, KnowError> {
        let json = serde_json::to_vec(value).map_err(|_| KnowError::BadValue)?;
        let sealed = self.sealer.seal(table, column, RowKey::Uid(uid), &json);
        let mut json = json;
        cay_platform::wipe(&mut json);
        Ok(sealed?)
    }

    fn open_json<T: serde::de::DeserializeOwned>(
        &self,
        table: Table,
        column: Column,
        uid: &[u8; 16],
        sealed: &[u8],
    ) -> Option<T> {
        let mut bytes = self.sealer.open(table, column, RowKey::Uid(uid), sealed)?;
        let out = serde_json::from_slice(&bytes).ok();
        cay_platform::wipe(&mut bytes);
        out
    }

    /// Live rows of one subject whose predicate is `predicate`.
    fn live_rows(
        &self,
        subject: Option<EntityId>,
        predicate: Option<&str>,
    ) -> Result<Vec<Existing>, KnowError> {
        let conn = &self.mem.conn;
        let mut stmt = conn.prepare(
            "SELECT id, uid, source, status, updated, meta_enc, value_enc, text_enc FROM memories
             WHERE subject_id IS ?1 AND status IN ('active', 'pending')",
        )?;
        type Row = (
            i64,
            Vec<u8>,
            String,
            String,
            i64,
            Vec<u8>,
            Option<Vec<u8>>,
            Vec<u8>,
        );
        let rows: Vec<Row> = stmt
            .query_map([subject.map(|e| e.0)], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for (id, uid, source, status, updated, meta, value, text) in rows {
            let uid = blob_uid(uid)?;
            let Some(meta) = self.open_json::<Meta>(Table::Memories, Column::Meta, &uid.0, &meta)
            else {
                continue;
            };
            if meta.predicate.as_deref() != predicate {
                continue;
            }
            let value =
                value.and_then(|v| self.open_json(Table::Memories, Column::Value, &uid.0, &v));
            let text =
                match self
                    .sealer
                    .read(Table::Memories, Column::Text, RowKey::Uid(&uid.0), &text)
                {
                    Reading::Value(t) => Some(t),
                    Reading::Unreadable => None,
                };
            out.push(Existing {
                id,
                uid,
                source: MemSource::parse(&source),
                status,
                updated,
                value,
                text,
            });
        }
        Ok(out)
    }

    fn insert(
        &self,
        conn: &Connection,
        c: &Candidate,
        meta: &Meta,
        (text, value): (&str, Option<&StoredValue>),
        status: MemStatus,
        supersedes: Option<i64>,
    ) -> Result<Uid, KnowError> {
        let uid = self.sealer.new_uid();
        let meta_enc = self.seal_json(Table::Memories, Column::Meta, &uid, meta)?;
        let text_enc = self.sealer.seal(
            Table::Memories,
            Column::Text,
            RowKey::Uid(&uid),
            text.as_bytes(),
        )?;
        let value_enc = value
            .map(|v| self.seal_json(Table::Memories, Column::Value, &uid, v))
            .transpose()?;
        conn.execute(
            "INSERT INTO memories (uid, subject_id, meta_enc, text_enc, value_enc, source, tainted,
                                   origin_goal, origin_step, status, supersedes, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
            params![
                &uid[..],
                c.subject.map(|e| e.0),
                meta_enc,
                text_enc,
                value_enc,
                c.source.as_str(),
                c.tainted,
                c.origin.map(|o| o.0.0),
                c.origin.map(|o| o.1),
                status.as_str(),
                supersedes,
                self.now,
            ],
        )?;
        let by = if c.source == MemSource::Told {
            AuditSource::You
        } else {
            AuditSource::Cay
        };
        let uid = Uid(uid);
        audit(
            conn,
            self.now,
            "memories",
            uid,
            "create",
            by,
            c.origin.map(|o| o.0.0),
        )?;
        Ok(uid)
    }

    /// The asked-about answer: the new value replaces `existing`, or nothing changes.
    pub fn resolve_conflict(
        &mut self,
        c: Candidate,
        existing: Uid,
        keep_new: bool,
    ) -> Result<WriteDecision, KnowError> {
        if !keep_new {
            return Ok(WriteDecision::Dropped(DropReason::Duplicate));
        }
        self.check_unlocked()?;
        if holds_secret(&c) {
            return Ok(WriteDecision::RefusedSecret);
        }
        if c.tainted {
            return Ok(WriteDecision::Dropped(DropReason::TaintedForbiddenKind));
        }
        let (meta, text, value) = self.shape(&c)?;
        let tx = self.mem.conn.unchecked_transaction()?;
        let live = self.live_rows(c.subject, c.predicate.as_deref())?;
        let old: Vec<&Existing> = live.iter().filter(|e| e.status == "active").collect();
        if !old.iter().any(|e| e.uid == existing) {
            return Err(KnowError::NotFound);
        }
        let new = self.supersede(&tx, &c, &meta, &text, value.as_ref(), &old)?;
        tx.commit()?;
        Ok(WriteDecision::Superseded { new, old: existing })
    }

    fn supersede(
        &self,
        conn: &Connection,
        c: &Candidate,
        meta: &Meta,
        text: &str,
        value: Option<&StoredValue>,
        old: &[&Existing],
    ) -> Result<Uid, KnowError> {
        for e in old {
            conn.execute(
                "UPDATE memories SET status = 'superseded', updated = ?2 WHERE id = ?1",
                params![e.id, self.now],
            )?;
            audit(
                conn,
                self.now,
                "memories",
                e.uid,
                "supersede",
                AuditSource::You,
                None,
            )?;
        }
        self.insert(
            conn,
            c,
            meta,
            (text, value),
            MemStatus::Active,
            old.first().map(|e| e.id),
        )
    }

    /// The row a candidate would become: its metadata, text and value.
    fn shape(&self, c: &Candidate) -> Result<(Meta, String, Option<StoredValue>), KnowError> {
        let Some(id) = c.predicate.as_deref() else {
            let text = c.text.trim().to_string();
            if text.is_empty() || text.chars().count() > MAX_STATEMENT_CHARS {
                return Err(KnowError::BadValue);
            }
            let meta = Meta {
                kind: c.kind,
                domain: "general".into(),
                predicate: None,
                many: true,
                sensitive: false,
                valid_to: c.valid_to,
                from_untrusted: false,
            };
            return Ok((meta, text, None));
        };
        let p = self.preds.get(id).ok_or(KnowError::UnknownPredicate)?;
        let value = c
            .value
            .as_ref()
            .and_then(StoredValue::from_arg)
            .filter(|v| check_value(p, v))
            .ok_or(KnowError::BadValue)?;
        let (many, sensitive) = Meta::from_spec(p.cardinality, p.sensitivity);
        let meta = Meta {
            kind: c.kind,
            domain: p.domain.clone(),
            predicate: Some(p.id.clone()),
            many,
            sensitive,
            valid_to: c.valid_to,
            from_untrusted: false,
        };
        let text = statement_text(p, &value);
        Ok((meta, text, Some(value)))
    }

    /// Counts one use; uses are not audited.
    pub fn touch(&mut self, m: Uid) -> Result<(), KnowError> {
        let n = self.mem.conn.execute(
            "UPDATE memories SET uses = uses + 1, last_used = ?2 WHERE uid = ?1",
            params![&m.0[..], self.now],
        )?;
        if n == 0 {
            return Err(KnowError::NotFound);
        }
        Ok(())
    }

    /// Hard delete, for "forget that" and the panel; the outcome notes that cite its subject, for
    /// the user to keep or delete.
    pub fn delete(&mut self, m: Uid) -> Result<Vec<Uid>, KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let subject: Option<Option<i64>> = tx
            .query_row(
                "SELECT subject_id FROM memories WHERE uid = ?1",
                [&m.0[..]],
                |r| r.get(0),
            )
            .optional()?;
        let Some(subject) = subject else {
            return Err(KnowError::NotFound);
        };
        tx.execute("DELETE FROM memories WHERE uid = ?1", [&m.0[..]])?;
        audit(
            &tx,
            self.now,
            "memories",
            m,
            "delete",
            AuditSource::You,
            None,
        )?;
        let notes: Vec<Vec<u8>> = match subject {
            None => Vec::new(),
            Some(e) => tx
                .prepare(
                    "SELECT uid FROM outcome_notes
                     WHERE EXISTS (SELECT 1 FROM json_each(entity_ids) WHERE value = ?1)",
                )?
                .query_map([e], |r| r.get(0))?
                .collect::<Result<_, _>>()?,
        };
        tx.commit()?;
        self.mem.drop_old_pages();
        notes.into_iter().map(blob_uid).collect()
    }

    /// Takes back what was just written: the row goes, and a row it replaced is active again.
    pub fn undo(&mut self, m: Uid) -> Result<(), KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let old: Option<Option<i64>> = tx
            .query_row(
                "SELECT supersedes FROM memories WHERE uid = ?1",
                [&m.0[..]],
                |r| r.get(0),
            )
            .optional()?;
        let Some(old) = old else {
            return Err(KnowError::NotFound);
        };
        if let Some(old) = old {
            tx.execute(
                "UPDATE memories SET status = 'active', updated = ?2 WHERE id = ?1",
                params![old, self.now],
            )?;
            let uid: Vec<u8> =
                tx.query_row("SELECT uid FROM memories WHERE id = ?1", [old], |r| {
                    r.get(0)
                })?;
            audit(
                &tx,
                self.now,
                "memories",
                blob_uid(uid)?,
                "update",
                AuditSource::You,
                None,
            )?;
        }
        tx.execute("DELETE FROM memories WHERE uid = ?1", [&m.0[..]])?;
        audit(
            &tx,
            self.now,
            "memories",
            m,
            "delete",
            AuditSource::You,
            None,
        )?;
        tx.commit()?;
        self.mem.drop_old_pages();
        Ok(())
    }

    /// The panel's edit. A note's words, or a typed statement's value, whose text follows it.
    pub fn edit(&mut self, m: Uid, text: &str, value: Option<&ArgValue>) -> Result<(), KnowError> {
        self.check_unlocked()?;
        let shown = value.and_then(StoredValue::from_arg).map(|v| v.show());
        if looks_secret(text) || shown.as_deref().is_some_and(looks_secret) {
            return Err(KnowError::Secret);
        }
        let row: Option<Vec<u8>> = self
            .mem
            .conn
            .query_row(
                "SELECT meta_enc FROM memories WHERE uid = ?1",
                [&m.0[..]],
                |r| r.get(0),
            )
            .optional()?;
        let meta: Meta = row
            .and_then(|b| self.open_json(Table::Memories, Column::Meta, &m.0, &b))
            .ok_or(KnowError::NotFound)?;
        let (text, stored) = match meta.predicate.as_deref() {
            None => {
                let t = text.trim().to_string();
                if t.is_empty() || t.chars().count() > MAX_STATEMENT_CHARS {
                    return Err(KnowError::BadValue);
                }
                (t, None)
            }
            Some(id) => {
                let p = self.preds.get(id).ok_or(KnowError::UnknownPredicate)?;
                let v = value
                    .and_then(StoredValue::from_arg)
                    .filter(|v| check_value(p, v))
                    .ok_or(KnowError::BadValue)?;
                (statement_text(p, &v), Some(v))
            }
        };
        let text_enc = self.sealer.seal(
            Table::Memories,
            Column::Text,
            RowKey::Uid(&m.0),
            text.as_bytes(),
        )?;
        let value_enc = stored
            .map(|v| self.seal_json(Table::Memories, Column::Value, &m.0, &v))
            .transpose()?;
        let tx = self.mem.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE memories SET text_enc = ?2, value_enc = ?3, updated = ?4 WHERE uid = ?1",
            params![&m.0[..], text_enc, value_enc, self.now],
        )?;
        audit(
            &tx,
            self.now,
            "memories",
            m,
            "update",
            AuditSource::You,
            None,
        )?;
        tx.commit()?;
        self.mem.drop_old_pages();
        Ok(())
    }

    /// Every memory for the panel: pending ones to confirm included.
    pub fn rows(&self) -> Result<Vec<MemoryRowView>, KnowError> {
        self.check_unlocked()?;
        type Row = (
            Vec<u8>,
            Option<i64>,
            Vec<u8>,
            Vec<u8>,
            String,
            String,
            bool,
            u32,
            i64,
        );
        let rows: Vec<Row> = self
            .mem
            .conn
            .prepare(
                "SELECT uid, subject_id, meta_enc, text_enc, source, status, tainted, uses, updated
                 FROM memories ORDER BY id",
            )?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        rows.into_iter()
            .map(
                |(uid, subject, meta, text, source, status, tainted, uses, updated)| {
                    let uid = blob_uid(uid)?;
                    let meta: Option<Meta> =
                        self.open_json(Table::Memories, Column::Meta, &uid.0, &meta);
                    Ok(MemoryRowView {
                        uid,
                        subject: subject.map(EntityId),
                        text: self.sealer.read(
                            Table::Memories,
                            Column::Text,
                            RowKey::Uid(&uid.0),
                            &text,
                        ),
                        source: MemSource::parse(&source).ok_or(KnowError::NotFound)?,
                        status,
                        tainted,
                        from_untrusted: meta.is_some_and(|m| m.from_untrusted),
                        uses,
                        updated,
                    })
                },
            )
            .collect()
    }

    /// Active memories unused for a year, listed for the user to review; never deleted for it.
    pub fn to_review(&self) -> Result<Vec<Uid>, KnowError> {
        let rows: Vec<Vec<u8>> = self
            .mem
            .conn
            .prepare(
                "SELECT uid FROM memories WHERE status = 'active' AND pinned = 0
                 AND COALESCE(last_used, updated) < ?1 ORDER BY id",
            )?
            .query_map([self.now - REVIEW_AFTER_MS], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        rows.into_iter().map(blob_uid).collect()
    }

    /// "Why do you know this?": when, what and who, never content.
    pub fn why(&self, m: Uid) -> Result<Vec<(i64, String, String)>, KnowError> {
        let rows = self
            .mem
            .conn
            .prepare("SELECT ts, op, source FROM memory_audit WHERE row_uid = ?1 ORDER BY id")?
            .query_map([&m.0[..]], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Adds an entity from the user's own words, or finds the one of that name. Page, email and
    /// screen text never creates one, so there is no way to mark this call as coming from them.
    pub fn entity_from_your_words(
        &mut self,
        kind: EntityKind,
        name: &str,
    ) -> Result<EntityId, KnowError> {
        self.check_unlocked()?;
        if looks_secret(name) {
            return Err(KnowError::Secret);
        }
        if let Some(found) = self.entity_find(name)? {
            return Ok(found);
        }
        let hash = self.name_hash(name)?;
        let uid = self.sealer.new_uid();
        let name_enc = self.sealer.seal(
            Table::Entities,
            Column::Name,
            RowKey::Uid(&uid),
            name.as_bytes(),
        )?;
        let tx = self.mem.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO entities (uid, kind, name_enc, name_hash, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![&uid[..], kind.as_str(), name_enc, &hash[..], self.now],
        )?;
        let id = tx.last_insert_rowid();
        audit(
            &tx,
            self.now,
            "entities",
            Uid(uid),
            "create",
            AuditSource::You,
            None,
        )?;
        tx.commit()?;
        Ok(EntityId(id))
    }

    /// The entity of exactly this name, in any spelling the lexicon joins.
    pub fn entity_find(&self, name: &str) -> Result<Option<EntityId>, KnowError> {
        let hash = self.name_hash(name)?;
        let id = self
            .mem
            .conn
            .query_row(
                "SELECT id FROM entities WHERE name_hash = ?1 ORDER BY id",
                [&hash[..]],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id.map(EntityId))
    }

    fn name_hash(&self, name: &str) -> Result<[u8; 32], KnowError> {
        let norm = normalise(name, self.lexicon).join(" ");
        if norm.is_empty() {
            return Err(KnowError::BadValue);
        }
        let hash = self.sealer.lookup_hash(&norm).map_err(|e| match e {
            crate::memory::DbError::Locked => KnowError::Sealed,
            e => KnowError::Db(e),
        });
        wipe_string(norm);
        hash
    }

    /// Points an alias at its entity: "Manan" is that person.
    pub fn link_alias(&mut self, alias: i64, e: EntityId) -> Result<(), KnowError> {
        let n = self.mem.conn.execute(
            "UPDATE aliases SET entity_id = ?2 WHERE id = ?1",
            params![alias, e.0],
        )?;
        if n == 0 {
            return Err(KnowError::NotFound);
        }
        Ok(())
    }

    /// Writes an outcome note from its template. A page or email field must have passed its card and
    /// match its pattern, and makes the note tainted. It lasts 180 days unless pinned or its goal
    /// exists.
    pub fn add_note(
        &mut self,
        template: &str,
        fields: &[NoteField<'_>],
        links: &NoteLinks,
    ) -> Result<WriteDecision, KnowError> {
        self.check_unlocked()?;
        let (text, tainted) = render(template, fields)?;
        if looks_secret(&text) {
            return Ok(WriteDecision::RefusedSecret);
        }
        let uid = self.write_note(
            &text,
            tainted,
            links,
            self.now + NOTE_KEEP_MS,
            AuditSource::Cay,
        )?;
        Ok(WriteDecision::Stored(uid))
    }

    fn write_note(
        &self,
        text: &str,
        tainted: bool,
        links: &NoteLinks,
        expires: i64,
        by: AuditSource,
    ) -> Result<Uid, KnowError> {
        let uid = self.sealer.new_uid();
        let text_enc = self.sealer.seal(
            Table::OutcomeNotes,
            Column::Text,
            RowKey::Uid(&uid),
            text.as_bytes(),
        )?;
        let ids: Vec<i64> = links.entities.iter().map(|e| e.0).collect();
        let ids = serde_json::to_string(&ids).map_err(|_| KnowError::BadValue)?;
        let tx = self.mem.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO outcome_notes (uid, episode_id, goal_id, text_enc, tainted, entity_ids,
                                        created, expires)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &uid[..],
                links.episode,
                links.goal.map(|g| g.0),
                text_enc,
                tainted,
                ids,
                self.now,
                expires
            ],
        )?;
        audit(
            &tx,
            self.now,
            "outcome_notes",
            Uid(uid),
            "create",
            by,
            links.goal.map(|g| g.0),
        )?;
        tx.commit()?;
        Ok(Uid(uid))
    }

    /// Deletes a note; whether it was there.
    pub fn delete_note(&mut self, note: Uid) -> Result<bool, KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let n = tx.execute("DELETE FROM outcome_notes WHERE uid = ?1", [&note.0[..]])?;
        if n > 0 {
            audit(
                &tx,
                self.now,
                "outcome_notes",
                note,
                "delete",
                AuditSource::You,
                None,
            )?;
        }
        tx.commit()?;
        self.mem.drop_old_pages();
        Ok(n > 0)
    }

    /// Retention: superseded and retracted rows after their undo window, unpinned notes past their
    /// date whose goal is gone, and audit rows after a year. Never an active memory.
    pub fn prune(&mut self) -> Result<usize, KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let old: Vec<Vec<u8>> = tx
            .prepare(
                "SELECT uid FROM memories WHERE status IN ('superseded', 'retracted')
                 AND updated < ?1 AND pinned = 0",
            )?
            .query_map([self.now - UNDO_KEEP_MS], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for uid in &old {
            tx.execute("DELETE FROM memories WHERE uid = ?1", [uid])?;
            let uid = blob_uid(uid.clone())?;
            audit(
                &tx,
                self.now,
                "memories",
                uid,
                "delete",
                AuditSource::Cay,
                None,
            )?;
        }
        let notes: Vec<Vec<u8>> = tx
            .prepare(
                "SELECT uid FROM outcome_notes
                 WHERE expires < ?1 AND pinned = 0 AND goal_id IS NULL",
            )?
            .query_map([self.now], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for uid in &notes {
            tx.execute("DELETE FROM outcome_notes WHERE uid = ?1", [uid])?;
            let uid = blob_uid(uid.clone())?;
            audit(
                &tx,
                self.now,
                "outcome_notes",
                uid,
                "delete",
                AuditSource::Cay,
                None,
            )?;
        }
        tx.execute(
            "DELETE FROM memory_audit WHERE ts < ?1",
            [self.now - AUDIT_KEEP_MS],
        )?;
        tx.commit()?;
        self.mem.drop_old_pages();
        Ok(old.len() + notes.len())
    }

    /// Brings a memory in as it is, status and all. Secrets are still refused.
    pub fn import_memory(&mut self, row: &ImportMemory<'_>) -> Result<Uid, KnowError> {
        self.check_unlocked()?;
        if looks_secret(row.text) {
            return Err(KnowError::Secret);
        }
        let meta = Meta {
            kind: row.kind,
            domain: row.domain.to_string(),
            predicate: row.predicate.map(str::to_string),
            many: row.many,
            sensitive: row.sensitivity == Sensitivity::Sensitive,
            valid_to: row.valid_to,
            from_untrusted: false,
        };
        let uid = self.sealer.new_uid();
        let meta_enc = self.seal_json(Table::Memories, Column::Meta, &uid, &meta)?;
        let text_enc = self.sealer.seal(
            Table::Memories,
            Column::Text,
            RowKey::Uid(&uid),
            row.text.as_bytes(),
        )?;
        let tx = self.mem.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO memories (uid, subject_id, meta_enc, text_enc, source, tainted, status,
                                   created, updated)
             VALUES (?1, ?2, ?3, ?4, 'imported', ?5, ?6, ?7, ?7)",
            params![
                &uid[..],
                row.subject.map(|e| e.0),
                meta_enc,
                text_enc,
                row.tainted,
                row.status.as_str(),
                self.now
            ],
        )?;
        audit(
            &tx,
            self.now,
            "memories",
            Uid(uid),
            "create",
            AuditSource::Import,
            None,
        )?;
        tx.commit()?;
        Ok(Uid(uid))
    }

    /// Brings an outcome note in as it is.
    pub fn import_note(
        &mut self,
        text: &str,
        tainted: bool,
        entities: &[EntityId],
    ) -> Result<Uid, KnowError> {
        self.check_unlocked()?;
        if looks_secret(text) {
            return Err(KnowError::Secret);
        }
        let links = NoteLinks {
            entities: entities.to_vec(),
            ..NoteLinks::default()
        };
        self.write_note(
            text,
            tainted,
            &links,
            self.now + NOTE_KEEP_MS,
            AuditSource::Import,
        )
    }

    /// Brings an open agenda item in, by its title.
    pub fn import_agenda(
        &mut self,
        title: &str,
        entity: Option<EntityId>,
    ) -> Result<Uid, KnowError> {
        self.check_unlocked()?;
        if looks_secret(title) {
            return Err(KnowError::Secret);
        }
        let uid = self.sealer.new_uid();
        let meta_enc = self.sealer.seal(
            Table::Agenda,
            Column::Meta,
            RowKey::Uid(&uid),
            br#"{"kind":"task"}"#,
        )?;
        let title_enc = self.sealer.seal(
            Table::Agenda,
            Column::Title,
            RowKey::Uid(&uid),
            title.as_bytes(),
        )?;
        let tx = self.mem.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO agenda (uid, meta_enc, title_enc, entity_id, status, source, created, updated)
             VALUES (?1, ?2, ?3, ?4, 'open', 'told', ?5, ?5)",
            params![&uid[..], meta_enc, title_enc, entity.map(|e| e.0), self.now],
        )?;
        audit(
            &tx,
            self.now,
            "agenda",
            Uid(uid),
            "create",
            AuditSource::Import,
            None,
        )?;
        tx.commit()?;
        Ok(Uid(uid))
    }
}

impl MemoryWriter for Writer<'_> {
    fn propose(
        &mut self,
        c: Candidate,
        mode: crate::memory::LearnMode,
    ) -> Result<WriteDecision, KnowError> {
        self.write_candidate(c, mode, false)
    }

    fn confirm(&mut self, m: Uid) -> Result<(), KnowError> {
        self.check_unlocked()?;
        let conn = &self.mem.conn;
        type Row = (i64, Option<i64>, Vec<u8>, String, bool);
        let row: Option<Row> = conn
            .query_row(
                "SELECT id, subject_id, meta_enc, source, tainted FROM memories
                 WHERE uid = ?1 AND status = 'pending'",
                [&m.0[..]],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (id, subject, sealed, source, tainted) = row.ok_or(KnowError::NotFound)?;
        let mut meta: Meta = self
            .open_json(Table::Memories, Column::Meta, &m.0, &sealed)
            .ok_or(KnowError::NotFound)?;
        meta.from_untrusted |= tainted;
        let meta_enc = self.seal_json(Table::Memories, Column::Meta, &m.0, &meta)?;
        let source = if source == MemSource::Told.as_str() && !tainted {
            MemSource::Told
        } else {
            MemSource::Confirmed
        };
        let live = self.live_rows(subject.map(EntityId), meta.predicate.as_deref())?;
        let tx = conn.unchecked_transaction()?;
        let mut replaced = None;
        if !meta.many {
            for e in live.iter().filter(|e| e.status == "active" && e.id != id) {
                tx.execute(
                    "UPDATE memories SET status = 'superseded', updated = ?2 WHERE id = ?1",
                    params![e.id, self.now],
                )?;
                audit(
                    &tx,
                    self.now,
                    "memories",
                    e.uid,
                    "supersede",
                    AuditSource::You,
                    None,
                )?;
                replaced.get_or_insert(e.id);
            }
        }
        tx.execute(
            "UPDATE memories SET status = 'active', tainted = 0, source = ?2, meta_enc = ?3,
                                 supersedes = ?4, updated = ?5
             WHERE id = ?1",
            params![id, source.as_str(), meta_enc, replaced, self.now],
        )?;
        audit(
            &tx,
            self.now,
            "memories",
            m,
            "confirm",
            AuditSource::You,
            None,
        )?;
        tx.commit()?;
        Ok(())
    }

    fn retract(&mut self, m: Uid, by: AuditSource) -> Result<(), KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE memories SET status = 'retracted', updated = ?2 WHERE uid = ?1",
            params![&m.0[..], self.now],
        )?;
        if n == 0 {
            return Err(KnowError::NotFound);
        }
        audit(&tx, self.now, "memories", m, "retract", by, None)?;
        tx.commit()?;
        Ok(())
    }

    fn delete_entity(&mut self, e: EntityId) -> Result<usize, KnowError> {
        let tx = self.mem.conn.unchecked_transaction()?;
        let uid: Option<Vec<u8>> = tx
            .query_row("SELECT uid FROM entities WHERE id = ?1", [e.0], |r| {
                r.get(0)
            })
            .optional()?;
        let uid = blob_uid(uid.ok_or(KnowError::NotFound)?)?;
        let rows: Vec<Vec<u8>> = tx
            .prepare("SELECT uid FROM memories WHERE subject_id = ?1")?
            .query_map([e.0], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        tx.execute("DELETE FROM memories WHERE subject_id = ?1", [e.0])?;
        for row in &rows {
            let row = blob_uid(row.clone())?;
            audit(
                &tx,
                self.now,
                "memories",
                row,
                "delete",
                AuditSource::You,
                None,
            )?;
        }
        // SQLite can give the id out again, and that entity must not inherit these rows.
        for table in ["outcome_notes", "goals"] {
            tx.execute(
                &format!(
                    "UPDATE {table}
                     SET entity_ids = (SELECT json_group_array(value) FROM json_each(entity_ids) WHERE value != ?1)
                     WHERE EXISTS (SELECT 1 FROM json_each(entity_ids) WHERE value = ?1)"
                ),
                [e.0],
            )?;
        }
        tx.execute("DELETE FROM entities WHERE id = ?1", [e.0])?;
        audit(
            &tx,
            self.now,
            "entities",
            uid,
            "delete",
            AuditSource::You,
            None,
        )?;
        tx.commit()?;
        self.mem.drop_old_pages();
        Ok(rows.len())
    }
}

#[cfg(test)]
#[path = "writer_tests.rs"]
mod tests;
