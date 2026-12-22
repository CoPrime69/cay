//! Cay's local store: one SQLite file holding memory, the undo log, the task queue and the
//! latency and state logs (docs/architecture.md, "Storage").

mod episodes;
mod known;
mod latency;
mod migrate;
pub mod seal;
mod undo;
mod ways;

pub use episodes::EpisodeRow;
pub use known::{
    FactSource, Known, KnownAlias, KnownFact, KnownPlace, KnownTrigger, LearnMode, Learning,
    NewAlias,
};
pub use latency::{InputMode, Label, LatencyRow, PathStats, percentile};
pub use seal::{Column, Plain, Reading, RowKey, Sealer, Table};
pub use undo::Undoable;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cay_platform::{Crypto, PlatformError, Secrets};
use rusqlite::{Connection, ErrorCode};

/// How long the writer waits for another connection's lock; at open, the wait before falling back.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The writer connection to the store. One per process, owned by the coordinator thread.
pub struct Memory {
    pub(crate) conn: Connection,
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
    /// No key is held (Dormant): take the one-use key path. Nothing was written.
    Locked,
    /// A key is gone from the credential store.
    KeyMissing,
    /// The credential store or the OS's encryption failed, or a key did not open (`Denied`); the
    /// keys may be fine at the next try.
    Keys(PlatformError),
    /// A name with no words in it cannot be looked up. Nothing was written.
    EmptyName,
    /// An action-history row named a skill by something that is not a skill id. Nothing was
    /// written.
    BadSkillId,
    /// Another connection is reading the write-ahead log, so deleted pages could not be dropped
    /// from it. The rows are gone; try again once that reader ends.
    LogInUse,
    /// A file set aside after a lost key could not be removed. The rows are gone; try again.
    SetAsideInUse,
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::NewerSchema { found, supported } => write!(
                f,
                "the database was written by a newer Cay (schema {found}; this build reads up to {supported})"
            ),
            DbError::Sqlite(e) => write!(f, "database error: {e}"),
            DbError::Locked => f.write_str("the store's keys are not held"),
            DbError::KeyMissing => f.write_str("a key of the store is missing"),
            DbError::Keys(e) => write!(f, "key or encryption error: {e:?}"),
            DbError::EmptyName => f.write_str("the name has no words"),
            DbError::BadSkillId => f.write_str("not a skill id"),
            DbError::LogInUse => f.write_str("a reader is holding the write-ahead log"),
            DbError::SetAsideInUse => f.write_str("a file set aside earlier could not be removed"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::NewerSchema { .. }
            | DbError::Locked
            | DbError::KeyMissing
            | DbError::Keys(_)
            | DbError::EmptyName
            | DbError::BadSkillId
            | DbError::LogInUse
            | DbError::SetAsideInUse => None,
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
        set_connection_rules(&conn)?;
        migrate::migrate(&mut conn)?;
        Ok(Memory { conn })
    }

    fn open_file(path: &Path) -> Result<Self, DbError> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(LOCK_WAIT)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        set_connection_rules(&conn)?;
        // Migrate first, so a file this build refuses is not switched to WAL.
        migrate::migrate(&mut conn)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        Ok(Memory { conn })
    }
}

/// What the user sees once, after a store whose key is gone was set aside.
pub const MEMORY_KEY_MISSING: &str = "I couldn't unlock my memory, so I've started a new one. The old file is kept in the data folder.";

/// What the user sees when a key is there and does not open: [`Memory::open_sealed`] moved nothing,
/// this session keeps nothing, and the next start tries again. [`Memory::start_fresh`] is their way
/// out.
pub const MEMORY_KEY_DENIED: &str = "I can't unlock my memory right now, so I won't keep anything this session. Your memory is safe, and I'll try again next time.";

/// Tables with `_enc` columns: a row in any of them needs the keys.
const SEALED_TABLES: &[&str] = &[
    "facts",
    "aliases",
    "places",
    "undo_log",
    "tasks",
    "triggers",
    "entities",
    "memories",
    "outcome_notes",
    "goals",
    "goal_steps",
    "agenda",
    "grants",
    "ways",
];

/// How many more times a key that reads as gone beside sealed rows is read, and the wait between.
/// While another program writes a credential, Credential Manager can answer "not found" for one that
/// is there, and acting on that would part the user from their memory.
const MISSING_KEY_READS: u32 = 5;
const MISSING_KEY_WAIT: Duration = Duration::from_millis(100);

