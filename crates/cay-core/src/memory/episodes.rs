//! The action history on the store: one `episodes` row per finished task. A row holds ids, counts,
//! fixed names and timings; it has no field that can hold what the user said, typed or read.

use rusqlite::types::Type;
use rusqlite::{Row, params};

use cay_skill_api::ids::{AliasId, SkillId};

use super::latency::label;
use super::{DbError, Label, Memory};

/// The most rows kept, and how long one is kept: whichever leaves fewer.
const MAX_ROWS: i64 = 500;
const MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// One finished task. Times are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeRow {
    pub started: i64,
    pub skill: SkillId,
    /// The aliases it used, by id only.
    pub alias_ids: Vec<AliasId>,
    pub outcome: Label,
    pub steps: u32,
    pub ms_to_action: Option<u32>,
    pub ms_total: Option<u32>,
    /// How many cards it showed.
    pub gates: u32,
    pub undone: bool,
}

impl Memory {
    /// Adds a row and returns its id. A skill id that is not dotted identifiers is refused, since
    /// free text must not reach this table through it.
    pub fn episode_add(&self, row: &EpisodeRow) -> Result<i64, DbError> {
        if !row.skill.is_well_formed() {
            return Err(DbError::BadSkillId);
        }
        let ids: Vec<i64> = row.alias_ids.iter().map(|a| a.0).collect();
        // A list of integers always serialises.
        let ids = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "INSERT INTO episodes (started, skill, alias_ids, outcome, steps, ms_to_action, ms_total,
                                   gates, undone)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.started,
                &*row.skill.0,
                ids,
                row.outcome,
                row.steps,
                row.ms_to_action,
                row.ms_total,
                row.gates,
                row.undone,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The newest `limit` rows, newest first, with their ids.
    pub fn episodes_recent(&self, limit: u32) -> Result<Vec<(i64, EpisodeRow)>, DbError> {
        let rows = self
            .conn
            .prepare(
                "SELECT id, started, skill, alias_ids, outcome, steps, ms_to_action, ms_total, gates,
                        undone
                 FROM episodes ORDER BY started DESC, id DESC LIMIT ?1",
            )?
            .query_map([limit], read_row)?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Marks a task undone; whether its row was there.
    pub fn episode_undone(&self, id: i64) -> Result<bool, DbError> {
        let n = self
            .conn
            .execute("UPDATE episodes SET undone = 1 WHERE id = ?1", [id])?;
        Ok(n > 0)
    }

    /// Drops rows over 30 days old at `now`, then all but the newest 500; how many went.
    pub fn episodes_prune(&self, now: i64) -> Result<usize, DbError> {
        let old = self.conn.execute(
            "DELETE FROM episodes WHERE started < ?1",
            [now.saturating_sub(MAX_AGE_MS)],
        )?;
        let over = self.conn.execute(
            "DELETE FROM episodes WHERE id NOT IN
                 (SELECT id FROM episodes ORDER BY started DESC, id DESC LIMIT ?1)",
            [MAX_ROWS],
        )?;
        Ok(old + over)
    }
}

fn read_row(r: &Row<'_>) -> rusqlite::Result<(i64, EpisodeRow)> {
    let ids: String = r.get(3)?;
    let ids: Vec<i64> = serde_json::from_str(&ids)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, Type::Text, Box::new(e)))?;
    let row = EpisodeRow {
        started: r.get(1)?,
        skill: SkillId(r.get::<_, String>(2)?.into()),
        alias_ids: ids.into_iter().map(AliasId).collect(),
        outcome: label(r, 4)?,
        steps: r.get(5)?,
        ms_to_action: r.get(6)?,
        ms_total: r.get(7)?,
        gates: r.get(8)?,
        undone: r.get(9)?,
    };
    Ok((r.get(0)?, row))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn row(started: i64) -> EpisodeRow {
        EpisodeRow {
            started,
            skill: SkillId("whatsapp.send".into()),
            alias_ids: vec![AliasId(1), AliasId(9)],
            outcome: Label::new("done"),
            steps: 2,
            ms_to_action: Some(40),
            ms_total: None,
            gates: 1,
            undone: false,
        }
    }

    fn any_row() -> impl Strategy<Value = EpisodeRow> {
        (
            any::<i64>(),
            "[a-z][a-z0-9_]{0,8}(\\.[a-z][a-z0-9_]{0,8}){0,2}",
            proptest::collection::vec(any::<i64>(), 0..6),
            proptest::sample::select(vec!["done", "failed", "cancelled"]),
            (any::<u32>(), any::<u32>()),
            (any::<Option<u32>>(), any::<Option<u32>>(), any::<bool>()),
        )
            .prop_map(
                |(started, skill, ids, outcome, (steps, gates), (act, total, undone))| EpisodeRow {
                    started,
                    skill: SkillId(skill.into()),
                    alias_ids: ids.into_iter().map(AliasId).collect(),
                    outcome: Label::new(outcome),
                    steps,
                    ms_to_action: act,
                    ms_total: total,
                    gates,
                    undone,
                },
            )
    }

    proptest! {
        #[test]
        fn a_row_reads_back_as_written(r in any_row()) {
            let mem = Memory::open_in_memory().unwrap();
            let id = mem.episode_add(&r).unwrap();
            prop_assert_eq!(mem.episodes_recent(1).unwrap(), vec![(id, r)]);
        }

        /// Any text with a character no skill id has is refused, and nothing is stored.
        #[test]
        fn free_text_as_a_skill_id_is_refused(said in "zq[a-z]{1,8}[ ,'A-Z][a-zA-Z ]{0,12}") {
            let mem = Memory::open_in_memory().unwrap();
            let mut r = row(1);
            r.skill = SkillId(said.as_str().into());
            let e = mem.episode_add(&r).unwrap_err();
            prop_assert!(matches!(e, DbError::BadSkillId));
            let shown = format!("{e} {e:?}");
            prop_assert!(!shown.contains(&said));
            prop_assert!(mem.episodes_recent(1).unwrap().is_empty());
        }
    }

    #[test]
    fn rows_come_newest_first_up_to_the_limit() {
        let mem = Memory::open_in_memory().unwrap();
        for t in [5, 9, 7] {
            mem.episode_add(&row(t)).unwrap();
        }
        let got: Vec<i64> = mem
            .episodes_recent(2)
            .unwrap()
            .iter()
            .map(|(_, r)| r.started)
            .collect();
        assert_eq!(got, [9, 7]);
    }

    #[test]
    fn undoing_marks_only_that_row() {
        let mem = Memory::open_in_memory().unwrap();
        let a = mem.episode_add(&row(1)).unwrap();
        let b = mem.episode_add(&row(2)).unwrap();
        assert!(mem.episode_undone(a).unwrap());
        assert!(!mem.episode_undone(99).unwrap());
        let rows = mem.episodes_recent(2).unwrap();
        assert_eq!(rows[0].0, b);
        assert!(!rows[0].1.undone);
        assert!(rows[1].1.undone);
    }

    #[test]
    fn pruning_drops_old_rows_then_all_but_the_newest_500() {
        let mem = Memory::open_in_memory().unwrap();
        let now = MAX_AGE_MS * 2;
        mem.episode_add(&row(now - MAX_AGE_MS - 1)).unwrap();
        let at_the_limit = mem.episode_add(&row(now - MAX_AGE_MS)).unwrap();
        assert_eq!(mem.episodes_prune(now).unwrap(), 1);
        assert_eq!(mem.episodes_recent(9).unwrap()[0].0, at_the_limit);
        for i in 1..=500 {
            mem.episode_add(&row(now - MAX_AGE_MS + i)).unwrap();
        }
        // 501 rows: the oldest goes, and the next oldest stays.
        assert_eq!(mem.episodes_prune(now).unwrap(), 1);
        let rows = mem.episodes_recent(1000).unwrap();
        assert_eq!(rows.len(), 500);
        assert_eq!(rows.last().unwrap().1.started, now - MAX_AGE_MS + 1);
    }
}
