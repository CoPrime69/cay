//! The store and its keys together: first start, a lost key, and "forget everything" under crashes.

use cay_platform::fakes::{FakeCrypto, FakeSecrets};

use std::sync::atomic::{AtomicBool, Ordering};

use super::known::fixtures::{alias, sealer};
use super::seal::{DATA_KEY_NAME, LOOKUP_KEY_NAME};
use super::test_dir::TestDir;
use super::*;

const K: Label = Label::new("k");

/// The credential store, able to fail only the second key's delete.
#[derive(Default)]
struct Store {
    inner: FakeSecrets,
    lookup_delete_fails: AtomicBool,
}

impl Secrets for Store {
    fn get(&self, name: &str) -> cay_platform::Result<Option<cay_platform::Secret>> {
        self.inner.get(name)
    }
    fn put(&self, name: &str, s: &cay_platform::Secret) -> cay_platform::Result<()> {
        self.inner.put(name, s)
    }
    fn delete(&self, name: &str) -> cay_platform::Result<()> {
        if name == LOOKUP_KEY_NAME && self.lookup_delete_fails.swap(false, Ordering::Relaxed) {
            return Err(PlatformError::Busy);
        }
        self.inner.delete(name)
    }
}

struct Fixture {
    dir: TestDir,
    crypto: Arc<FakeCrypto>,
    secrets: Arc<Store>,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            dir: TestDir::new(),
            crypto: Arc::default(),
            secrets: Arc::default(),
        }
    }
    fn path(&self) -> PathBuf {
        self.dir.path().join("cay.db")
    }
    fn open(&self, now: i64) -> Result<Unlocked, DbError> {
        Memory::open_sealed(&self.path(), self.crypto.clone(), self.secrets.clone(), now)
    }
    fn with_a_fact(&self) {
        let u = self.open(1).unwrap();
        u.mem
            .fact_set(&u.sealer, &K, "secret-value", FactSource::Asked, 1)
            .unwrap();
    }
    fn has_key(&self, name: &str) -> bool {
        self.secrets.inner.state().store.contains_key(name)
    }
    /// A forget cut short after the data key went: the rows are still in the file.
    fn forget_until_the_lookup_key_fails(&self, u: &mut Unlocked) {
        self.secrets
            .lookup_delete_fails
            .store(true, Ordering::Relaxed);
        assert!(u.mem.forget_everything(&mut u.sealer).is_err());
    }
}

#[test]
fn first_start_makes_both_keys_and_a_restart_reads_the_value() {
    let f = Fixture::new();
    f.with_a_fact();
    assert!(f.has_key(DATA_KEY_NAME) && f.has_key(LOOKUP_KEY_NAME));
    let u = f.open(2).unwrap();
    assert!(u.started_fresh.is_none());
    let Some(Reading::Value(v)) = u.mem.fact_value(&u.sealer, &K).unwrap() else {
        panic!("the value should open");
    };
    assert_eq!(&*v, "secret-value");
}

#[test]
fn a_missing_key_keeps_the_old_file_and_starts_fresh_and_says_so_once() {
    for name in [DATA_KEY_NAME, LOOKUP_KEY_NAME] {
        let f = Fixture::new();
        f.with_a_fact();
        f.secrets.inner.state().store.remove(name);
        let u = f.open(77).unwrap();
        let moved = u.started_fresh.clone().unwrap();
        assert_eq!(moved, f.dir.path().join("cay.db.nokey-77"));
        assert!(moved.is_file());
        assert_eq!(u.opened, Opened::File);
        assert!(u.mem.known().unwrap().facts.is_empty());
        u.mem
            .fact_set(&u.sealer, &K, "new", FactSource::Asked, 2)
            .unwrap();
        drop(u);
        let u = f.open(78).unwrap();
        assert!(u.started_fresh.is_none());
        assert!(matches!(
            u.mem.fact_value(&u.sealer, &K).unwrap(),
            Some(Reading::Value(_))
        ));
    }
    assert_eq!(
        MEMORY_KEY_MISSING,
        "I couldn't unlock my memory, so I've started a new one. The old file is kept in the data folder."
    );
}

#[test]
fn a_log_left_beside_the_file_moves_with_it() {
    let f = Fixture::new();
    f.with_a_fact();
    std::fs::write(f.dir.path().join("cay.db-shm"), b"x").unwrap();
    let moved = set_aside(&f.path(), 5).unwrap();
    assert!(moved.is_file());
    assert!(f.dir.path().join("cay.db.nokey-5-shm").is_file());
    assert!(!f.dir.path().join("cay.db-shm").exists());
}

#[test]
fn a_missing_key_beside_an_empty_store_just_makes_a_new_one() {
    let f = Fixture::new();
    drop(f.open(1).unwrap());
    f.secrets.inner.state().store.remove(LOOKUP_KEY_NAME);
    let kept = f.secrets.inner.state().store[DATA_KEY_NAME].clone();
    let u = f.open(2).unwrap();
    assert!(u.started_fresh.is_none());
    assert!(f.has_key(LOOKUP_KEY_NAME));
    assert_eq!(f.secrets.inner.state().store[DATA_KEY_NAME], kept);
}

