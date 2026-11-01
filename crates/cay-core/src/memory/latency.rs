//! The latency log: one row per command with its block times, the state and tier it ran in, the
//! backend and the input mode. The row type has no field that can hold text the user said, typed
//! or read: names are [`Label`]s, which only a string literal can make.

use std::borrow::Cow;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Row, params};

use super::{DbError, Memory};

/// A fixed name chosen in code, such as a path, state, tier or backend name. Only a
/// `&'static str` makes one, so a label cannot carry a transcript, a recipient or a file path.
///
/// ```compile_fail
/// let said = String::from("message Mom");
/// let _ = cay_core::memory::Label::new(&said);
/// ```
///
/// ```compile_fail
/// let _ = cay_core::memory::Label::from(String::from("message Mom"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label(Cow<'static, str>);

impl Label {
    pub const fn new(name: &'static str) -> Self {
        Label(Cow::Borrowed(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ToSql for Label {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        self.as_str().to_sql()
    }
}

/// Reads back a label Cay wrote. Private, so outside code still has only [`Label::new`].
pub(super) fn label(r: &Row<'_>, i: usize) -> rusqlite::Result<Label> {
    Ok(Label(Cow::Owned(r.get(i)?)))
}

/// How the command arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Typed,
    /// Push-to-talk.
    Ptt,
    Session,
}

impl InputMode {
    fn as_str(self) -> &'static str {
        match self {
            InputMode::Typed => "typed",
            InputMode::Ptt => "ptt",
            InputMode::Session => "session",
        }
    }
}

impl ToSql for InputMode {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for InputMode {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "typed" => Ok(InputMode::Typed),
            "ptt" => Ok(InputMode::Ptt),
            "session" => Ok(InputMode::Session),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

/// One command's timings. `ts` is Unix milliseconds; block times are milliseconds and `None` for a
/// block the command skipped (no speech on a typed command, no router on a rules hit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatencyRow {
    pub ts: i64,
    pub path: Label,
    pub state: Label,
    pub tier: Label,
    pub backend: Label,
    pub input: InputMode,
    pub ms_stt: Option<u32>,
    pub ms_l0: Option<u32>,
    pub ms_route: Option<u32>,
    pub ms_dispatch: Option<u32>,
    pub ms_to_action: u32,
    /// The end of turn held dispatch back.
    pub held: bool,
    pub aborted: bool,
    /// Whether a speculative route was used; `None` when none was started.
    pub spec_hit: Option<bool>,
}

/// Time to action for one path over a window, by the nearest-rank method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStats {
    pub path: Label,
    pub count: u32,
    pub p50: u32,
    pub p95: u32,
}

impl Memory {
    pub fn latency_add(&self, row: &LatencyRow) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO latency_log (ts, path, state, tier, backend, input, ms_stt, ms_l0, ms_route,
                                      ms_dispatch, ms_to_action, held, aborted, spec_hit)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                row.ts,
                row.path,
                row.state,
                row.tier,
                row.backend,
                row.input,
                row.ms_stt,
                row.ms_l0,
                row.ms_route,
                row.ms_dispatch,
                row.ms_to_action,
                row.held,
                row.aborted,
                row.spec_hit,
            ],
        )?;
        Ok(())
    }

    /// The newest `limit` rows, newest first.
    pub fn latency_recent(&self, limit: u32) -> Result<Vec<LatencyRow>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT ts, path, state, tier, backend, input, ms_stt, ms_l0, ms_route, ms_dispatch,
                    ms_to_action, held, aborted, spec_hit
             FROM latency_log ORDER BY ts DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], read_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// p50 and p95 of `ms_to_action` for each path with rows at or after `since` (Unix
    /// milliseconds), sorted by path. Held and aborted commands count: they are part of what the
    /// user waited for.
    pub fn latency_stats(&self, since: i64) -> Result<Vec<PathStats>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT path, ms_to_action FROM latency_log WHERE ts >= ?1 ORDER BY path, ms_to_action",
        )?;
        let rows: Vec<(Label, u32)> = stmt
            .query_map([since], |r| Ok((label(r, 0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(rows
            .chunk_by(|a, b| a.0 == b.0)
            .map(|group| {
                let sorted: Vec<u32> = group.iter().map(|(_, ms)| *ms).collect();
                path_stats(group[0].0.clone(), &sorted)
            })
            .collect())
    }
}

fn read_row(r: &Row<'_>) -> rusqlite::Result<LatencyRow> {
    Ok(LatencyRow {
        ts: r.get(0)?,
        path: label(r, 1)?,
        state: label(r, 2)?,
        tier: label(r, 3)?,
        backend: label(r, 4)?,
        input: r.get(5)?,
        ms_stt: r.get(6)?,
        ms_l0: r.get(7)?,
        ms_route: r.get(8)?,
        ms_dispatch: r.get(9)?,
        ms_to_action: r.get(10)?,
        held: r.get(11)?,
        aborted: r.get(12)?,
        spec_hit: r.get(13)?,
    })
}

/// `sorted` is non-empty and ascending.
fn path_stats(path: Label, sorted: &[u32]) -> PathStats {
    PathStats {
        path,
        count: u32::try_from(sorted.len()).unwrap_or(u32::MAX),
        p50: percentile(sorted, 50).unwrap_or(0),
        p95: percentile(sorted, 95).unwrap_or(0),
    }
}

/// The `pct`-th percentile of `sorted` (ascending) by nearest rank: the smallest value with at
/// least `pct` percent of the values at or below it, so the result is always one of the values
/// and nothing is interpolated. `None` when `sorted` is empty or `pct` is not in 1..=100.
pub fn percentile<T: Copy>(sorted: &[T], pct: u8) -> Option<T> {
    if !(1..=100).contains(&pct) {
        return None;
    }
    let rank = (sorted.len() * usize::from(pct)).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::test_dir::TestDir;

    const TYPED_RULES: Label = Label::new("typed_rules");
    const PTT_MODEL: Label = Label::new("ptt_model");

    fn row(ts: i64, path: Label, ms_to_action: u32) -> LatencyRow {
        LatencyRow {
            ts,
            path,
            state: Label::new("active"),
            tier: Label::new("gpu1"),
            backend: Label::new("cuda"),
            input: InputMode::Typed,
            ms_stt: None,
            ms_l0: Some(2),
            ms_route: None,
            ms_dispatch: Some(5),
            ms_to_action,
            held: false,
            aborted: false,
            spec_hit: None,
        }
    }

    #[test]
    fn rows_round_trip_through_the_file() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        let a = row(1_000, TYPED_RULES, 70);
        let b = LatencyRow {
            input: InputMode::Session,
            ms_stt: Some(400),
            ms_route: Some(330),
            held: true,
            aborted: true,
            spec_hit: Some(true),
            ..row(2_000, PTT_MODEL, 900)
        };
        let c = LatencyRow {
            input: InputMode::Ptt,
            spec_hit: Some(false),
            ..row(3_000, PTT_MODEL, 800)
        };
        {
            let (mem, _) = Memory::open(&path).unwrap();
            for r in [&a, &b, &c] {
                mem.latency_add(r).unwrap();
            }
        }
        let (mem, _) = Memory::open(&path).unwrap();
        assert_eq!(mem.latency_recent(10).unwrap(), vec![c.clone(), b, a]);
        assert_eq!(mem.latency_recent(1).unwrap(), vec![c]);
    }

    #[test]
    fn input_mode_is_stored_as_text() {
        let mem = Memory::open_in_memory().unwrap();
        for (mode, text) in [
            (InputMode::Typed, "typed"),
            (InputMode::Ptt, "ptt"),
            (InputMode::Session, "session"),
        ] {
            mem.latency_add(&LatencyRow {
                input: mode,
                ..row(0, TYPED_RULES, 1)
            })
            .unwrap();
            let stored: String = mem
                .conn
                .query_row(
                    "SELECT input FROM latency_log ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored, text);
        }
    }

    #[test]
    fn unknown_input_mode_is_an_error_not_a_guess() {
        let mem = Memory::open_in_memory().unwrap();
        mem.conn
            .execute(
                "INSERT INTO latency_log (ts, path, state, tier, backend, input, ms_to_action)
                 VALUES (0, 'p', 's', 't', 'b', 'shouted', 1)",
                [],
            )
            .unwrap();
        assert!(mem.latency_recent(1).is_err());
    }

    #[test]
    fn stats_per_path_over_a_window() {
        let mem = Memory::open_in_memory().unwrap();
        // Outside the window: would drag both percentiles up if counted.
        mem.latency_add(&row(99, TYPED_RULES, 10_000)).unwrap();
        // The first row sits exactly at the window's start.
        for ms in 1..=100 {
            mem.latency_add(&row(99 + i64::from(ms), TYPED_RULES, ms))
                .unwrap();
        }
        // Held and aborted commands count.
        let held = LatencyRow {
            held: true,
            ..row(500, PTT_MODEL, 800)
        };
        let aborted = LatencyRow {
            aborted: true,
            ..row(500, PTT_MODEL, 1_000)
        };
        for r in [
            held,
            aborted,
            row(500, PTT_MODEL, 900),
            row(500, PTT_MODEL, 700),
        ] {
            mem.latency_add(&r).unwrap();
        }
        assert_eq!(
            mem.latency_stats(100).unwrap(),
            vec![
                PathStats {
                    path: PTT_MODEL,
                    count: 4,
                    p50: 800,
                    p95: 1_000
                },
                PathStats {
                    path: TYPED_RULES,
                    count: 100,
                    p50: 50,
                    p95: 95
                },
            ]
        );
        assert!(mem.latency_stats(501).unwrap().is_empty());
    }

    #[test]
    fn nearest_rank_percentiles() {
        let hundred: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&hundred, 50), Some(50));
        assert_eq!(percentile(&hundred, 95), Some(95));
        assert_eq!(percentile(&hundred, 100), Some(100));
        assert_eq!(percentile(&[10, 20, 30, 40], 50), Some(20));
        assert_eq!(percentile(&[10, 20, 30, 40], 95), Some(40));
        assert_eq!(percentile(&[7], 50), Some(7));
        assert_eq!(percentile(&[7], 95), Some(7));
        assert_eq!(percentile(&[1, 2, 3], 1), Some(1));
        assert_eq!(percentile(&[0.5, 1.5], 50), Some(0.5));
        assert_eq!(percentile(&[1, 2, 3], 0), None);
        assert_eq!(percentile(&[1, 2, 3], 101), None);
        assert_eq!(percentile::<u32>(&[], 50), None);
    }
}
