//! What Cay knows: facts and aliases, their learning rule, and the view "What Cay knows" reads.
//!
//! A fact's value and an alias's spoken form and target live in `_enc` columns, and no `_enc` column
//! is written until the store's encryption is wired (docs/adr/0025-envelope-encryption.md). So the
//! calls that would write one refuse with [`DbError::NeedsSealing`] and write nothing, and the view
//! holds every row's plain columns and no value. Plain columns can be read, counted and deleted now.

use rusqlite::params;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};

use cay_skill_api::ids::AliasId;

use super::latency::label;
use super::{DbError, Label, Memory};
use crate::router::alias::AliasUsage;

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

impl Memory {
    /// Sets or edits a fact. Refuses, writing nothing: the value needs `facts.value_enc`.
    pub fn fact_set(&self, _key: &Label, _value: &str, _source: FactSource) -> Result<(), DbError> {
        Err(DbError::NeedsSealing)
    }

    /// Learns or edits an alias. Refuses, writing nothing: the spoken form and target need
    /// `aliases.spoken_enc`, its lookup hash and `aliases.target_enc`.
    pub fn alias_learn(
        &self,
        _kind: &Label,
        _spoken: &str,
        _target: &str,
        _negative: bool,
    ) -> Result<AliasId, DbError> {
        Err(DbError::NeedsSealing)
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
    fn drop_old_pages(&self) {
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

    /// "Forget everything": empties the personal tables, facts, aliases, places, triggers, episodes,
    /// saved tasks and the latency and undo logs in one transaction, memories before the entities
    /// they point at, then vacuums and truncates the write-ahead log so no old page stays in
    /// either file. The schema version, update state and state history stay; none holds user text.
    /// An error may come after the rows went, so the caller must not claim it worked and may call
    /// again: [`DbError::LogInUse`] means old pages remain until a reader ends.
    pub fn forget_everything(&self) -> Result<(), DbError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM agenda_deps; DELETE FROM goal_steps; DELETE FROM memories;
             DELETE FROM outcome_notes; DELETE FROM agenda; DELETE FROM grants;
             DELETE FROM memory_audit; DELETE FROM entities; DELETE FROM goals;
             DELETE FROM facts; DELETE FROM aliases; DELETE FROM places; DELETE FROM triggers;
             DELETE FROM episodes; DELETE FROM latency_log; DELETE FROM undo_log;
             DELETE FROM tasks;",
        )?;
        tx.commit()?;
        self.conn.execute_batch("VACUUM")?;
        if self.truncate_log()? {
            Ok(())
        } else {
            Err(DbError::LogInUse)
        }
    }
}

#[cfg(test)]
pub(super) mod fixtures {
    use super::*;

    /// Bytes standing in for a sealed value, which no shipped code can write yet.
    pub const OPAQUE: &[u8] = b"OPAQUE-SEALED-BLOB";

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

    use super::fixtures::{OPAQUE, alias, fact};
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

    proptest! {
        #[test]
        fn a_value_that_needs_sealing_is_refused_and_written_nowhere(
            value in "\\PC{0,40}",
            negative in any::<bool>(),
        ) {
            let mem = Memory::open_in_memory().unwrap();
            let key = Label::new("default_project_dir");
            let e = mem.fact_set(&key, &value, FactSource::Asked).unwrap_err();
            prop_assert!(matches!(e, DbError::NeedsSealing));
            let e = mem
                .alias_learn(&Label::new("folder"), &value, &value, negative)
                .unwrap_err();
            prop_assert!(matches!(e, DbError::NeedsSealing));
            prop_assert_eq!(count(&mem, "facts"), 0);
            prop_assert_eq!(count(&mem, "aliases"), 0);
        }
    }

    #[test]
    fn the_refusal_carries_no_value() {
        let mem = Memory::open_in_memory().unwrap();
        let e = mem
            .fact_set(&Label::new("k"), "Mom's number", FactSource::Asked)
            .unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains("Mom"), "{shown}");
        assert!(shown.contains("not wired"), "{shown}");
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
        assert!(mem.forget_everything().is_err());
        reader.execute_batch("COMMIT").unwrap();
        mem.forget_everything().unwrap();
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
        mem.forget_everything().unwrap();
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
