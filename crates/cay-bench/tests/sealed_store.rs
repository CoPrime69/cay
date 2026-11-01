//! The sealed store on the real backend: DPAPI, AES-GCM, SHA-256 and Credential Manager. Credentials
//! go under a unique test name and are deleted, whatever the test's result.
#![cfg(windows)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use cay_core::memory::seal::{DATA_KEY_NAME, LOOKUP_KEY_NAME};
use cay_core::memory::{FactSource, Label, Memory, NewAlias, Reading, Sealer};
use cay_core::router::normalise::Lexicon;
use cay_platform::{Crypto, PlatformError, Result, Secret, Secrets};
use cay_platform_windows::{WinCrypto, WinSecrets};

/// Keeps Cay's credential names under one test's own prefix.
struct TestCredentials {
    prefix: String,
    real: WinSecrets,
}

impl TestCredentials {
    fn new(test: &str) -> Arc<TestCredentials> {
        Arc::new(TestCredentials {
            prefix: format!("CayTest/{test}-{}/", std::process::id()),
            real: WinSecrets,
        })
    }
    fn name(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }
}

impl Secrets for TestCredentials {
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        self.real.get(&self.name(name))
    }
    fn put(&self, name: &str, s: &Secret) -> Result<()> {
        self.real.put(&self.name(name), s)
    }
    fn delete(&self, name: &str) -> Result<()> {
        self.real.delete(&self.name(name))
    }
}

impl Drop for TestCredentials {
    fn drop(&mut self) {
        for name in [DATA_KEY_NAME, LOOKUP_KEY_NAME] {
            let _ = self.real.delete(&self.name(name));
        }
    }
}

fn temp_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cay-sealed-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn in_file(path: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read(path)
        .unwrap_or_default()
        .windows(needle.len())
        .any(|w| w == needle)
}

const KEY: Label = Label::new("k");

/// Credential Manager can lose a write or answer "not found" while another thread writes, so these
/// tests take turns; `Memory` is built for the rarer case of another program doing it.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn values_are_nowhere_plain_and_forgetting_removes_the_credentials_first() {
    let _turn = one_at_a_time();
    let dir = temp_dir("plain");
    let path = dir.join("cay.db");
    let creds = TestCredentials::new("plain");
    let open = |now| Memory::open_sealed(&path, Arc::new(WinCrypto), creds.clone(), now).unwrap();
    let u = open(1);
    let lex = Lexicon::default();
    u.mem
        .fact_set(&u.sealer, &KEY, "marker-fact-value", FactSource::Asked, 1)
        .unwrap();
    let id = u
        .mem
        .alias_learn(
            &u.sealer,
            &lex,
            &NewAlias {
                kind: &Label::new("folder"),
                spoken: "markerspoken",
                target: "marker-target",
                negative: false,
            },
            1,
        )
        .unwrap();
    for file in [path.clone(), dir.join("cay.db-wal")] {
        for needle in ["marker-fact-value", "markerspoken", "marker-target"] {
            assert!(!in_file(&file, needle.as_bytes()), "{needle} in {file:?}");
        }
    }
    drop(u);

    let mut u = open(2);
    assert!(u.started_fresh.is_none());
    let Some(Reading::Value(v)) = u.mem.fact_value(&u.sealer, &KEY).unwrap() else {
        panic!("the fact should open after a restart");
    };
    assert_eq!(&*v, "marker-fact-value");
    assert!(u.mem.alias_value(&u.sealer, id).unwrap().is_some());

    let old = creds.get(DATA_KEY_NAME).unwrap().unwrap();
    u.mem.forget_everything(&mut u.sealer).unwrap();
    assert_ne!(creds.get(DATA_KEY_NAME).unwrap().unwrap(), old);
    drop(u);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_deleted_credential_starts_fresh_and_keeps_the_old_file() {
    let _turn = one_at_a_time();
    let dir = temp_dir("fresh");
    let path = dir.join("cay.db");
    let creds = TestCredentials::new("fresh");
    let open = |now| Memory::open_sealed(&path, Arc::new(WinCrypto), creds.clone(), now).unwrap();
    let u = open(1);
    u.mem
        .fact_set(&u.sealer, &KEY, "old", FactSource::Asked, 1)
        .unwrap();
    drop(u);
    creds.delete(DATA_KEY_NAME).unwrap();
    let u = open(2);
    assert_eq!(u.started_fresh, Some(dir.join("cay.db.nokey-2")));
    assert!(dir.join("cay.db.nokey-2").is_file());
    assert!(u.mem.known().unwrap().facts.is_empty());
    drop(u);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_credential_that_does_not_open_moves_nothing_and_opens_once_it_is_back() {
    let _turn = one_at_a_time();
    let dir = temp_dir("denied");
    let path = dir.join("cay.db");
    let creds = TestCredentials::new("denied");
    let u = Memory::open_sealed(&path, Arc::new(WinCrypto), creds.clone(), 1).unwrap();
    u.mem
        .fact_set(&u.sealer, &KEY, "old", FactSource::Asked, 1)
        .unwrap();
    drop(u);
    let good = creds.get(DATA_KEY_NAME).unwrap().unwrap();
    creds
        .put(DATA_KEY_NAME, &Secret(b"not wrapped".to_vec()))
        .unwrap();
    let got = Memory::open_sealed(&path, Arc::new(WinCrypto), creds.clone(), 2);
    assert!(matches!(
        got,
        Err(cay_core::memory::DbError::Keys(PlatformError::Denied))
    ));
    assert!(path.is_file() && !dir.join("cay.db.nokey-2").exists());
    creds.put(DATA_KEY_NAME, &good).unwrap();
    let u = Memory::open_sealed(&path, Arc::new(WinCrypto), creds.clone(), 3).unwrap();
    assert!(matches!(
        u.mem.fact_value(&u.sealer, &KEY).unwrap(),
        Some(Reading::Value(_))
    ));
    drop(u);
    let _ = std::fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct MapSecrets(Mutex<HashMap<String, Secret>>);

impl Secrets for MapSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }
    fn put(&self, name: &str, s: &Secret) -> Result<()> {
        self.0.lock().unwrap().insert(name.into(), s.clone());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<()> {
        let gone = self.0.lock().unwrap().remove(name);
        gone.map(|_| ()).ok_or(PlatformError::NotFound)
    }
}

/// HMAC-SHA256 of "mom" under thirty-two 0x0b bytes, from Python's `hmac` module.
const HMAC_MOM: &str = "e629023f4699dd8b484f72f50eac0d9d1bb2e47440c73c5ca4dfb862c8ed86d8";

#[test]
fn the_lookup_hash_is_standard_hmac_sha256() {
    let crypto = WinCrypto;
    let secrets = MapSecrets::default();
    let wrap = |bytes: &[u8]| Secret(crypto.protect(bytes).unwrap());
    secrets.put(DATA_KEY_NAME, &wrap(&[1; 32])).unwrap();
    secrets.put(LOOKUP_KEY_NAME, &wrap(&[0x0b; 32])).unwrap();
    let mut sealer = Sealer::new(Arc::new(WinCrypto), Arc::new(secrets));
    sealer.unlock().unwrap();
    let hash = sealer.lookup_hash("mom").unwrap();
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, HMAC_MOM);
}
