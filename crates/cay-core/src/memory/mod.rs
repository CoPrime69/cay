//! Cay's local store: one SQLite file holding memory, the undo log, the task queue and the
//! latency and state logs (docs/architecture.md, "Storage").

mod episodes;
mod known;
mod latency;
mod migrate;

pub use episodes::EpisodeRow;
pub use known::{
    FactSource, Known, KnownAlias, KnownFact, KnownPlace, KnownTrigger, LearnMode, Learning,
};
pub use latency::{InputMode, Label, LatencyRow, PathStats, percentile};

use std::fmt;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode};

/// How long the writer waits for another connection's lock; at open, the wait before falling back.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// A deleted row's bytes are overwritten rather than left in free space (ADR-0025).
const SECURE_DELETE: &str = "PRAGMA secure_delete = ON";

/// The writer connection to the store. One per process, owned by the coordinator thread.
pub struct Memory {
    conn: Connection,
}

/// Where the store ended up after [`Memory::open`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// The file on disk, in WAL mode, migrated to the current schema.
    File,
    /// An in-memory database for this session only; nothing is kept after exit.
    InMemory(Fallback),
}

/// Why the file could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Another connection holds the write lock (usually a second Cay process).
    Locked,
    /// The file or its folder cannot be created or written.
    Unwritable,
}

/// A store error. Messages carry codes and counts only, never row contents.
#[derive(Debug)]
pub enum DbError {
    /// The file was written by a newer Cay; it is left untouched.
    NewerSchema {
        found: u32,
        supported: u32,
    },
    Sqlite(rusqlite::Error),
    /// The value belongs in an encrypted column, and the store's encryption is not wired yet.
    /// Nothing was written.
    NeedsSealing,
    /// An action-history row named a skill by something that is not a skill id. Nothing was
    /// written.
    BadSkillId,
    /// Another connection is reading the write-ahead log, so deleted pages could not be dropped
    /// from it. The rows are gone; try again once that reader ends.
    LogInUse,
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::NewerSchema { found, supported } => write!(
                f,
                "the database was written by a newer Cay (schema {found}; this build reads up to {supported})"
            ),
            DbError::Sqlite(e) => write!(f, "database error: {e}"),
            DbError::NeedsSealing => f.write_str("encryption of this value is not wired yet"),
            DbError::BadSkillId => f.write_str("not a skill id"),
            DbError::LogInUse => f.write_str("a reader is holding the write-ahead log"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::NewerSchema { .. }
            | DbError::NeedsSealing
            | DbError::BadSkillId
            | DbError::LogInUse => None,
            DbError::Sqlite(e) => Some(e),
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        DbError::Sqlite(e)
    }
}

impl Memory {
    /// Opens (creating it and its folder if needed) the file at `path` in WAL mode with
    /// `synchronous=NORMAL` and migrates it forward. When the file is locked or cannot be created
    /// or written, opens an in-memory store instead and says so in [`Opened`]. A file from a newer
    /// build, a corrupt file and any other error are returned, and the file is left as it was.
    pub fn open(path: &Path) -> Result<(Self, Opened), DbError> {
        let why = match path.parent().map(std::fs::create_dir_all) {
            Some(Err(_)) => Fallback::Unwritable,
            _ => match Self::open_file(path) {
                Ok(mem) => return Ok((mem, Opened::File)),
                Err(e) => fallback_for(&e).ok_or(e)?,
            },
        };
        Ok((Self::open_in_memory()?, Opened::InMemory(why)))
    }

    /// A store that lives only as long as this value, with the full schema.
    pub fn open_in_memory() -> Result<Self, DbError> {
        let mut conn = Connection::open_in_memory()?;
        conn.execute_batch(SECURE_DELETE)?;
        migrate::migrate(&mut conn)?;
        Ok(Memory { conn })
    }

    fn open_file(path: &Path) -> Result<Self, DbError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(LOCK_WAIT)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SECURE_DELETE)?;
        // Migrate first, so a file this build refuses is not switched to WAL.
        migrate::migrate(&mut conn)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        Ok(Memory { conn })
    }
}