/// The store and its keys, ready for use.
#[derive(Debug)]
pub struct Unlocked {
    pub mem: Memory,
    pub sealer: Sealer,
    pub opened: Opened,
    /// Where the old file went when its key was gone: show [`MEMORY_KEY_MISSING`], once.
    pub started_fresh: Option<PathBuf>,
}

impl fmt::Debug for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Memory(..)")
    }
}

impl Memory {
    /// Opens the store and its keys, making the keys on first start. `now` is Unix milliseconds. A
    /// key that is gone while sealed rows exist sets the file aside as `<name>.nokey-<now>` and
    /// starts a new store, keeping a key that still opens, so nothing that could be read is lost. A
    /// key that is there and does not open while sealed rows exist returns
    /// `DbError::Keys(Denied)` and touches nothing: show [`MEMORY_KEY_DENIED`] and run this session
    /// in memory. A forget that a crash interrupted is finished here. A store in memory never
    /// writes a credential: with no keys it uses a session key, so the file it could not open is
    /// not orphaned by new ones.
    pub fn open_sealed(
        path: &Path,
        crypto: Arc<dyn Crypto>,
        secrets: Arc<dyn Secrets>,
        now: i64,
    ) -> Result<Unlocked, DbError> {
        let (mem, opened) = Self::open(path)?;
        let mut sealer = Sealer::new(crypto.clone(), secrets);
        let done = |mem, sealer, opened, started_fresh| {
            Ok(Unlocked {
                mem,
                sealer,
                opened,
                started_fresh,
            })
        };
        if opened != Opened::File {
            return match sealer.unlock() {
                Ok(()) => done(mem, sealer, opened, None),
                Err(DbError::KeyMissing | DbError::Keys(PlatformError::Denied)) => {
                    done(mem, Sealer::session_only(crypto), opened, None)
                }
                Err(e) => Err(e),
            };
        }
        if mem.forget_interrupted()? {
            mem.forget_everything(&mut sealer)?;
            return done(mem, sealer, opened, None);
        }
        let denied = match sealer.unlock() {
            Ok(()) => return done(mem, sealer, opened, None),
            Err(DbError::KeyMissing) => false,
            Err(DbError::Keys(PlatformError::Denied)) => true,
            Err(e) => return Err(e),
        };
        if !mem.has_sealed_rows()? {
            sealer.create_missing_keys()?;
            return done(mem, sealer, opened, None);
        }
        if denied {
            return Err(DbError::Keys(PlatformError::Denied));
        }
        for _ in 0..MISSING_KEY_READS {
            std::thread::sleep(MISSING_KEY_WAIT);
            match sealer.unlock() {
                Ok(()) => return done(mem, sealer, opened, None),
                Err(DbError::KeyMissing) => {}
                Err(e) => return Err(e),
            }
        }
        // Closing checkpoints the log, so normally the one file moves.
        drop(mem);
        Self::begin_again(path, crypto, sealer, now)
    }

    /// The user chose a new memory over one whose key does not open. No connection to `path` may be
    /// open. The file is set aside as a lost key's is, and the keys that do not open are replaced,
    /// which cannot be undone.
    pub fn start_fresh(
        path: &Path,
        crypto: Arc<dyn Crypto>,
        secrets: Arc<dyn Secrets>,
        now: i64,
    ) -> Result<Unlocked, DbError> {
        Self::begin_again(path, crypto.clone(), Sealer::new(crypto, secrets), now)
    }

    fn begin_again(
        path: &Path,
        crypto: Arc<dyn Crypto>,
        mut sealer: Sealer,
        now: i64,
    ) -> Result<Unlocked, DbError> {
        let Ok(moved) = set_aside(path, now) else {
            return Ok(Unlocked {
                mem: Self::open_in_memory()?,
                sealer: Sealer::session_only(crypto),
                opened: Opened::InMemory(Fallback::Unwritable),
                started_fresh: None,
            });
        };
        let (mem, opened) = Self::open(path)?;
        sealer.create_missing_keys()?;
        Ok(Unlocked {
            mem,
            sealer,
            opened,
            started_fresh: Some(moved),
        })
    }

