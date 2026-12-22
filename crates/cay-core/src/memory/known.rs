//! What Cay knows: facts and aliases, their learning rule, and the view "What Cay knows" reads.
//!
//! A fact's value and an alias's spoken form and target are sealed
//! (docs/adr/0025-envelope-encryption.md). The view holds every row's plain columns and no value;
//! [`Memory::fact_value`] and [`Memory::alias_value`] open one when the panel asks for it.

use std::fmt;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{OptionalExtension, Transaction, params};

use cay_skill_api::ids::AliasId;

use super::latency::label;
use super::seal::wipe_string;
use super::{Column, DbError, Label, Memory, Reading, RowKey, Sealer, Table};
use crate::router::alias::{Alias, AliasUsage};
use crate::router::normalise::{Lexicon, normalise};

/// The user's learning setting. Cay learns by default, so a new install is [`LearnMode::Learn`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnMode {
    /// Save what Cay learns, show it as it saves, with undo.
    Learn,
    /// Ask before saving what Cay learned.
    AskFirst,
    /// Save only what the user set explicitly.
    Off,
}

/// Where a fact came from. An alias is always [`FactSource::Learned`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactSource {
    /// The user said or set it.
    Asked,
    /// Cay learned it from a task.
    Learned,
    /// Cay's own default.
    Default,
}

/// What to do with something that could be remembered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Learning {
    Save,
    /// Show the "remember this?" line, and save only on its Yes.
    Ask,
    Skip,
}

impl LearnMode {
    /// What this setting does with a value from `source`. What the user set is always saved.
    pub fn learning(self, source: FactSource) -> Learning {
        match (self, source) {
            (_, FactSource::Asked) | (LearnMode::Learn, _) => Learning::Save,
            (LearnMode::AskFirst, _) => Learning::Ask,
            (LearnMode::Off, _) => Learning::Skip,
        }
    }
}

impl FactSource {
    fn as_str(self) -> &'static str {
        match self {
            FactSource::Asked => "asked",
            FactSource::Learned => "learned",
            FactSource::Default => "default",
        }
    }
}

impl ToSql for FactSource {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        self.as_str().to_sql()
    }
}

impl FromSql for FactSource {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "asked" => Ok(FactSource::Asked),
            "learned" => Ok(FactSource::Learned),
            "default" => Ok(FactSource::Default),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

/// A fact's row, without its sealed value. The key is a fixed name chosen in code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownFact {
    pub key: Label,
    pub source: FactSource,
    pub created: i64,
    pub updated: i64,
}

/// An alias's row, without its sealed spoken form and target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownAlias {
    pub id: AliasId,
    pub kind: Label,
    /// "Not this one".
    pub negative: bool,
    pub uses: u32,
    pub last_used: Option<i64>,
    pub created: i64,
}

/// A place's row, without its sealed account and location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownPlace {
    pub app: Label,
    pub verified: i64,
}

/// A trigger's row, without its sealed condition and action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownTrigger {
    pub id: i64,
    pub kind: Label,
    pub restores_state: bool,
    pub armed: bool,
    pub created: i64,
}

/// Every row "What Cay knows" lists, by table. No field can hold a value, so `Debug` shows none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Known {
    pub facts: Vec<KnownFact>,
    pub aliases: Vec<KnownAlias>,
    pub places: Vec<KnownPlace>,
    pub triggers: Vec<KnownTrigger>,
}

/// An alias to learn.
#[derive(Clone, Copy)]
pub struct NewAlias<'a> {
    pub kind: &'a Label,
    pub spoken: &'a str,
    pub target: &'a str,
    /// "Not this one".
    pub negative: bool,
}

impl fmt::Debug for NewAlias<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAlias")
            .field("kind", self.kind)
            .field("negative", &self.negative)
            .finish_non_exhaustive()
    }
}

/// The lookup hash of a name, over the same normal form the snapper matches.
fn spoken_hash(sealer: &Sealer, lexicon: &Lexicon, spoken: &str) -> Result<[u8; 32], DbError> {
    let norm = normalise(spoken, lexicon).join(" ");
    if norm.is_empty() {
        return Err(DbError::EmptyName);
    }
    let hash = sealer.lookup_hash(&norm);
    wipe_string(norm);
    hash
}

fn write_alias_values(
    tx: &Transaction<'_>,
    sealer: &Sealer,
    id: i64,
    spoken: &str,
    target: &str,
) -> Result<(), DbError> {
    let key = RowKey::Rowid(id);
    tx.execute(
        "UPDATE aliases SET spoken_enc = ?2, target_enc = ?3 WHERE id = ?1",
        params![
            id,
            sealer.seal(Table::Aliases, Column::Spoken, key, spoken.as_bytes())?,
            sealer.seal(Table::Aliases, Column::Target, key, target.as_bytes())?,
        ],
    )?;
    Ok(())
}

