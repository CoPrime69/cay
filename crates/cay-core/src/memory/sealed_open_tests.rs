//! The store and its keys together: first start, a lost key, and "forget everything" under crashes.

use cay_platform::fakes::{FakeCrypto, FakeSecrets};

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::known::fixtures::{alias, sealer};
use super::seal::{DATA_KEY_NAME, LOOKUP_KEY_NAME};
use super::test_dir::TestDir;
use super::*;
use super::{Label, NewAlias};

const K: Label = Label::new("k");

/// The credential store, able to fail only the second key's delete, and to do what Credential
/// Manager does while another writer is busy: say a credential is gone when it is not, and lose a
/// write it said was done. A delete can also say "not found" and leave the credential there.
#[derive(Default)]
struct Store {
    inner: FakeSecrets,
    lookup_delete_fails: AtomicBool,
    false_misses: AtomicU32,
    lost_writes: AtomicU32,
    deletes_lie: AtomicBool,
}

fn take_one(n: &AtomicU32) -> bool {
    n.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
        .is_ok()
}

impl Secrets for Store {
    fn get(&self, name: &str) -> cay_platform::Result<Option<cay_platform::Secret>> {
        if take_one(&self.false_misses) {
            return Ok(None);
        }
        self.inner.get(name)
    }
    fn put(&self, name: &str, s: &cay_platform::Secret) -> cay_platform::Result<()> {
        if take_one(&self.lost_writes) {
            return Ok(());
        }
        self.inner.put(name, s)
    }
    fn delete(&self, name: &str) -> cay_platform::Result<()> {
        if self.deletes_lie.load(Ordering::Relaxed) {
            return Err(PlatformError::NotFound);
        }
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

#[test]
fn a_credential_that_reads_as_gone_for_a_moment_is_not_a_lost_key() {
    let f = Fixture::new();
    f.with_a_fact();
    let store = f.secrets.inner.state().store.clone();
    f.secrets.false_misses.store(2, Ordering::Relaxed);
    let u = f.open(2).unwrap();
    assert!(u.started_fresh.is_none());
    assert!(!f.dir.path().join("cay.db.nokey-2").exists());
    assert!(matches!(
        u.mem.fact_value(&u.sealer, &K).unwrap(),
        Some(Reading::Value(_))
    ));
    assert_eq!(f.secrets.inner.state().store, store);
}

#[test]
fn a_key_whose_write_was_lost_is_written_again_before_anything_is_sealed_with_it() {
    let f = Fixture::new();
    f.secrets.lost_writes.store(1, Ordering::Relaxed);
    let u = f.open(1).unwrap();
    assert!(f.has_key(DATA_KEY_NAME) && f.has_key(LOOKUP_KEY_NAME));
    u.mem
        .fact_set(&u.sealer, &K, "secret-value", FactSource::Asked, 1)
        .unwrap();
    drop(u);
    let u = f.open(2).unwrap();
    assert!(matches!(
        u.mem.fact_value(&u.sealer, &K).unwrap(),
        Some(Reading::Value(_))
    ));
}

#[test]
fn a_key_that_cannot_be_written_stops_the_open() {
    let f = Fixture::new();
    f.secrets.lost_writes.store(u32::MAX, Ordering::Relaxed);
    assert!(matches!(f.open(1), Err(DbError::Keys(_))));
}

#[test]
fn forgetting_replaces_a_key_whose_delete_said_not_found_and_left_it() {
    let f = Fixture::new();
    f.with_a_fact();
    let mut u = f.open(2).unwrap();
    let old = f.secrets.inner.state().store.clone();
    f.secrets.deletes_lie.store(true, Ordering::Relaxed);
    u.mem.forget_everything(&mut u.sealer).unwrap();
    let new = f.secrets.inner.state().store.clone();
    assert_ne!(new[DATA_KEY_NAME], old[DATA_KEY_NAME]);
    assert_ne!(new[LOOKUP_KEY_NAME], old[LOOKUP_KEY_NAME]);
}

#[test]
fn a_key_that_will_not_open_moves_nothing_and_the_store_opens_once_it_does() {
    for name in [DATA_KEY_NAME, LOOKUP_KEY_NAME] {
        let f = Fixture::new();
        f.with_a_fact();
        let store = f.secrets.inner.state().store.clone();
        f.secrets.inner.state().store.insert(
            name.to_string(),
            cay_platform::Secret(b"not wrapped".to_vec()),
        );
        assert!(matches!(
            f.open(2),
            Err(DbError::Keys(PlatformError::Denied))
        ));
        assert!(f.path().is_file());
        assert!(!f.dir.path().join("cay.db.nokey-2").exists());
        assert!(f.has_key(DATA_KEY_NAME) && f.has_key(LOOKUP_KEY_NAME));
        // DPAPI is back: nothing was lost.
        f.secrets.inner.state().store = store;
        let u = f.open(3).unwrap();
        assert!(u.started_fresh.is_none());
        let Some(Reading::Value(v)) = u.mem.fact_value(&u.sealer, &K).unwrap() else {
            panic!("the value should open");
        };
        assert_eq!(&*v, "secret-value");
    }
}

#[test]
fn the_user_can_choose_a_new_memory_over_one_whose_key_does_not_open() {
    let f = Fixture::new();
    f.with_a_fact();
    f.secrets.inner.state().store.insert(
        DATA_KEY_NAME.to_string(),
        cay_platform::Secret(b"not wrapped".to_vec()),
    );
    assert!(f.open(2).is_err());
    let u = Memory::start_fresh(&f.path(), f.crypto.clone(), f.secrets.clone(), 3).unwrap();
    assert_eq!(u.started_fresh, Some(f.dir.path().join("cay.db.nokey-3")));
    assert!(u.mem.known().unwrap().facts.is_empty());
    drop(u);
    assert!(f.open(4).unwrap().started_fresh.is_none());
}

#[test]
fn a_store_in_memory_with_a_key_that_will_not_open_writes_no_credential() {
    let f = Fixture::new();
    let blocked = f.dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    let junk = cay_platform::Secret(b"not wrapped".to_vec());
    f.secrets
        .inner
        .state()
        .store
        .insert(DATA_KEY_NAME.to_string(), junk.clone());
    let u = Memory::open_sealed(&blocked, f.crypto.clone(), f.secrets.clone(), 2).unwrap();
    assert!(matches!(u.opened, Opened::InMemory(_)));
    assert!(u.sealer.is_unlocked());
    assert_eq!(f.secrets.inner.state().store[DATA_KEY_NAME], junk);
}

#[test]
fn a_lost_lookup_key_keeps_the_data_key_so_the_old_file_still_opens() {
    let f = Fixture::new();
    f.with_a_fact();
    let data = f.secrets.inner.state().store[DATA_KEY_NAME].clone();
    f.secrets.inner.state().store.remove(LOOKUP_KEY_NAME);
    let u = f.open(5).unwrap();
    let moved = u.started_fresh.clone().unwrap();
    assert_eq!(f.secrets.inner.state().store[DATA_KEY_NAME], data);
    let (old, _) = Memory::open(&moved).unwrap();
    assert!(matches!(
        old.fact_value(&u.sealer, &K).unwrap(),
        Some(Reading::Value(_))
    ));
}

#[test]
fn setting_aside_never_replaces_an_older_set_aside_file() {
    let f = Fixture::new();
    f.with_a_fact();
    let older = f.dir.path().join("cay.db.nokey-5");
    std::fs::write(&older, b"older").unwrap();
    let moved = set_aside(&f.path(), 5).unwrap();
    assert_eq!(moved, f.dir.path().join("cay.db.nokey-6"));
    assert_eq!(std::fs::read(&older).unwrap(), b"older");
}

#[test]
fn a_log_that_will_not_move_puts_the_file_back() {
    let f = Fixture::new();
    f.with_a_fact();
    std::fs::write(f.dir.path().join("cay.db-wal"), b"w").unwrap();
    // A folder at the second log's new name makes its rename fail, after the others moved.
    std::fs::write(f.dir.path().join("cay.db-shm"), b"s").unwrap();
    std::fs::create_dir(f.dir.path().join("cay.db.nokey-5-shm")).unwrap();
    assert!(set_aside(&f.path(), 5).is_err());
    assert!(f.path().is_file());
    assert_eq!(
        std::fs::read(f.dir.path().join("cay.db-wal")).unwrap(),
        b"w"
    );
    assert!(!f.dir.path().join("cay.db.nokey-5").exists());
    assert!(!f.dir.path().join("cay.db.nokey-5-wal").exists());
}

#[test]
fn forgetting_removes_files_set_aside_earlier() {
    let f = Fixture::new();
    f.with_a_fact();
    f.secrets.inner.state().store.remove(DATA_KEY_NAME);
    let mut u = f.open(5).unwrap();
    let moved = u.started_fresh.clone().unwrap();
    let wal = f.dir.path().join("cay.db.nokey-5-wal");
    std::fs::write(&wal, b"w").unwrap();
    let other = f.dir.path().join("cay.db.notes");
    std::fs::write(&other, b"x").unwrap();
    u.mem.forget_everything(&mut u.sealer).unwrap();
    assert!(!moved.exists() && !wal.exists());
    assert!(other.exists(), "only the set-aside files go");
}

#[test]
fn a_forget_cut_short_stays_marked_when_the_credential_store_fails_at_next_start() {
    let f = Fixture::new();
    f.with_a_fact();
    {
        // A crash after the mark, before the first key went.
        let u = f.open(2).unwrap();
        u.mem
            .conn
            .execute(
                "INSERT INTO update_state (k, v) VALUES ('forgetting', '1')",
                [],
            )
            .unwrap();
    }
    f.secrets.inner.log.fail_next("delete", PlatformError::Busy);
    assert!(f.open(3).is_err());
    let u = f.open(4).unwrap();
    assert!(!u.mem.forget_interrupted().unwrap());
    assert!(u.mem.known().unwrap().facts.is_empty());
}

#[test]
fn reading_a_value_without_the_keys_says_locked_not_unreadable() {
    let f = Fixture::new();
    f.with_a_fact();
    let mut u = f.open(2).unwrap();
    let id = u
        .mem
        .alias_learn(
            &u.sealer,
            &crate::router::normalise::Lexicon::default(),
            &NewAlias {
                kind: &Label::new("folder"),
                spoken: "mom",
                target: "t",
                negative: false,
            },
            1,
        )
        .unwrap();
    u.sealer.lock();
    assert!(matches!(
        u.mem.fact_value(&u.sealer, &K),
        Err(DbError::Locked)
    ));
    assert!(matches!(
        u.mem.alias_value(&u.sealer, id),
        Err(DbError::Locked)
    ));
    assert_eq!(u.sealer.unreadable(), 0);
}