#[test]
fn a_credential_store_failure_stops_and_leaves_the_file_alone() {
    let f = Fixture::new();
    f.with_a_fact();
    f.secrets.inner.log.fail_next("get", PlatformError::Busy);
    assert!(matches!(f.open(2), Err(DbError::Keys(PlatformError::Busy))));
    assert!(!f.dir.path().join("cay.db.nokey-2").exists());
    assert!(f.path().is_file());
}

#[test]
fn a_store_in_memory_with_no_keys_writes_no_credential() {
    let f = Fixture::new();
    // A folder where the file should be cannot be opened: the store falls back to memory.
    let blocked = f.dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    let u = Memory::open_sealed(&blocked, f.crypto.clone(), f.secrets.clone(), 2).unwrap();
    assert!(matches!(u.opened, Opened::InMemory(_)));
    assert!(u.sealer.is_unlocked());
    assert!(f.secrets.inner.state().store.is_empty());
}

#[test]
fn forgetting_deletes_the_keys_before_any_row_and_a_retry_finishes_with_new_keys() {
    let f = Fixture::new();
    f.with_a_fact();
    let mut u = f.open(2).unwrap();
    let old = f.secrets.inner.state().store[DATA_KEY_NAME].clone();
    f.forget_until_the_lookup_key_fails(&mut u);
    assert!(!f.has_key(DATA_KEY_NAME));
    assert_eq!(u.mem.known().unwrap().facts.len(), 1);
    u.mem.forget_everything(&mut u.sealer).unwrap();
    assert!(u.mem.known().unwrap().facts.is_empty());
    assert_ne!(f.secrets.inner.state().store[DATA_KEY_NAME], old);
    assert!(u.sealer.is_unlocked());
}

#[test]
fn a_failed_first_delete_changes_nothing() {
    let f = Fixture::new();
    f.with_a_fact();
    let mut u = f.open(2).unwrap();
    f.secrets.inner.log.fail_next("delete", PlatformError::Busy);
    assert!(u.mem.forget_everything(&mut u.sealer).is_err());
    assert!(matches!(
        u.mem.fact_value(&u.sealer, &K).unwrap(),
        Some(Reading::Value(_))
    ));
    assert!(!u.mem.forget_interrupted().unwrap());
}

#[test]
fn a_crash_midway_through_forgetting_is_finished_at_next_start_and_nothing_opens() {
    let f = Fixture::new();
    f.with_a_fact();
    let mut u = f.open(2).unwrap();
    f.forget_until_the_lookup_key_fails(&mut u);
    let sealed: Vec<u8> = u
        .mem
        .conn
        .query_row("SELECT value_enc FROM facts", [], |r| r.get(0))
        .unwrap();
    drop(u);
    assert!(!f.has_key(DATA_KEY_NAME));
    let u = f.open(3).unwrap();
    assert!(u.started_fresh.is_none());
    assert!(u.mem.known().unwrap().facts.is_empty());
    assert!(!u.mem.forget_interrupted().unwrap());
    assert!(
        u.sealer
            .open(Table::Facts, Column::Value, RowKey::Key("k"), &sealed)
            .is_none()
    );
}

#[test]
fn every_table_with_a_sealed_column_counts_as_needing_the_keys() {
    let mem = Memory::open_in_memory().unwrap();
    let tables: Vec<String> = mem
        .conn
        .prepare(
            "SELECT DISTINCT m.name FROM sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table' AND c.name LIKE '%\\_enc' ESCAPE '\\' ORDER BY 1",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut listed: Vec<&str> = SEALED_TABLES.to_vec();
    listed.sort_unstable();
    assert_eq!(tables, listed);
    assert!(!mem.has_sealed_rows().unwrap());
    alias(&mem, 1, "folder", false);
    assert!(mem.has_sealed_rows().unwrap());
}

#[test]
fn forgetting_empties_the_personal_tables_too() {
    let mem = Memory::open_in_memory().unwrap();
    mem.conn
        .execute_batch(
            "INSERT INTO entities (id, uid, kind, name_enc, name_hash, created, updated)
                 VALUES (1, x'01', 'person', x'00', x'00', 1, 1);
             INSERT INTO memories (uid, subject_id, meta_enc, text_enc, source, status, created, updated)
                 VALUES (x'02', 1, x'00', x'00', 'told', 'active', 1, 1);
             INSERT INTO memory_audit (ts, tbl, row_uid, op, source)
                 VALUES (1, 'memories', x'02', 'create', 'you');
             INSERT INTO outcome_notes (uid, text_enc, entity_ids, created)
                 VALUES (x'03', x'00', '[1]', 1);
             INSERT INTO grants (uid, scope_hash, scope_enc, mode, context, created)
                 VALUES (x'04', x'00', x'00', 'read', 'goal', 1);",
        )
        .unwrap();
    mem.forget_everything(&mut sealer()).unwrap();
    for table in [
        "entities",
        "memories",
        "memory_audit",
        "outcome_notes",
        "grants",
    ] {
        let n: i64 = mem
            .conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
}

#[test]
fn a_key_that_no_longer_opens_beside_an_empty_store_is_replaced() {
    let f = Fixture::new();
    drop(f.open(1).unwrap());
    f.secrets.inner.state().store.insert(
        DATA_KEY_NAME.to_string(),
        cay_platform::Secret(b"not wrapped".to_vec()),
    );
    let u = f.open(2).unwrap();
    assert!(u.sealer.is_unlocked() && u.started_fresh.is_none());
}