/// The SQLite errors that mean "use memory for this session" rather than "stop".
fn fallback_for(e: &DbError) -> Option<Fallback> {
    let DbError::Sqlite(e) = e else { return None };
    match e.sqlite_error_code()? {
        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Some(Fallback::Locked),
        ErrorCode::CannotOpen
        | ErrorCode::ReadOnly
        | ErrorCode::PermissionDenied
        | ErrorCode::DiskFull => Some(Fallback::Unwritable),
        _ => None,
    }
}

#[cfg(test)]
pub(crate) mod test_dir {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder under the system temp folder, removed on drop.
    pub struct TestDir(PathBuf);

    impl TestDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("cay-core-test-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TestDir(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_dir::TestDir;
    use super::*;

    const TABLES: &[&str] = &[
        "aliases",
        "episodes",
        "facts",
        "latency_log",
        "places",
        "state_history",
        "tasks",
        "triggers",
        "undo_log",
        "update_state",
    ];
    const INDEXES: &[&str] = &[
        "aliases_lookup",
        "episodes_started",
        "latency_path_ts",
        "triggers_armed",
        "undo_expires",
    ];

    fn names(conn: &Connection, kind: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = ?1 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        stmt.query_map([kind], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn user_version(conn: &Connection) -> u32 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn open_on_empty_folder_creates_every_table_and_index() {
        let dir = TestDir::new();
        let (mem, opened) = Memory::open(&dir.path().join("cay.db")).unwrap();
        assert_eq!(opened, Opened::File);
        assert_eq!(names(&mem.conn, "table"), TABLES);
        assert_eq!(names(&mem.conn, "index"), INDEXES);
    }

    #[test]
    fn both_open_paths_turn_secure_delete_on() {
        let dir = TestDir::new();
        let (file, _) = Memory::open(&dir.path().join("cay.db")).unwrap();
        for mem in [file, Memory::open_in_memory().unwrap()] {
            let on: i64 = mem
                .conn
                .query_row("PRAGMA secure_delete", [], |r| r.get(0))
                .unwrap();
            assert_eq!(on, 1);
        }
    }

    #[test]
    fn open_creates_a_missing_parent_folder() {
        let dir = TestDir::new();
        let path = dir.path().join("Cay").join("cay.db");
        let (_mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::File);
        assert!(path.is_file());
    }

    #[test]
    fn file_is_in_wal_mode_with_normal_sync() {
        let dir = TestDir::new();
        let (mem, _) = Memory::open(&dir.path().join("cay.db")).unwrap();
        let mode: String = mem
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        let sync: i64 = mem
            .conn
            .query_row("PRAGMA synchronous", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(sync, 1, "NORMAL");
    }

    #[test]
    fn user_version_is_the_number_of_migrations() {
        let dir = TestDir::new();
        let (mem, _) = Memory::open(&dir.path().join("cay.db")).unwrap();
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
        assert_eq!(migrate::LATEST, 2);
    }

    #[test]
    fn reopen_is_idempotent_and_keeps_rows() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        {
            let (mem, _) = Memory::open(&path).unwrap();
            mem.conn
                .execute("INSERT INTO update_state (k, v) VALUES ('seq', '7')", [])
                .unwrap();
        }
        let (mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::File);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
        assert_eq!(names(&mem.conn, "table"), TABLES);
        let v: String = mem
            .conn
            .query_row("SELECT v FROM update_state WHERE k = 'seq'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(v, "7");
    }

    #[test]
    fn file_at_version_one_is_migrated_forward() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(migrate::MIGRATIONS[0]).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
        }
        let (mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::File);
        assert_eq!(user_version(&mem.conn), 2);
        assert_eq!(names(&mem.conn, "index"), INDEXES);
    }

    #[test]
    fn newer_schema_is_refused_and_left_untouched() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", migrate::LATEST + 1)
                .unwrap();
        }
        match Memory::open(&path) {
            Err(DbError::NewerSchema { found, supported }) => {
                assert_eq!(found, migrate::LATEST + 1);
                assert_eq!(supported, migrate::LATEST);
            }
            Err(e) => panic!("unexpected error: {e}"),
            Ok(_) => panic!("a newer schema was opened"),
        }
        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), migrate::LATEST + 1);
        assert!(names(&conn, "table").is_empty());
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete", "the journal mode was changed");
    }

    #[test]
    fn corrupt_file_is_an_error_and_left_as_it_was() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        let garbage = vec![7u8; 8192];
        std::fs::write(&path, &garbage).unwrap();

        match Memory::open(&path) {
            Err(DbError::Sqlite(e)) => {
                assert_eq!(e.sqlite_error_code(), Some(ErrorCode::NotADatabase))
            }
            Err(e) => panic!("unexpected error: {e}"),
            Ok((_, opened)) => panic!("a corrupt file was opened as {opened:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), garbage);
    }

    #[test]
    fn failed_migration_leaves_the_file_as_it_was() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        {
            // The last statement of migration 2 will fail, after migration 1 and most of 2 ran.
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE x (a); CREATE INDEX triggers_armed ON x (a);")
                .unwrap();
        }
        assert!(matches!(Memory::open(&path), Err(DbError::Sqlite(_))));
        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), 0);
        assert_eq!(names(&conn, "table"), ["x"]);
    }

    #[test]
    fn locked_file_falls_back_to_memory() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        drop(Memory::open(&path).unwrap());
        let other = Connection::open(&path).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let (mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::InMemory(Fallback::Locked));
        assert_eq!(names(&mem.conn, "table"), TABLES);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
        other.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn uncreatable_path_falls_back_to_memory() {
        let dir = TestDir::new();
        let blocker = dir.path().join("not-a-folder");
        std::fs::write(&blocker, b"x").unwrap();

        let (mem, opened) = Memory::open(&blocker.join("cay.db")).unwrap();
        assert_eq!(opened, Opened::InMemory(Fallback::Unwritable));
        assert_eq!(names(&mem.conn, "table"), TABLES);
    }

    #[test]
    fn read_only_file_falls_back_to_memory() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        drop(Memory::open(&path).unwrap());
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();

        let (mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::InMemory(Fallback::Unwritable));
        assert_eq!(names(&mem.conn, "table"), TABLES);
    }

    #[test]
    fn in_memory_store_has_the_full_schema() {
        let mem = Memory::open_in_memory().unwrap();
        assert_eq!(names(&mem.conn, "table"), TABLES);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
    }

    /// Every TEXT column, each holding a fixed name, an id list or a key chosen in code. A new
    /// TEXT column has to be added here on purpose; one that can hold user text is `_enc` instead.
    const TEXT_COLUMNS: &[&str] = &[
        "aliases.kind",
        "episodes.alias_ids",
        "episodes.outcome",
        "episodes.skill",
        "facts.key",
        "facts.source",
        "latency_log.backend",
        "latency_log.input",
        "latency_log.path",
        "latency_log.state",
        "latency_log.tier",
        "places.app",
        "state_history.from_state",
        "state_history.reason",
        "state_history.to_state",
        "tasks.locks",
        "tasks.state",
        "triggers.kind",
        "undo_log.skill",
        "update_state.k",
        "update_state.v",
    ];

    #[test]
    fn encrypted_columns_are_blobs_and_text_columns_are_known() {
        let mem = Memory::open_in_memory().unwrap();
        let mut enc = 0;
        let mut text = Vec::new();
        for table in TABLES {
            let mut stmt = mem
                .conn
                .prepare("SELECT name, type FROM pragma_table_info(?1)")
                .unwrap();
            let cols: Vec<(String, String)> = stmt
                .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            for (name, ty) in cols {
                if name.ends_with("_enc") {
                    enc += 1;
                    assert_eq!(ty, "BLOB", "{table}.{name}");
                }
                if ty == "TEXT" {
                    text.push(format!("{table}.{name}"));
                }
            }
        }
        assert_eq!(enc, 10);
        text.sort();
        assert_eq!(text, TEXT_COLUMNS);
    }
}
