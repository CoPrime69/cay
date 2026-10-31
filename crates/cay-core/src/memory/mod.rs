//! Cay's local store: one SQLite file holding memory, the undo log, the task queue and the
//! latency and state logs (docs/architecture.md, "Storage").

mod latency;
mod migrate;

pub use latency::{InputMode, Label, LatencyRow, PathStats};

use std::fmt;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode};

/// How long the writer waits for another connection's lock; at open, the wait before falling back.
const LOCK_WAIT: Duration = Duration::from_millis(100);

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
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::NewerSchema { found, supported } => write!(
                f,
                "the database was written by a newer Cay (schema {found}; this build reads up to {supported})"
            ),
            DbError::Sqlite(e) => write!(f, "database error: {e}"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::NewerSchema { .. } => None,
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
        migrate::migrate(&mut conn)?;
        Ok(Memory { conn })
    }

    fn open_file(path: &Path) -> Result<Self, DbError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(LOCK_WAIT)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate::migrate(&mut conn)?;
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
    fn in_memory_store_has_the_full_schema() {
        let mem = Memory::open_in_memory().unwrap();
        assert_eq!(names(&mem.conn, "table"), TABLES);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
    }

    #[test]
    fn encrypted_columns_are_blobs() {
        let mem = Memory::open_in_memory().unwrap();
        let mut enc = 0;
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
            }
        }
        assert_eq!(enc, 10);
    }
}
