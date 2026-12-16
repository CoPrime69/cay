//! The undo log: what each step that can be taken back did, sealed, so "undo" still works after a
//! restart.

use cay_skill_api::skill::UndoRecord;
use rusqlite::params;

use super::{Column, DbError, Memory, RowKey, Sealer, Table};

/// How long a step can be undone: what Windows keeps in the Recycle Bin by default.
const KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// One step of the latest task that can still be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undoable {
    pub id: i64,
    pub skill: String,
    pub record: UndoRecord,
}

impl Memory {
    /// Logs a step. `task` tells tasks apart across sessions, and a later one is a higher number. Rows
    /// past their time are dropped here.
    pub fn undo_add(
        &self,
        sealer: &Sealer,
        task: i64,
        skill: &str,
        record: &UndoRecord,
        now: i64,
    ) -> Result<i64, DbError> {
        let json = serde_json::to_vec(record)
            .map_err(|e| DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(e))))?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM undo_log WHERE expires <= ?1", [now])?;
        tx.execute(
            "INSERT INTO undo_log (task, skill, record_enc, created, expires) VALUES (?1, ?2, x'', ?3, ?4)",
            params![task, skill, now, now + KEPT_MS],
        )?;
        let id = tx.last_insert_rowid();
        let sealed = sealer.seal(Table::UndoLog, Column::Record, RowKey::Rowid(id), &json)?;
        tx.execute(
            "UPDATE undo_log SET record_enc = ?2 WHERE id = ?1",
            params![id, sealed],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// The latest task's steps that are not undone yet, the last one first. A record that does not open
    /// is left out.
    pub fn undo_latest(&self, sealer: &Sealer, now: i64) -> Result<Vec<Undoable>, DbError> {
        if !sealer.is_unlocked() {
            return Err(DbError::Locked);
        }
        let rows: Vec<(i64, String, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT id, skill, record_enc FROM undo_log
                 WHERE done = 0 AND expires > ?1 AND task =
                     (SELECT max(task) FROM undo_log WHERE done = 0 AND expires > ?1)
                 ORDER BY id DESC",
            )?
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, skill, sealed)| {
                let mut json =
                    sealer.open(Table::UndoLog, Column::Record, RowKey::Rowid(id), &sealed)?;
                let record = serde_json::from_slice(&json).ok();
                cay_platform::wipe(&mut json);
                let record = record?;
                Some(Undoable { id, skill, record })
            })
            .collect())
    }

    pub fn undo_done(&self, id: i64) -> Result<(), DbError> {
        self.conn
            .execute("UPDATE undo_log SET done = 1 WHERE id = ?1", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::SystemTime;

    use cay_platform::fakes::FakeCrypto;

    use super::*;

    fn store() -> (Memory, Sealer) {
        let mem = Memory::open_in_memory().unwrap();
        (mem, Sealer::session_only(Arc::new(FakeCrypto::default())))
    }

    fn made(name: &str) -> UndoRecord {
        UndoRecord::CreatedPath(PathBuf::from(name))
    }

    #[test]
    fn the_latest_task_comes_back_whole_with_its_last_step_first() {
        let (mem, sealer) = store();
        let binned = UndoRecord::RecycledItems {
            items: vec![(PathBuf::from("venv"), SystemTime::now())],
            size: 5,
        };
        mem.undo_add(&sealer, 1, "fs.mkdir", &made("old"), 10)
            .unwrap();
        mem.undo_add(&sealer, 2, "fs.recycle", &binned, 20).unwrap();
        mem.undo_add(&sealer, 2, "fs.zip", &made("a.zip"), 30)
            .unwrap();
        let latest = mem.undo_latest(&sealer, 40).unwrap();
        let got: Vec<_> = latest.iter().map(|u| (&*u.skill, &u.record)).collect();
        assert_eq!(got, [("fs.zip", &made("a.zip")), ("fs.recycle", &binned)]);
    }

    #[test]
    fn a_step_undone_is_not_offered_again_and_the_task_before_it_is() {
        let (mem, sealer) = store();
        mem.undo_add(&sealer, 1, "fs.mkdir", &made("a"), 10)
            .unwrap();
        let id = mem
            .undo_add(&sealer, 2, "fs.mkdir", &made("b"), 10)
            .unwrap();
        mem.undo_done(id).unwrap();
        assert_eq!(mem.undo_latest(&sealer, 20).unwrap()[0].record, made("a"));
    }

    #[test]
    fn a_step_past_its_time_is_gone() {
        let (mem, sealer) = store();
        mem.undo_add(&sealer, 1, "fs.mkdir", &made("a"), 10)
            .unwrap();
        assert!(mem.undo_latest(&sealer, 10 + KEPT_MS).unwrap().is_empty());
        mem.undo_add(&sealer, 2, "fs.mkdir", &made("b"), 10 + KEPT_MS)
            .unwrap();
        let n: i64 = mem
            .conn
            .query_row("SELECT count(*) FROM undo_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn the_paths_are_sealed() {
        let (mem, sealer) = store();
        mem.undo_add(&sealer, 1, "fs.mkdir", &made("secret plans"), 10)
            .unwrap();
        let blob: Vec<u8> = mem
            .conn
            .query_row("SELECT record_enc FROM undo_log", [], |r| r.get(0))
            .unwrap();
        assert!(!blob.windows(6).any(|w| w == b"secret"));
    }
}