impl Memory {
    /// Sets or edits a fact. `now` is Unix milliseconds.
    pub fn fact_set(
        &self,
        sealer: &Sealer,
        key: &Label,
        value: &str,
        source: FactSource,
        now: i64,
    ) -> Result<(), DbError> {
        let row = RowKey::Key(key.as_str());
        let sealed = sealer.seal(Table::Facts, Column::Value, row, value.as_bytes())?;
        self.conn.execute(
            "INSERT INTO facts (key, value_enc, source, created, updated)
             VALUES (?1, ?2, ?3, ?4, ?4)
             ON CONFLICT (key) DO UPDATE
             SET value_enc = excluded.value_enc, source = excluded.source, updated = excluded.updated",
            params![key, sealed, source, now],
        )?;
        Ok(())
    }

    /// A fact's value, for the panel; `None` when there is no such fact.
    pub fn fact_value(&self, sealer: &Sealer, key: &Label) -> Result<Option<Reading>, DbError> {
        if !sealer.is_unlocked() {
            return Err(DbError::Locked);
        }
        let sealed: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT value_enc FROM facts WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let row = RowKey::Key(key.as_str());
        Ok(sealed.map(|b| sealer.read(Table::Facts, Column::Value, row, &b)))
    }

    /// Learns an alias. The same name and target again counts one use, or, if only its sign changed
    /// ("not this one"), flips it. Another target under the same name is a new row.
    pub fn alias_learn(
        &self,
        sealer: &Sealer,
        lexicon: &Lexicon,
        alias: &NewAlias<'_>,
        now: i64,
    ) -> Result<AliasId, DbError> {
        let hash = spoken_hash(sealer, lexicon, alias.spoken)?;
        let tx = self.conn.unchecked_transaction()?;
        let same: Vec<(i64, Vec<u8>)> = tx
            .prepare(
                "SELECT id, target_enc FROM aliases WHERE kind = ?1 AND spoken_norm_hash = ?2",
            )?
            .query_map(params![alias.kind, hash], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, sealed) in same {
            let target = sealer.open(Table::Aliases, Column::Target, RowKey::Rowid(id), &sealed);
            if target.is_some_and(|mut t| {
                let same = t == alias.target.as_bytes();
                cay_platform::wipe(&mut t);
                same
            }) {
                tx.execute(
                    "UPDATE aliases SET uses = uses + ?2, last_used = ?3, negative = ?4 WHERE id = ?1",
                    params![id, i64::from(!alias.negative), now, alias.negative],
                )?;
                tx.commit()?;
                return Ok(AliasId(id));
            }
        }
        // A row's id exists only after the insert, and its values are bound to that id.
        tx.execute(
            "INSERT INTO aliases (kind, spoken_enc, spoken_norm_hash, target_enc, negative, uses,
                                  last_used, created)
             VALUES (?1, x'', ?2, x'', ?3, ?4, ?5, ?5)",
            params![
                alias.kind,
                hash,
                alias.negative,
                i64::from(!alias.negative),
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        write_alias_values(&tx, sealer, id, alias.spoken, alias.target)?;
        tx.commit()?;
        Ok(AliasId(id))
    }

    /// Edits an alias's spoken form and target; whether it was there.
    pub fn alias_edit(
        &self,
        sealer: &Sealer,
        lexicon: &Lexicon,
        id: AliasId,
        spoken: &str,
        target: &str,
    ) -> Result<bool, DbError> {
        let hash = spoken_hash(sealer, lexicon, spoken)?;
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "UPDATE aliases SET spoken_norm_hash = ?2 WHERE id = ?1",
            params![id.0, hash],
        )?;
        if n > 0 {
            write_alias_values(&tx, sealer, id.0, spoken, target)?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// An alias's spoken form and target, for the panel; `None` when there is no such alias.
    pub fn alias_value(
        &self,
        sealer: &Sealer,
        id: AliasId,
    ) -> Result<Option<(Reading, Reading)>, DbError> {
        if !sealer.is_unlocked() {
            return Err(DbError::Locked);
        }
        let row = self
            .conn
            .query_row(
                "SELECT spoken_enc, target_enc FROM aliases WHERE id = ?1",
                [id.0],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        let key = RowKey::Rowid(id.0);
        Ok(row.map(|(spoken, target)| {
            (
                sealer.read(Table::Aliases, Column::Spoken, key, &spoken),
                sealer.read(Table::Aliases, Column::Target, key, &target),
            )
        }))
    }

    /// Every alias opened, for L0 and the snapper. A row that will not open is left out and counted
    /// by the sealer. An alias shows as it is said.
    pub fn alias_table(&self, sealer: &Sealer) -> Result<Vec<Alias>, DbError> {
        if !sealer.is_unlocked() {
            return Err(DbError::Locked);
        }
        let rows: Vec<(i64, String, Vec<u8>, bool)> = self
            .conn
            .prepare("SELECT id, kind, spoken_enc, negative FROM aliases ORDER BY id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, kind, sealed, negative) in rows {
            let key = RowKey::Rowid(id);
            if let Reading::Value(spoken) =
                sealer.read(Table::Aliases, Column::Spoken, key, &sealed)
            {
                out.push(Alias {
                    id: AliasId(id),
                    kind,
                    spoken: spoken.to_string(),
                    display: spoken.to_string(),
                    negative,
                });
            }
        }
        Ok(out)
    }

    /// Every row "What Cay knows" lists: facts by key, aliases and triggers by id, places by app.
    pub fn known(&self) -> Result<Known, DbError> {
        let facts = self
            .conn
            .prepare("SELECT key, source, created, updated FROM facts ORDER BY key")?
            .query_map([], |r| {
                Ok(KnownFact {
                    key: label(r, 0)?,
                    source: r.get(1)?,
                    created: r.get(2)?,
                    updated: r.get(3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let aliases = self
            .conn
            .prepare(
                "SELECT id, kind, negative, uses, last_used, created FROM aliases ORDER BY id",
            )?
            .query_map([], |r| {
                Ok(KnownAlias {
                    id: AliasId(r.get(0)?),
                    kind: label(r, 1)?,
                    negative: r.get(2)?,
                    uses: r.get(3)?,
                    last_used: r.get(4)?,
                    created: r.get(5)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let places = self
            .conn
            .prepare("SELECT app, verified FROM places ORDER BY app, account_hash")?
            .query_map([], |r| {
                Ok(KnownPlace {
                    app: label(r, 0)?,
                    verified: r.get(1)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        let triggers = self
            .conn
            .prepare("SELECT id, kind, restores_state, armed, created FROM triggers ORDER BY id")?
            .query_map([], |r| {
                Ok(KnownTrigger {
                    id: r.get(0)?,
                    kind: label(r, 1)?,
                    restores_state: r.get(2)?,
                    armed: r.get(3)?,
                    created: r.get(4)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(Known {
            facts,
            aliases,
            places,
            triggers,
        })
    }

    /// Deletes a fact; whether it was there.
    pub fn fact_delete(&self, key: &Label) -> Result<bool, DbError> {
        let n = self
            .conn
            .execute("DELETE FROM facts WHERE key = ?1", params![key])?;
        self.drop_old_pages();
        Ok(n > 0)
    }

    /// Deletes an alias and its id from the action history, since a later alias can get the same
    /// id; whether it was there.
    pub fn alias_delete(&self, id: AliasId) -> Result<bool, DbError> {
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute("DELETE FROM aliases WHERE id = ?1", [id.0])?;
        tx.execute(
            "UPDATE episodes
             SET alias_ids = (SELECT json_group_array(value) FROM json_each(alias_ids) WHERE value != ?1)
             WHERE EXISTS (SELECT 1 FROM json_each(alias_ids) WHERE value = ?1)",
            [id.0],
        )?;
        tx.commit()?;
        self.drop_old_pages();
        Ok(n > 0)
    }

    /// After a committed delete: moves the log into the file and truncates it. When a reader holds
    /// the log this waits and gives up; the delete stands, and a later checkpoint finishes the job.
    pub(crate) fn drop_old_pages(&self) {
        let _ = self.truncate_log();
    }

    /// Checkpoints and truncates the write-ahead log; whether it finished. A reader holding the log
    /// is not an SQLite error: the row says so. In memory it reports that there is no log.
    fn truncate_log(&self) -> Result<bool, DbError> {
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        Ok(busy == 0)
    }

    /// Counts one use of an alias at `now`; whether it was there.
    pub fn alias_touch(&self, id: AliasId, now: i64) -> Result<bool, DbError> {
        let n = self.conn.execute(
            "UPDATE aliases SET uses = uses + 1, last_used = ?2 WHERE id = ?1",
            params![id.0, now],
        )?;
        Ok(n > 0)
    }

    /// Every alias's use counts, for [`Aliases::set_usage`](crate::router::alias::Aliases::set_usage).
    pub fn alias_usage(&self) -> Result<Vec<AliasUsage>, DbError> {
        let rows = self
            .conn
            .prepare("SELECT id, uses, last_used FROM aliases ORDER BY id")?
            .query_map([], |r| {
                Ok(AliasUsage {
                    id: AliasId(r.get(0)?),
                    uses: r.get(1)?,
                    last_used: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// "Forget everything": deletes both keys first, so a crash at any later point leaves nothing
    /// readable in the file, its log or its free pages, then empties every table that holds what
    /// the user said or did, makes new keys, vacuums, removes any file set aside after a lost key
    /// and truncates the write-ahead log. The schema version, update state and state history stay;
    /// none holds user text. A mark written first lets [`Memory::open_sealed`] finish a forget that
    /// a crash cut short. The caller drops its `MemIndex` and zeroes its `Aliases` too.
    ///
    /// An error may come after the keys or rows went, so the caller must not claim it worked and
    /// may call again: [`DbError::LogInUse`] means old pages remain until a reader ends.
    pub fn forget_everything(&self, sealer: &mut Sealer) -> Result<(), DbError> {
        let resuming = self.forget_interrupted()?;
        self.conn.execute(
            "INSERT OR REPLACE INTO update_state (k, v) VALUES (?1, '1')",
            [FORGETTING],
        )?;
        if let Err(e) = sealer.delete_data_key() {
            // Nothing is gone yet, and the user is told it failed: do not finish it at next start.
            // A forget a crash cut short stays marked: nobody told the user it did not happen.
            if !resuming {
                self.conn
                    .execute("DELETE FROM update_state WHERE k = ?1", [FORGETTING])?;
            }
            return Err(e);
        }
        sealer.delete_lookup_key()?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM agenda_deps; DELETE FROM goal_steps; DELETE FROM memories;
             DELETE FROM outcome_notes; DELETE FROM agenda; DELETE FROM grants;
             DELETE FROM memory_audit; DELETE FROM entities; DELETE FROM goals;
             DELETE FROM facts; DELETE FROM aliases; DELETE FROM places; DELETE FROM triggers;
             DELETE FROM episodes; DELETE FROM latency_log; DELETE FROM undo_log;
             DELETE FROM tasks; DELETE FROM ways;",
        )?;
        tx.execute("DELETE FROM update_state WHERE k = ?1", [FORGETTING])?;
        tx.commit()?;
        sealer.make_new_keys()?;
        self.conn.execute_batch("VACUUM")?;
        self.remove_set_aside_files()?;
        if self.truncate_log()? {
            Ok(())
        } else {
            Err(DbError::LogInUse)
        }
    }

    /// Whether a forget began and its rows are still here.
    pub(super) fn forget_interrupted(&self) -> Result<bool, DbError> {
        let n: i64 = self.conn.query_row(
            "SELECT count(*) FROM update_state WHERE k = ?1",
            [FORGETTING],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }
}

/// The `update_state` row that marks a forget in progress.
const FORGETTING: &str = "forgetting";

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// Bytes standing in for a sealed value, for tests of the plain columns.
    pub const OPAQUE: &[u8] = b"OPAQUE-SEALED-BLOB";

    /// Unlocked over keys of its own.
    pub fn sealer() -> Sealer {
        Sealer::session_only(std::sync::Arc::new(
            cay_platform::fakes::FakeCrypto::default(),
        ))
    }

    pub fn fact(mem: &Memory, key: &str, source: FactSource) {
        mem.conn
            .execute(
                "INSERT INTO facts (key, value_enc, source, created, updated)
                 VALUES (?1, ?2, ?3, 1, 2)",
                params![key, OPAQUE, source],
            )
            .unwrap();
    }

    pub fn alias(mem: &Memory, id: i64, kind: &str, negative: bool) {
        mem.conn
            .execute(
                "INSERT INTO aliases (id, kind, spoken_enc, spoken_norm_hash, target_enc, negative, created)
                 VALUES (?1, ?2, ?3, x'00', ?3, ?4, 5)",
                params![id, kind, OPAQUE, negative],
            )
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::btree_map::Entry;

    use proptest::prelude::*;

    use super::fixtures::{OPAQUE, alias, fact, sealer};
    use super::*;
    use crate::memory::test_dir::TestDir;

    fn count(mem: &Memory, table: &str) -> i64 {
        mem.conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn what_the_user_set_is_always_saved_and_the_setting_gates_the_rest() {
        use FactSource::*;
        use LearnMode as M;
        use Learning::*;
        let table = [
            (M::Learn, Asked, Save),
            (M::Learn, Learned, Save),
            (M::Learn, Default, Save),
            (M::AskFirst, Asked, Save),
            (M::AskFirst, Learned, Ask),
            (M::AskFirst, Default, Ask),
            (M::Off, Asked, Save),
            (M::Off, Learned, Skip),
            (M::Off, Default, Skip),
        ];
        for (mode, source, want) in table {
            assert_eq!(mode.learning(source), want, "{mode:?} {source:?}");
        }
    }

    const K: Label = Label::new("default_project_dir");
    const FOLDER: &Label = &Label::new("folder");

    fn text(r: Option<Reading>) -> String {
        match r {
            Some(Reading::Value(p)) => p.to_string(),
            other => panic!("no value: {other:?}"),
        }
    }

    fn folder<'a>(spoken: &'a str, target: &'a str, negative: bool) -> NewAlias<'a> {
        NewAlias {
            kind: FOLDER,
            spoken,
            target,
            negative,
        }
    }

    proptest! {
        #[test]
        fn a_fact_reads_back_what_was_set_and_is_not_stored_plain(value in "[a-z]{6,40}") {
            let mem = Memory::open_in_memory().unwrap();
            let s = sealer();
            mem.fact_set(&s, &K, &value, FactSource::Asked, 1).unwrap();
            prop_assert_eq!(text(mem.fact_value(&s, &K).unwrap()), value.clone());
            let stored: Vec<u8> = mem.conn.query_row("SELECT value_enc FROM facts", [], |r| r.get(0)).unwrap();
            prop_assert!(!stored.windows(value.len()).any(|w| w == value.as_bytes()));
        }

        #[test]
        fn an_alias_reads_back_after_learning(spoken in "[a-z]{3,12}", target in "\\PC{1,30}") {
            let mem = Memory::open_in_memory().unwrap();
            let s = sealer();
            let id = mem.alias_learn(&s, &Lexicon::default(), &folder(&spoken, &target, false), 1).unwrap();
            let (a, b) = mem.alias_value(&s, id).unwrap().unwrap();
            prop_assert_eq!(text(Some(a)), spoken);
            prop_assert_eq!(text(Some(b)), target);
        }
    }

    #[test]
    fn editing_a_fact_keeps_created_and_moves_updated() {
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        mem.fact_set(&s, &K, "a", FactSource::Learned, 1).unwrap();
        mem.fact_set(&s, &K, "b", FactSource::Asked, 2).unwrap();
        assert_eq!(text(mem.fact_value(&s, &K).unwrap()), "b");
        let known = mem.known().unwrap();
        assert_eq!((known.facts[0].created, known.facts[0].updated), (1, 2));
        assert_eq!(known.facts[0].source, FactSource::Asked);
        assert!(mem.fact_value(&s, &Label::new("nope")).unwrap().is_none());
    }

    #[test]
    fn a_sealed_value_moved_to_another_row_is_unreadable() {
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let other = Label::new("other");
        mem.fact_set(&s, &K, "a", FactSource::Asked, 1).unwrap();
        mem.fact_set(&s, &other, "b", FactSource::Asked, 1).unwrap();
        mem.conn
            .execute_batch(
                "UPDATE facts SET value_enc =
                   (SELECT value_enc FROM facts WHERE key = 'default_project_dir')
                 WHERE key = 'other'",
            )
            .unwrap();
        assert!(matches!(
            mem.fact_value(&s, &other).unwrap(),
            Some(Reading::Unreadable)
        ));
        let lex = Lexicon::default();
        let a = mem
            .alias_learn(&s, &lex, &folder("aaa", "x", false), 1)
            .unwrap();
        let b = mem
            .alias_learn(&s, &lex, &folder("bbb", "y", false), 1)
            .unwrap();
        mem.conn
            .execute(
                "UPDATE aliases SET target_enc = (SELECT target_enc FROM aliases WHERE id = ?1)
                 WHERE id = ?2",
                [a.0, b.0],
            )
            .unwrap();
        let (_, target) = mem.alias_value(&s, b).unwrap().unwrap();
        assert!(matches!(target, Reading::Unreadable));
    }

    #[test]
    fn a_locked_sealer_writes_nothing() {
        let mem = Memory::open_in_memory().unwrap();
        let s = Sealer::new(
            std::sync::Arc::new(cay_platform::fakes::FakeCrypto::default()),
            std::sync::Arc::new(cay_platform::fakes::FakeSecrets::default()),
        );
        assert!(matches!(
            mem.fact_set(&s, &K, "v", FactSource::Asked, 1),
            Err(DbError::Locked)
        ));
        let lex = Lexicon::default();
        assert!(matches!(
            mem.alias_learn(&s, &lex, &folder("aa", "b", false), 1),
            Err(DbError::Locked)
        ));
        assert!(matches!(mem.alias_table(&s), Err(DbError::Locked)));
        assert_eq!(count(&mem, "facts"), 0);
        assert_eq!(count(&mem, "aliases"), 0);
    }

    #[test]
    fn the_hash_finds_the_same_name_in_any_spelling_and_counts_a_use() {
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let lex = Lexicon::parse("bhaai\tbhai\n").unwrap();
        let a = mem
            .alias_learn(&s, &lex, &folder("Rahul Bhai", "t1", false), 5)
            .unwrap();
        let b = mem
            .alias_learn(&s, &lex, &folder("rahul, bhaai", "t1", false), 9)
            .unwrap();
        assert_eq!(a, b);
        let known = mem.known().unwrap();
        assert_eq!(
            (known.aliases[0].uses, known.aliases[0].last_used),
            (2, Some(9))
        );
        let c = mem
            .alias_learn(&s, &lex, &folder("Rahul Bhai", "t2", false), 9)
            .unwrap();
        assert_ne!(a, c);
        let hashes: i64 = mem
            .conn
            .query_row(
                "SELECT count(DISTINCT spoken_norm_hash) FROM aliases",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hashes, 1);
    }

    #[test]
    fn not_this_one_flips_the_row_and_the_snapper_stops_offering_it() {
        use crate::router::alias::{Aliases, Snap};
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let lex = Lexicon::default();
        let a = mem
            .alias_learn(&s, &lex, &folder("Mom", "t1", false), 1)
            .unwrap();
        let table = Aliases::from_store(&mem, &s, &lex).unwrap();
        assert!(matches!(table.snap(&["mom"], "folder"), Snap::One(id, _) if id == a));
        let b = mem
            .alias_learn(&s, &lex, &folder("Mom", "t1", true), 2)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(mem.known().unwrap().aliases[0].uses, 1);
        let table = Aliases::from_store(&mem, &s, &lex).unwrap();
        assert_eq!(table.snap(&["mom"], "folder"), Snap::None);
    }

    #[test]
    fn the_snapper_fills_with_use_counts_and_skips_an_unreadable_row() {
        use crate::router::alias::{Aliases, Snap};
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let lex = Lexicon::default();
        let one = mem
            .alias_learn(&s, &lex, &folder("Rahul Sharma", "t1", false), 1)
            .unwrap();
        let two = mem
            .alias_learn(&s, &lex, &folder("Rahul Verma", "t2", false), 1)
            .unwrap();
        mem.alias_touch(two, 9).unwrap();
        let table = Aliases::from_store(&mem, &s, &lex).unwrap();
        let Snap::Several(guesses) = table.snap(&["rahul"], "folder") else {
            panic!("a near-tie stays a question");
        };
        assert_eq!(guesses[0].0, two);
        mem.conn
            .execute(
                "UPDATE aliases SET spoken_enc = x'00' WHERE id = ?1",
                [two.0],
            )
            .unwrap();
        let table = Aliases::from_store(&mem, &s, &lex).unwrap();
        assert!(matches!(table.snap(&["rahul"], "folder"), Snap::One(id, _) if id == one));
        assert_eq!(s.unreadable(), 1);
    }

    #[test]
    fn zeroing_the_snapper_empties_it() {
        use crate::router::alias::{Aliases, Snap};
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let lex = Lexicon::default();
        mem.alias_learn(&s, &lex, &folder("Mom", "t", false), 1)
            .unwrap();
        let mut table = Aliases::from_store(&mem, &s, &lex).unwrap();
        table.zero();
        assert_eq!(table.snap(&["mom"], "folder"), Snap::None);
    }

    #[test]
    fn editing_an_alias_moves_its_hash_and_values() {
        let mem = Memory::open_in_memory().unwrap();
        let s = sealer();
        let lex = Lexicon::default();
        let a = mem
            .alias_learn(&s, &lex, &folder("old", "t1", false), 1)
            .unwrap();
        assert!(mem.alias_edit(&s, &lex, a, "new", "t2").unwrap());
        let (spoken, target) = mem.alias_value(&s, a).unwrap().unwrap();
        assert_eq!(text(Some(spoken)), "new");
        assert_eq!(text(Some(target)), "t2");
        let again = mem
            .alias_learn(&s, &lex, &folder("new", "t2", false), 2)
            .unwrap();
        assert_eq!(a, again);
        assert!(!mem.alias_edit(&s, &lex, AliasId(99), "x", "y").unwrap());
    }

    #[test]
    fn a_name_with_no_words_is_refused() {
        let mem = Memory::open_in_memory().unwrap();
        let e = mem.alias_learn(
            &sealer(),
            &Lexicon::default(),
            &folder("!!!", "t", false),
            1,
        );
        assert!(matches!(e, Err(DbError::EmptyName)));
        assert_eq!(count(&mem, "aliases"), 0);
    }

    #[test]
    fn debug_of_what_is_learned_shows_no_value() {
        let shown = format!("{:?}", folder("Mom", "chat-77", false));
        assert!(
            !shown.contains("Mom") && !shown.contains("chat-77"),
            "{shown}"
        );
    }

    #[test]
    fn the_view_lists_every_table_in_order_and_shows_no_value() {
        let mem = Memory::open_in_memory().unwrap();
        fact(&mem, "z_key", FactSource::Learned);
        fact(&mem, "a_key", FactSource::Asked);
        alias(&mem, 7, "folder", true);
        alias(&mem, 3, "email", false);
        mem.conn
            .execute_batch(
                "INSERT INTO places VALUES ('whatsapp', x'00', x'00', x'00', 9);
                 INSERT INTO triggers VALUES (4, 'process_exit', x'00', x'00', 1, 8, 1);",
            )
            .unwrap();
        let known = mem.known().unwrap();
        assert_eq!(
            known.facts[0],
            KnownFact {
                key: Label::new("a_key"),
                source: FactSource::Asked,
                created: 1,
                updated: 2,
            }
        );
        assert_eq!(known.facts[1].source, FactSource::Learned);
        assert_eq!(
            known.aliases[1],
            KnownAlias {
                id: AliasId(7),
                kind: Label::new("folder"),
                negative: true,
                uses: 0,
                last_used: None,
                created: 5,
            }
        );
        assert_eq!(known.aliases[0].id, AliasId(3));
        assert_eq!(
            known.places,
            [KnownPlace {
                app: Label::new("whatsapp"),
                verified: 9,
            }]
        );
        assert_eq!(
            known.triggers,
            [KnownTrigger {
                id: 4,
                kind: Label::new("process_exit"),
                restores_state: true,
                armed: true,
                created: 8,
            }]
        );
        assert!(!format!("{known:?}").contains("OPAQUE"));
    }

    #[test]
    fn counted_uses_reach_the_snapper_and_order_its_guesses() {
        use crate::router::alias::{Alias, Aliases, Snap};
        use crate::router::normalise::Lexicon;
        let mem = Memory::open_in_memory().unwrap();
        alias(&mem, 1, "folder", false);
        alias(&mem, 2, "folder", false);
        assert!(mem.alias_touch(AliasId(2), 9).unwrap());
        let row = |id, spoken: &str| Alias {
            id: AliasId(id),
            kind: "folder".into(),
            spoken: spoken.into(),
            display: spoken.into(),
            negative: false,
        };
        let mut table = Aliases::new(
            vec![row(1, "Rahul Sharma"), row(2, "Rahul Verma")],
            &Lexicon::default(),
        );
        table.set_usage(&mem.alias_usage().unwrap());
        let Snap::Several(guesses) = table.snap(&["rahul"], "folder") else {
            panic!("a near-tie stays a question");
        };
        assert_eq!(guesses[0].0, AliasId(2));
    }

    #[test]
    fn deleting_a_row_that_is_not_there_says_so() {
        let mem = Memory::open_in_memory().unwrap();
        assert!(!mem.fact_delete(&Label::new("nope")).unwrap());
        assert!(!mem.alias_delete(AliasId(1)).unwrap());
        assert!(!mem.alias_touch(AliasId(1), 5).unwrap());
    }

    #[derive(Debug, Clone)]
    enum Op {
        AddFact(u8),
        DeleteFact(u8),
        AddAlias(u8),
        DeleteAlias(u8),
        Touch(u8, i64),
    }

    fn any_op() -> impl Strategy<Value = Op> {
        let few = 0u8..6;
        prop_oneof![
            few.clone().prop_map(Op::AddFact),
            few.clone().prop_map(Op::DeleteFact),
            few.clone().prop_map(Op::AddAlias),
            few.clone().prop_map(Op::DeleteAlias),
            (few, 1i64..1_000).prop_map(|(a, t)| Op::Touch(a, t)),
        ]
    }

    const KEYS: [&str; 6] = ["k0", "k1", "k2", "k3", "k4", "k5"];

    proptest! {
        /// Any run of adds, deletes and touches leaves exactly what a plain map says.
        #[test]
        fn the_view_matches_a_model_after_any_run(ops in proptest::collection::vec(any_op(), 0..40)) {
            let mem = Memory::open_in_memory().unwrap();
            let mut facts = BTreeMap::new();
            let mut aliases: BTreeMap<i64, (u32, Option<i64>)> = BTreeMap::new();
            for op in ops {
                match op {
                    Op::AddFact(k) => {
                        if facts.insert(k, ()).is_none() {
                            fact(&mem, KEYS[usize::from(k)], FactSource::Learned);
                        }
                    }
                    Op::DeleteFact(k) => {
                        let got = mem.fact_delete(&Label::new(KEYS[usize::from(k)])).unwrap();
                        prop_assert_eq!(got, facts.remove(&k).is_some());
                    }
                    Op::AddAlias(a) => {
                        if let Entry::Vacant(row) = aliases.entry(i64::from(a)) {
                            row.insert((0, None));
                            alias(&mem, i64::from(a), "folder", false);
                        }
                    }
                    Op::DeleteAlias(a) => {
                        let got = mem.alias_delete(AliasId(i64::from(a))).unwrap();
                        prop_assert_eq!(got, aliases.remove(&i64::from(a)).is_some());
                    }
                    Op::Touch(a, t) => {
                        let got = mem.alias_touch(AliasId(i64::from(a)), t).unwrap();
                        let row = aliases.get_mut(&i64::from(a));
                        prop_assert_eq!(got, row.is_some());
                        if let Some(row) = row {
                            *row = (row.0 + 1, Some(t));
                        }
                    }
                }
            }
            let known = mem.known().unwrap();
            let keys: Vec<&str> = known.facts.iter().map(|f| f.key.as_str()).collect();
            let want: Vec<&str> = facts.keys().map(|&k| KEYS[usize::from(k)]).collect();
            prop_assert_eq!(keys, want);
            let got: Vec<_> = known.aliases.iter().map(|a| (a.id.0, (a.uses, a.last_used))).collect();
            let want: Vec<_> = aliases.iter().map(|(&i, &u)| (i, u)).collect();
            prop_assert_eq!(&got, &want);
            let usage: Vec<_> = mem.alias_usage().unwrap().iter().map(|u| (u.id.0, (u.uses, u.last_used))).collect();
            prop_assert_eq!(usage, want);
        }
    }

    fn holds_the_value(path: &std::path::Path) -> bool {
        let bytes = std::fs::read(path).unwrap_or_default();
        bytes.windows(OPAQUE.len()).any(|w| w == OPAQUE)
    }

    #[test]
    fn a_reader_holding_the_log_makes_forgetting_fail_and_a_retry_finishes_it() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        let (mem, _) = Memory::open(&path).unwrap();
        fact(&mem, "k", FactSource::Asked);
        let reader = rusqlite::Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM facts;")
            .unwrap();
        fact(&mem, "k2", FactSource::Asked);
        assert!(mem.forget_everything(&mut sealer()).is_err());
        reader.execute_batch("COMMIT").unwrap();
        mem.forget_everything(&mut sealer()).unwrap();
        assert_eq!(count(&mem, "facts"), 0);
        assert!(!holds_the_value(&path));
        assert!(!holds_the_value(&dir.path().join("cay.db-wal")));
    }

    #[test]
    fn deleting_one_row_leaves_its_value_in_neither_file() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        let (mem, _) = Memory::open(&path).unwrap();
        fact(&mem, "k", FactSource::Asked);
        alias(&mem, 1, "folder", false);
        assert!(mem.fact_delete(&Label::new("k")).unwrap());
        assert!(mem.alias_delete(AliasId(1)).unwrap());
        assert!(!holds_the_value(&path));
        assert!(!holds_the_value(&dir.path().join("cay.db-wal")));
    }

    #[test]
    fn a_deleted_aliases_id_leaves_a_longer_id_that_contains_it() {
        let mem = Memory::open_in_memory().unwrap();
        alias(&mem, 1, "folder", false);
        mem.conn
            .execute_batch(
                "INSERT INTO episodes VALUES (1, 1, 's', '[1,11]', 'done', 1, 1, 1, 0, 0);",
            )
            .unwrap();
        assert!(mem.alias_delete(AliasId(1)).unwrap());
        let rows = mem.episodes_recent(1).unwrap();
        assert_eq!(rows[0].1.alias_ids, [AliasId(11)]);
    }

    #[test]
    fn a_deleted_aliases_id_leaves_the_history_so_a_reused_id_names_nobody_old() {
        let mem = Memory::open_in_memory().unwrap();
        alias(&mem, 7, "folder", false);
        mem.conn
            .execute_batch(
                "INSERT INTO episodes VALUES (1, 1, 's', '[3,7,9]', 'done', 1, 1, 1, 0, 0);
                 INSERT INTO episodes VALUES (2, 2, 's', '[3]', 'done', 1, 1, 1, 0, 0);",
            )
            .unwrap();
        assert!(mem.alias_delete(AliasId(7)).unwrap());
        alias(&mem, 7, "folder", false);
        let rows = mem.episodes_recent(2).unwrap();
        assert_eq!(rows[0].1.alias_ids, [AliasId(3)]);
        assert_eq!(rows[1].1.alias_ids, [AliasId(3), AliasId(9)]);
    }

    #[test]
    fn forgetting_empties_the_tables_and_both_files_and_keeps_the_rest() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        let (mem, _) = Memory::open(&path).unwrap();
        fact(&mem, "k", FactSource::Asked);
        alias(&mem, 1, "folder", false);
        mem.conn
            .execute_batch(
                "INSERT INTO update_state (k, v) VALUES ('seq', '7');
                 INSERT INTO places VALUES ('a', x'00', x'00', x'00', 1);
                 INSERT INTO triggers VALUES (1, 'k', x'00', x'00', 0, 1, 1);
                 INSERT INTO undo_log VALUES (1, 1, 's', x'00', 1, 2, 0);
                 INSERT INTO tasks VALUES (1, 'held', x'00', 0, x'00', '[]', 1, 1);
                 INSERT INTO state_history (ts, from_state, to_state, reason) VALUES (1, 'a', 'b', 'c');
                 INSERT INTO episodes VALUES (1, 1, 's', '[]', 'done', 1, 1, 1, 0, 0);
                 INSERT INTO latency_log (ts, path, state, tier, backend, input, ms_to_action)
                     VALUES (1, 'p', 's', 't', 'b', 'typed', 1);",
            )
            .unwrap();
        mem.forget_everything(&mut sealer()).unwrap();
        for table in [
            "facts",
            "aliases",
            "places",
            "triggers",
            "undo_log",
            "episodes",
            "latency_log",
            "tasks",
        ] {
            assert_eq!(count(&mem, table), 0, "{table}");
        }
        assert_eq!(count(&mem, "update_state"), 1);
        assert_eq!(count(&mem, "state_history"), 1);
        let version: u32 = mem
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, crate::memory::migrate::LATEST);
        // While the store is still open, so a close's own checkpoint does not hide a leftover.
        for file in [path.clone(), dir.path().join("cay.db-wal")] {
            let bytes = std::fs::read(&file).unwrap_or_default();
            assert!(
                !bytes.windows(OPAQUE.len()).any(|w| w == OPAQUE),
                "{file:?} still holds a forgotten value"
            );
        }
    }
}