    /// "Forget everything" reaches the files set aside after a lost key too: their rows still show
    /// counts and times, and a key that was kept may still open them until the forget deletes it.
    pub(super) fn remove_set_aside_files(&self) -> Result<(), DbError> {
        let Some(path) = self.conn.path().filter(|p| !p.is_empty()).map(Path::new) else {
            return Ok(());
        };
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(());
        };
        let prefix = format!("{}{SET_ASIDE}", name.to_string_lossy());
        let entries = std::fs::read_dir(dir).map_err(|_| DbError::SetAsideInUse)?;
        for entry in entries {
            let entry = entry.map_err(|_| DbError::SetAsideInUse)?;
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                std::fs::remove_file(entry.path()).map_err(|_| DbError::SetAsideInUse)?;
            }
        }
        Ok(())
    }

    fn has_sealed_rows(&self) -> Result<bool, DbError> {
        for table in SEALED_TABLES {
            let any: bool = self.conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {table})"),
                [],
                |r| r.get(0),
            )?;
            if any {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// What a set-aside file's name has after the store's, before the time.
const SET_ASIDE: &str = ".nokey-";

/// Renames the file and any log beside it, which must never meet a new file of the old name. A
/// rename replaces what it lands on, so this steps past an older set-aside file. If a log will not
/// move, everything goes back, so a file and its log are never parted.
fn set_aside(path: &Path, now: i64) -> std::io::Result<PathBuf> {
    let with = |base: &Path, suffix: &str| {
        let mut name = base.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let mut at = now;
    while with(path, &format!("{SET_ASIDE}{at}")).exists() {
        at += 1;
    }
    let moved = with(path, &format!("{SET_ASIDE}{at}"));
    std::fs::rename(path, &moved)?;
    let mut done = vec![(moved.clone(), path.to_owned())];
    for side in ["-wal", "-shm"] {
        let old = with(path, side);
        if !old.exists() {
            continue;
        }
        let new = with(&moved, side);
        if let Err(e) = std::fs::rename(&old, &new) {
            for (from, to) in done.iter().rev() {
                let _ = std::fs::rename(from, to);
            }
            return Err(e);
        }
        done.push((new, old));
    }
    Ok(moved)
}

/// Set before migrating: inside a transaction `foreign_keys` is a no-op. Both last only as long as
/// the connection.
fn set_connection_rules(conn: &Connection) -> Result<(), DbError> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    Ok(())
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
        "agenda",
        "agenda_deps",
        "aliases",
        "entities",
        "episodes",
        "facts",
        "goal_steps",
        "goals",
        "grants",
        "latency_log",
        "memories",
        "memory_audit",
        "outcome_notes",
        "places",
        "state_history",
        "tasks",
        "triggers",
        "undo_log",
        "update_state",
        "ways",
    ];
    const INDEXES: &[&str] = &[
        "agenda_status",
        "aliases_lookup",
        "entities_lookup",
        "episodes_started",
        "grants_key",
        "latency_path_ts",
        "memories_subject",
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
        assert_eq!(migrate::LATEST, 4);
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
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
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
        "agenda.source",
        "agenda.status",
        "aliases.kind",
        "entities.kind",
        "episodes.alias_ids",
        "episodes.outcome",
        "episodes.skill",
        "facts.key",
        "facts.source",
        "goal_steps.kind",
        "goal_steps.side_effect",
        "goal_steps.state",
        "goals.entity_ids",
        "goals.state",
        "grants.context",
        "grants.mode",
        "latency_log.backend",
        "latency_log.input",
        "latency_log.path",
        "latency_log.state",
        "latency_log.tier",
        "memories.source",
        "memories.status",
        "memory_audit.op",
        "memory_audit.source",
        "memory_audit.tbl",
        "outcome_notes.entity_ids",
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
        assert_eq!(enc, 24);
        text.sort();
        assert_eq!(text, TEXT_COLUMNS);
    }

    fn pragma(conn: &Connection, name: &str) -> i64 {
        conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn both_open_paths_turn_on_foreign_keys_and_secure_delete() {
        let dir = TestDir::new();
        let (file, opened) = Memory::open(&dir.path().join("cay.db")).unwrap();
        assert_eq!(opened, Opened::File);
        for conn in [&file.conn, &Memory::open_in_memory().unwrap().conn] {
            assert_eq!(pragma(conn, "foreign_keys"), 1);
            assert_eq!(pragma(conn, "secure_delete"), 1);
        }
    }

    /// A file as a build with two migrations leaves it: WAL mode, version 2, rows in the tables
    /// migration 3 touches or points at.
    fn file_at_version_two(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))
            .unwrap();
        for sql in &migrate::MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute_batch(
            "INSERT INTO aliases (id, kind, spoken_enc, spoken_norm_hash, target_enc, created)
                 VALUES (7, 'app', x'01', x'02', x'03', 1);
             INSERT INTO facts (key, value_enc, source, created, updated)
                 VALUES ('k', x'04', 'asked', 1, 1);
             INSERT INTO episodes (id, started, skill, alias_ids, outcome, steps, gates)
                 VALUES (8, 1, 's', '[]', 'done', 1, 0);
             INSERT INTO triggers (id, kind, cond_enc, action_enc, restores_state, created)
                 VALUES (9, 'at', x'05', x'06', 0, 1);",
        )
        .unwrap();
    }

    #[test]
    fn a_file_at_version_two_with_rows_is_migrated_and_keeps_them() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        file_at_version_two(&path);

        let (mem, opened) = Memory::open(&path).unwrap();
        assert_eq!(opened, Opened::File);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
        assert_eq!(names(&mem.conn, "table"), TABLES);
        assert_eq!(names(&mem.conn, "index"), INDEXES);
        let row: (Vec<u8>, Vec<u8>, Option<i64>) = mem
            .conn
            .query_row(
                "SELECT spoken_enc, target_enc, entity_id FROM aliases WHERE id = 7",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, (vec![1], vec![3], None));
        let value: Vec<u8> = mem
            .conn
            .query_row("SELECT value_enc FROM facts WHERE key = 'k'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(value, [4]);
        let check: String = mem
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        let dangling: i64 = mem
            .conn
            .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(dangling, 0);
    }

    #[test]
    fn rows_still_in_the_log_of_a_crashed_build_survive_migration_three() {
        let dir = TestDir::new();
        let (from, to) = (dir.path().join("from.db"), dir.path().join("cay.db"));
        file_at_version_two(&from);
        // Copied while the writer is open and has not checkpointed: what a crash leaves.
        let writer = Connection::open(&from).unwrap();
        writer
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 INSERT INTO facts (key, value_enc, source, created, updated)
                     VALUES ('in_log', x'07', 'asked', 1, 1);",
            )
            .unwrap();
        let log = |p: &Path| p.with_extension("db-wal");
        assert!(std::fs::metadata(log(&from)).unwrap().len() > 0);
        std::fs::copy(&from, &to).unwrap();
        std::fs::copy(log(&from), log(&to)).unwrap();

        let (mem, opened) = Memory::open(&to).unwrap();
        assert_eq!(opened, Opened::File);
        assert_eq!(user_version(&mem.conn), migrate::LATEST);
        let value: Vec<u8> = mem
            .conn
            .query_row(
                "SELECT value_enc FROM facts WHERE key = 'in_log'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(value, [7]);
    }

    #[test]
    fn a_failed_migration_three_leaves_version_two_as_it_was() {
        let dir = TestDir::new();
        let path = dir.path().join("cay.db");
        file_at_version_two(&path);
        // Migration 3's last table will collide, after everything before it ran.
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE memory_audit (x);")
            .unwrap();

        assert!(matches!(Memory::open(&path), Err(DbError::Sqlite(_))));

        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), 2);
        let columns: i64 = conn
            .query_row(
                "SELECT count(*) FROM pragma_table_info('aliases') WHERE name = 'entity_id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(columns, 0, "the ALTER was kept");
        assert!(!names(&conn, "table").contains(&"entities".to_string()));
        let kept: i64 = conn
            .query_row("SELECT count(*) FROM aliases", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 1);
    }

    #[test]
    fn shipped_migrations_are_never_edited() {
        // FNV-1a of each shipped migration's text.
        let fnv = |s: &str| {
            s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
        };
        assert_eq!(fnv(migrate::MIGRATIONS[0]), 0xe0729aee23d0e6bb);
        assert_eq!(fnv(migrate::MIGRATIONS[1]), 0xc2f55283f7572d73);
    }

    #[test]
    fn the_nullability_of_every_sealed_column_is_fixed() {
        let mem = Memory::open_in_memory().unwrap();
        let mut stmt = mem
            .conn
            .prepare(
                "SELECT m.name || '.' || c.name FROM sqlite_master m, pragma_table_info(m.name) c
                 WHERE m.type = 'table' AND substr(c.name, -4) = '_enc' AND c.\"notnull\" = 0
                 ORDER BY 1",
            )
            .unwrap();
        let nullable: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        // Every other sealed column, the shipped ones included, stays NOT NULL.
        assert_eq!(
            nullable,
            [
                "agenda.notes_enc",
                "entities.attrs_enc",
                "goal_steps.result_enc",
                "memories.value_enc",
                "places.account_enc",
                "tasks.card_enc",
            ]
        );
    }

    /// One row in each table with a foreign key: entity 1, goal 2, agenda 3 and 4, memory 5,
    /// alias 7, episode 8, trigger 9, note 10.
    fn linked_rows() -> Memory {
        let mem = Memory::open_in_memory().unwrap();
        mem.conn
            .execute_batch(
                "INSERT INTO entities (id, uid, kind, name_enc, name_hash, created, updated)
                     VALUES (1, x'01', 'person', x'00', x'00', 1, 1);
                 INSERT INTO goals (id, uid, title_enc, state, plan_enc, plan_version, entity_ids,
                                    created, updated, last_active)
                     VALUES (2, x'02', x'00', 'running', x'00', 1, '[1]', 1, 1, 1);
                 INSERT INTO goal_steps (goal_id, n, plan_version, kind, state)
                     VALUES (2, 1, 1, 'ask', 'pending');
                 INSERT INTO triggers (id, kind, cond_enc, action_enc, restores_state, created)
                     VALUES (9, 'at', x'00', x'00', 0, 1);
                 INSERT INTO agenda (id, uid, meta_enc, title_enc, entity_id, goal_id, status,
                                     source, trigger_id, created, updated)
                     VALUES (3, x'03', x'00', x'00', 1, 2, 'open', 'told', 9, 1, 1),
                            (4, x'04', x'00', x'00', NULL, NULL, 'open', 'told', NULL, 1, 1);
                 INSERT INTO agenda_deps (item, needs) VALUES (3, 4);
                 INSERT INTO memories (id, uid, subject_id, meta_enc, text_enc, source, origin_goal,
                                       status, created, updated)
                     VALUES (5, x'05', 1, x'00', x'00', 'told', 2, 'active', 1, 1);
                 INSERT INTO aliases (id, kind, spoken_enc, spoken_norm_hash, target_enc, created,
                                      entity_id)
                     VALUES (7, 'app', x'00', x'00', x'00', 1, 1);
                 INSERT INTO episodes (id, started, skill, alias_ids, outcome, steps, gates)
                     VALUES (8, 1, 's', '[]', 'done', 1, 0);
                 INSERT INTO outcome_notes (id, uid, episode_id, goal_id, text_enc, entity_ids,
                                            created)
                     VALUES (10, x'0a', 8, 2, x'00', '[1]', 1);",
            )
            .unwrap();
        mem
    }

    fn null_count(mem: &Memory, sql: &str) -> i64 {
        mem.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn an_entity_with_memories_cannot_be_deleted_raw() {
        let mem = linked_rows();
        let e = mem.conn.execute("DELETE FROM entities WHERE id = 1", []);
        assert_eq!(
            e.unwrap_err().sqlite_error_code(),
            Some(ErrorCode::ConstraintViolation)
        );
        // Deleted in code: the memories first, and only the links of the rest are lost.
        mem.conn
            .execute_batch(
                "DELETE FROM memories WHERE subject_id = 1; DELETE FROM entities WHERE id = 1;",
            )
            .unwrap();
        assert_eq!(
            null_count(
                &mem,
                "SELECT count(*) FROM aliases WHERE id = 7 AND entity_id IS NULL"
            ),
            1
        );
        assert_eq!(
            null_count(
                &mem,
                "SELECT count(*) FROM agenda WHERE id = 3 AND entity_id IS NULL"
            ),
            1
        );
    }

    #[test]
    fn deleting_a_goal_cascades_its_steps_and_only_unlinks_the_rest() {
        let mem = linked_rows();
        mem.conn
            .execute("DELETE FROM goals WHERE id = 2", [])
            .unwrap();
        assert_eq!(null_count(&mem, "SELECT count(*) FROM goal_steps"), 0);
        for sql in [
            "SELECT count(*) FROM memories WHERE id = 5 AND origin_goal IS NULL",
            "SELECT count(*) FROM agenda WHERE id = 3 AND goal_id IS NULL",
            "SELECT count(*) FROM outcome_notes WHERE id = 10 AND goal_id IS NULL",
        ] {
            assert_eq!(null_count(&mem, sql), 1, "{sql}");
        }
    }

    #[test]
    fn other_links_follow_their_delete_rules() {
        let mem = linked_rows();
        mem.conn
            .execute_batch(
                "DELETE FROM episodes WHERE id = 8;
                 DELETE FROM triggers WHERE id = 9;
                 DELETE FROM agenda WHERE id = 4;",
            )
            .unwrap();
        for (sql, want) in [
            (
                "SELECT count(*) FROM outcome_notes WHERE id = 10 AND episode_id IS NULL",
                1,
            ),
            (
                "SELECT count(*) FROM agenda WHERE id = 3 AND trigger_id IS NULL",
                1,
            ),
            ("SELECT count(*) FROM agenda_deps", 0),
        ] {
            assert_eq!(null_count(&mem, sql), want, "{sql}");
        }
        // A link to nothing is refused.
        let e = mem.conn.execute(
            "INSERT INTO memories (uid, subject_id, meta_enc, text_enc, source, status, created, updated)
             VALUES (x'06', 99, x'00', x'00', 'told', 'active', 1, 1)",
            [],
        );
        assert!(e.is_err());
    }

    const PERSONAL_TABLES: &[&str] = &[
        "agenda",
        "agenda_deps",
        "entities",
        "goal_steps",
        "goals",
        "grants",
        "memories",
        "memory_audit",
        "outcome_notes",
        "ways",
    ];

    fn rows(mem: &Memory, table: &str) -> i64 {
        null_count(mem, &format!("SELECT count(*) FROM {table}"))
    }

    #[test]
    fn forgetting_empties_every_personal_table() {
        let mem = linked_rows();
        mem.conn
            .execute_batch(
                "INSERT INTO grants (uid, scope_hash, scope_enc, mode, context, created)
                     VALUES (x'0b', x'01', x'00', 'read', 'goal', 1);
                 INSERT INTO memory_audit (ts, tbl, row_uid, op, source)
                     VALUES (1, 'memories', x'05', 'create', 'you');
                 INSERT INTO ways (record_enc, used) VALUES (x'00', 1);
                 UPDATE memories SET supersedes = id;",
            )
            .unwrap();
        for table in PERSONAL_TABLES {
            assert!(rows(&mem, table) > 0, "{table} starts empty");
        }
        mem.forget_everything(&mut known::fixtures::sealer())
            .unwrap();
        for table in PERSONAL_TABLES {
            assert_eq!(rows(&mem, table), 0, "{table}");
        }
    }

    #[test]
    fn forgetting_deletes_memories_before_the_entities_they_point_at() {
        let mem = linked_rows();
        assert_eq!(pragma(&mem.conn, "foreign_keys"), 1);
        // The order matters: this entity refuses to go while its memory is there.
        assert!(mem.conn.execute("DELETE FROM entities", []).is_err());
        mem.forget_everything(&mut known::fixtures::sealer())
            .unwrap();
        assert_eq!(pragma(&mem.conn, "foreign_keys"), 1);
        assert_eq!(rows(&mem, "memories"), 0);
        assert_eq!(rows(&mem, "entities"), 0);
        let dangling = "SELECT count(*) FROM pragma_foreign_key_check";
        assert_eq!(null_count(&mem, dangling), 0);
    }

    #[test]
    fn a_forget_that_fails_midway_keeps_every_row() {
        let mem = linked_rows();
        // The last delete fails, after all the personal tables have gone.
        mem.conn
            .execute_batch(
                "INSERT INTO tasks VALUES (1, 'held', x'00', 0, x'00', '[]', 1, 1);
                 CREATE TEMP TRIGGER stop BEFORE DELETE ON tasks
                     BEGIN SELECT RAISE(ABORT, 'stopped'); END;",
            )
            .unwrap();
        assert!(
            mem.forget_everything(&mut known::fixtures::sealer())
                .is_err()
        );
        for table in ["memories", "entities", "goals", "goal_steps", "agenda"] {
            assert!(rows(&mem, table) > 0, "{table} was emptied");
        }
    }

    #[test]
    fn uids_and_grant_keys_are_unique() {
        let mem = linked_rows();
        let again = mem.conn.execute(
            "INSERT INTO entities (uid, kind, name_enc, name_hash, created, updated)
             VALUES (x'01', 'person', x'00', x'00', 1, 1)",
            [],
        );
        assert!(again.is_err());
        let grant = "INSERT INTO grants (uid, scope_hash, scope_enc, mode, context, created)
                     VALUES (randomblob(16), x'01', x'00', 'read', 'goal', 1)";
        mem.conn.execute(grant, []).unwrap();
        assert!(mem.conn.execute(grant, []).is_err());
    }
}

#[cfg(test)]
pub(crate) use known::fixtures as known_fixtures;
#[cfg(test)]
mod sealed_open_tests;
