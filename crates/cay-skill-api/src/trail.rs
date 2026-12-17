//! The debug log: what Cay heard, chose and did, a line at a time, for whoever is fixing it. It holds
//! what the user said and what models answered, so it is off unless the user turned it on
//! (docs/architecture.md, "Debug log"), it stays on their PC, and nothing here ever sends it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

/// Files kept, the one being written included.
const KEEP: usize = 20;
/// A file stops growing here: something repeats itself, and the start says why.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The longest a note gets, in characters.
const MAX_CHARS: usize = 4000;

static TRAIL: OnceLock<Trail> = OnceLock::new();

struct Trail {
    file: Mutex<File>,
    /// The local date and time, as `2026-12-17 14:31:02.123`.
    clock: fn() -> String,
}

/// Starts a file for this run in `folder` and returns where it is. Notes before this go nowhere.
pub fn start(folder: &Path, clock: fn() -> String) -> io::Result<PathBuf> {
    let (path, trail) = open(folder, clock)?;
    let _ = TRAIL.set(trail);
    Ok(path)
}

/// Writes a line if the log is on. `what` runs only then. `kind` is one word, with the part of Cay it
/// comes from first: `planner.answer`.
pub fn note(kind: &str, what: impl FnOnce() -> String) {
    if let Some(trail) = TRAIL.get() {
        trail.write(kind, &what());
    }
}

/// Whether the log is on, for a note that takes work to put together.
pub fn on() -> bool {
    TRAIL.get().is_some()
}

fn open(folder: &Path, clock: fn() -> String) -> io::Result<(PathBuf, Trail)> {
    fs::create_dir_all(folder)?;
    // Their names sort by time.
    let ours = |p: &PathBuf| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with("cay-") && name.ends_with(".log")
    };
    let mut old: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(ours)
        .collect();
    old.sort();
    for p in old.iter().rev().skip(KEEP - 1) {
        let _ = fs::remove_file(p);
    }
    let name = clock().replace(' ', "_").replace([':', '.'], "-");
    let path = folder.join(format!("cay-{name}.log"));
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    let file = Mutex::new(file);
    Ok((path, Trail { file, clock }))
}

impl Trail {
    /// A log that can't be written changes nothing else, so its error is dropped.
    fn write(&self, kind: &str, what: &str) {
        let now = (self.clock)();
        let time = now.split_once(' ').map_or(now.as_str(), |(_, t)| t);
        let line = format!("{time}  {kind:<16}  {}\n", one_line(what));
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if file.metadata().is_ok_and(|m| m.len() < MAX_BYTES) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// One note is one line, so the file can be searched.
fn one_line(what: &str) -> String {
    let mut out = String::new();
    for c in what.trim().chars().take(MAX_CHARS) {
        match c {
            '\n' => out.push_str(" | "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    if what.trim().chars().nth(MAX_CHARS).is_some() {
        out.push_str(" ...");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("cay-trail-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn clock() -> String {
        "2026-12-17 14:31:02.123".into()
    }

    #[test]
    fn a_note_is_one_line_with_its_time() {
        let d = temp("line");
        let (path, trail) = open(&d, clock).unwrap();
        trail.write("hear.text", "open\r\nchrome ");
        trail.write("route", &"x".repeat(MAX_CHARS + 1));
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "14:31:02.123  hear.text         open | chrome");
        assert!(lines[1].ends_with("x ..."));
        assert_eq!(lines.len(), 2);
        assert_eq!(path.file_name().unwrap(), "cay-2026-12-17_14-31-02-123.log");
        drop(trail);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_the_newest_logs_stay_and_other_files_are_left_alone() {
        let d = temp("keep");
        fs::create_dir_all(&d).unwrap();
        for n in 10..40 {
            fs::write(d.join(format!("cay-2026-01-{n}.log")), "").unwrap();
        }
        fs::write(d.join("mine.txt"), "").unwrap();
        let (path, trail) = open(&d, clock).unwrap();
        drop(trail);
        assert_eq!(fs::read_dir(&d).unwrap().count(), KEEP + 1);
        assert!(path.exists() && d.join("mine.txt").exists());
        assert!(d.join("cay-2026-01-39.log").exists());
        assert!(!d.join("cay-2026-01-20.log").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_note_with_the_log_off_is_never_put_together() {
        // No test turns the shared one on.
        assert!(!on());
        note("any", || panic!("the log is off"));
    }
}
