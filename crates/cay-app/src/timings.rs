//! The timing log: how long each step took, in `timings.jsonl` in Cay's data folder, and the table
//! `cay timings` makes of it. Off unless Cay starts with `--timings on`. A row has the skill's name and
//! times only, never what the user said, typed or saw.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Past this size the log starts again, and one older file is kept.
const MAX_BYTES: u64 = 1024 * 1024;
/// The row for the router model's time, which belongs to no skill.
const ROUTER: &str = "(router)";

/// One step, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// Seconds since 1970.
    pub at: u64,
    pub skill: String,
    /// Finding the target and checking the step may run.
    pub look: u64,
    /// Waiting for the user or another task.
    pub wait: u64,
    pub act: u64,
    /// Checking that it worked.
    pub check: u64,
    pub ok: bool,
}

pub fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

pub fn file(data: &Path) -> PathBuf {
    data.join("timings.jsonl")
}

/// Adds a row. A log that can't be written changes nothing else, so its error is dropped.
pub fn log(file: &Path, row: Row) {
    let _ = append(file, &row);
}

pub fn log_route(file: &Path, took: Duration, ok: bool) {
    log(
        file,
        Row {
            skill: ROUTER.into(),
            act: ms(took),
            ok,
            ..Row::default()
        },
    );
}

fn append(file: &Path, row: &Row) -> io::Result<()> {
    if fs::metadata(file).is_ok_and(|m| m.len() > MAX_BYTES) {
        fs::rename(file, file.with_extension("old.jsonl"))?;
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let row = serde_json::to_string(&Row { at, ..row.clone() })?;
    let mut f = OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(f, "{row}")
}

/// The middle and the slow end (90th percentile) of some times.
fn spread(times: &mut [u64]) -> (u64, u64) {
    times.sort_unstable();
    let last = times.len().saturating_sub(1);
    let at = |share: usize| times.get(last * share / 100).copied().unwrap_or(0);
    (at(50), at(90))
}

/// Prints one line a skill. Rows that don't read, as after a power cut, are left out.
pub fn table(file: &Path, out: &mut impl Write) -> io::Result<()> {
    let log = match fs::File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return writeln!(
                out,
                "No timings yet. Start Cay with --timings on and use it."
            );
        }
        Err(e) => return Err(e),
    };
    let mut skills: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    for line in BufReader::new(log).lines() {
        if let Ok(row) = serde_json::from_str::<Row>(&line?) {
            skills.entry(row.skill.clone()).or_default().push(row);
        }
    }
    writeln!(
        out,
        "{:<24} {:>5} {:>6} {:>15} {:>15} {:>15}",
        "milliseconds, mid/slow", "runs", "failed", "look", "act", "check"
    )?;
    for (skill, rows) in &skills {
        let of = |pick: fn(&Row) -> u64| {
            let (mid, slow) = spread(&mut rows.iter().map(pick).collect::<Vec<_>>());
            format!("{mid}/{slow}")
        };
        writeln!(
            out,
            "{skill:<24} {:>5} {:>6} {:>15} {:>15} {:>15}",
            rows.len(),
            rows.iter().filter(|r| !r.ok).count(),
            of(|r| r.look),
            of(|r| r.act),
            of(|r| r.check),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_starts_again_when_full_and_the_table_skips_broken_rows() {
        let dir = std::env::temp_dir().join(format!("cay-timings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let f = file(&dir);
        let table = || {
            let mut out = Vec::new();
            table(&f, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert!(table().contains("No timings yet"));
        for act in [10, 30, 20] {
            let skill = "app.open".into();
            log(
                &f,
                Row {
                    skill,
                    act,
                    ok: act != 30,
                    ..Row::default()
                },
            );
        }
        let mut text = fs::read_to_string(&f).unwrap();
        text.push_str("{\"at\":1,\"ski\n");
        fs::write(&f, &text).unwrap();
        let shown = table();
        let row: Vec<&str> = shown.lines().nth(1).unwrap().split_whitespace().collect();
        assert_eq!(row, ["app.open", "3", "1", "0/0", "20/20", "0/0"]);

        fs::write(&f, vec![b'\n'; MAX_BYTES as usize + 1]).unwrap();
        log_route(&f, Duration::from_millis(7), true);
        assert!(fs::metadata(&f).unwrap().len() < 200);
        assert!(dir.join("timings.old.jsonl").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
