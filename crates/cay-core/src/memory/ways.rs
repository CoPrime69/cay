//! How goals were reached before, sealed (ADR-0029). One not used for a while is forgotten.

use cay_skill_api::memory::Way;
use rusqlite::params;

use super::{Column, DbError, Memory, RowKey, Sealer, Table};

/// How long a way is kept without being used.
const KEPT_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// How many are kept; the ones used longest ago go first.
const MOST: i64 = 200;

impl Memory {
    pub fn way_add(&self, sealer: &Sealer, way: &Way, now: i64) -> Result<i64, DbError> {
        let mut json = serde_json::to_vec(way)
            .map_err(|e| DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(Box::new(e))))?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM ways WHERE used <= ?1", [now - KEPT_MS])?;
        tx.execute(
            "INSERT INTO ways (record_enc, used) VALUES (x'', ?1)",
            [now],
        )?;
        let id = tx.last_insert_rowid();
        let sealed = sealer.seal(Table::Ways, Column::Record, RowKey::Rowid(id), &json);
        cay_platform::wipe(&mut json);
        tx.execute(
            "UPDATE ways SET record_enc = ?2 WHERE id = ?1",
            params![id, sealed?],
        )?;
        tx.execute(
            "DELETE FROM ways WHERE id NOT IN (SELECT id FROM ways ORDER BY used DESC, id DESC LIMIT ?1)",
            [MOST],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Every way, the last used first. One that does not open is left out.
    pub fn ways(&self, sealer: &Sealer) -> Result<Vec<(i64, Way)>, DbError> {
        if !sealer.is_unlocked() {
            return Err(DbError::Locked);
        }
        let rows: Vec<(i64, Vec<u8>)> = self
            .conn
            .prepare("SELECT id, record_enc FROM ways ORDER BY used DESC, id DESC")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let open = |(id, sealed): (i64, Vec<u8>)| {
            let mut json = sealer.open(Table::Ways, Column::Record, RowKey::Rowid(id), &sealed)?;
            let way = serde_json::from_slice(&json).ok();
            cay_platform::wipe(&mut json);
            Some((id, way?))
        };
        Ok(rows.into_iter().filter_map(open).collect())
    }

    /// Whether it was there.
    pub fn way_delete(&self, id: i64) -> Result<bool, DbError> {
        Ok(self.conn.execute("DELETE FROM ways WHERE id = ?1", [id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use cay_platform::fakes::FakeCrypto;

    use super::*;

    fn way(goal: &str) -> Way {
        Way {
            goal: goal.into(),
            commands: vec!["mute".into()],
            ..Way::default()
        }
    }

    #[test]
    fn ways_come_back_newest_first_and_old_or_too_many_are_dropped() {
        let mem = Memory::open_in_memory().unwrap();
        let sealer = Sealer::session_only(Arc::new(FakeCrypto::default()));
        let goals = |mem: &Memory| -> Vec<String> {
            let all = mem.ways(&sealer).unwrap();
            all.into_iter().map(|(_, w)| w.goal).collect()
        };
        mem.way_add(&sealer, &way("a"), 10).unwrap();
        let b = mem.way_add(&sealer, &way("b"), 20).unwrap();
        assert_eq!(goals(&mem), ["b", "a"]);
        assert!(mem.way_delete(b).unwrap() && !mem.way_delete(b).unwrap());
        mem.way_add(&sealer, &way("c"), 10 + KEPT_MS).unwrap();
        assert_eq!(goals(&mem), ["c"]);
        for i in 0..MOST {
            mem.way_add(&sealer, &way("d"), 20 + KEPT_MS + i).unwrap();
        }
        assert_eq!(goals(&mem).len() as i64, MOST);
        assert!(!goals(&mem).contains(&"c".into()));
    }
}
