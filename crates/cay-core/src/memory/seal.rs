//! Envelope sealing of the store's `_enc` columns (docs/adr/0025-envelope-encryption.md): a random
//! data key and a lookup key, each wrapped for the current user and kept in the credential store
//! outside `cay.db`, and AES-256-GCM per value, bound to the table, column and row it lives in.

use std::fmt;
use std::io::Read;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use cay_platform::{Crypto, DataKey, PlatformError, Secrets, wipe};

use super::DbError;

pub const DATA_KEY_NAME: &str = "Cay/data_key";
pub const LOOKUP_KEY_NAME: &str = "Cay/lookup_key";

/// How many times a new key is written and read back, and the wait between. While another program
/// writes a credential, Credential Manager can lose a write it reported as done (docs/architecture.md,
/// "Opening with keys"), and a value sealed under a lost key is lost with it.
const KEY_WRITES: u32 = 3;
const KEY_WRITE_WAIT: Duration = Duration::from_millis(50);

/// A table with sealed columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Facts,
    Aliases,
    Entities,
    Memories,
    OutcomeNotes,
    Agenda,
    UndoLog,
    Ways,
}

/// A sealed column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Value,
    Spoken,
    Target,
    Name,
    Attrs,
    Meta,
    Text,
    Title,
    Record,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Facts => "facts",
            Table::Aliases => "aliases",
            Table::Entities => "entities",
            Table::Memories => "memories",
            Table::OutcomeNotes => "outcome_notes",
            Table::Agenda => "agenda",
            Table::UndoLog => "undo_log",
            Table::Ways => "ways",
        }
    }
}

impl Column {
    fn name(self) -> &'static str {
        match self {
            Column::Value => "value_enc",
            Column::Spoken => "spoken_enc",
            Column::Target => "target_enc",
            Column::Name => "name_enc",
            Column::Attrs => "attrs_enc",
            Column::Meta => "meta_enc",
            Column::Text => "text_enc",
            Column::Title => "title_enc",
            Column::Record => "record_enc",
        }
    }
}

/// Which row a value belongs to.
#[derive(Debug, Clone, Copy)]
pub enum RowKey<'a> {
    Uid(&'a [u8; 16]),
    Rowid(i64),
    Key(&'a str),
}

/// The associated data: table and column, each followed by a zero byte, then the row.
fn associated(t: Table, c: Column, row: RowKey<'_>) -> Vec<u8> {
    let mut aad = Vec::with_capacity(48);
    aad.extend_from_slice(t.name().as_bytes());
    aad.push(0);
    aad.extend_from_slice(c.name().as_bytes());
    aad.push(0);
    match row {
        RowKey::Uid(uid) => aad.extend_from_slice(uid),
        RowKey::Rowid(id) => aad.extend_from_slice(&id.to_le_bytes()),
        RowKey::Key(key) => aad.extend_from_slice(key.as_bytes()),
    }
    aad
}

/// An opened text value. Its `Debug` hides it, and its bytes are overwritten on drop.
pub struct Plain(String);

impl Plain {
    pub fn new(text: String) -> Plain {
        Plain(text)
    }
}

impl Deref for Plain {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Plain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Plain(..)")
    }
}

impl Drop for Plain {
    fn drop(&mut self) {
        wipe_string(std::mem::take(&mut self.0));
    }
}

/// Overwrites a string that held something opened, then frees it.
pub(crate) fn wipe_string(text: String) {
    let mut bytes = text.into_bytes();
    wipe(&mut bytes);
}

/// What a sealed column gave up.
#[derive(Debug)]
pub enum Reading {
    Value(Plain),
    /// It does not open: tampered, moved or under a lost key. Shown as "unreadable".
    Unreadable,
}

struct Keys {
    data: DataKey,
    lookup: DataKey,
}

/// Seals and opens values and hashes lookups. Held by the coordinator beside [`Memory`]. Holds the
/// keys while Active or in game mode; [`Sealer::lock`] drops them, which overwrites them.
///
/// [`Memory`]: super::Memory
pub struct Sealer {
    crypto: Arc<dyn Crypto>,
    /// `None` for a session key, which exists nowhere else and so survives a lock.
    secrets: Option<Arc<dyn Secrets>>,
    keys: Option<Keys>,
    unreadable: AtomicU32,
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sealer(unlocked: {})", self.keys.is_some())
    }
}

impl Sealer {
    /// A locked sealer over the keys in the credential store.
    pub fn new(crypto: Arc<dyn Crypto>, secrets: Arc<dyn Secrets>) -> Sealer {
        Sealer {
            crypto,
            secrets: Some(secrets),
            keys: None,
            unreadable: AtomicU32::new(0),
        }
    }

    /// Unlocked over keys that exist only in this value, for a store that lasts only as long.
    pub fn session_only(crypto: Arc<dyn Crypto>) -> Sealer {
        let keys = Keys {
            data: DataKey::generate(&*crypto),
            lookup: DataKey::generate(&*crypto),
        };
        Sealer {
            crypto,
            secrets: None,
            keys: Some(keys),
            unreadable: AtomicU32::new(0),
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.keys.is_some()
    }

    /// Unwraps both keys. [`DbError::KeyMissing`] when a credential is gone. [`DbError::Keys`] when
    /// the credential store or DPAPI failed, or a key is there and does not open (`Denied`). DPAPI
    /// gives that too in states Windows recovers from, such as after a password reset, so it says
    /// nothing final about the keys and must never lead to a fresh store unasked.
    pub fn unlock(&mut self) -> Result<(), DbError> {
        if self.keys.is_some() {
            return Ok(());
        }
        let data = self.read_key(DATA_KEY_NAME)?.ok_or(DbError::KeyMissing)?;
        let lookup = self.read_key(LOOKUP_KEY_NAME)?.ok_or(DbError::KeyMissing)?;
        self.keys = Some(Keys { data, lookup });
        Ok(())
    }

    /// Dormant: overwrites the held keys. A session key stays, since nothing could bring it back.
    pub fn lock(&mut self) {
        if self.secrets.is_some() {
            self.keys = None;
        }
    }

    /// Runs `f` with the keys: those held, or, in Dormant, unwrapped for this one use and
    /// overwritten after.
    pub fn with_one_use_key<R>(&mut self, f: impl FnOnce(&Sealer) -> R) -> Result<R, DbError> {
        let was_locked = self.keys.is_none();
        self.unlock()?;
        let out = f(self);
        if was_locked {
            self.lock();
        }
        Ok(out)
    }

    /// How many values have failed to open since this sealer was made.
    pub fn unreadable(&self) -> u32 {
        self.unreadable.load(Ordering::Relaxed)
    }

    /// Seals a value for one column of one row. [`DbError::Locked`] while no key is held.
    pub fn seal(
        &self,
        t: Table,
        c: Column,
        row: RowKey<'_>,
        plain: &[u8],
    ) -> Result<Vec<u8>, DbError> {
        let keys = self.keys.as_ref().ok_or(DbError::Locked)?;
        self.crypto
            .seal(&keys.data, &associated(t, c, row), plain)
            .map_err(DbError::Keys)
    }

    /// Opens a value. `None`, counted, when it will not open for this row or no key is held. The
    /// bytes are the caller's to wipe.
    pub fn open(&self, t: Table, c: Column, row: RowKey<'_>, sealed: &[u8]) -> Option<Vec<u8>> {
        let opened = self.keys.as_ref().and_then(|k| {
            self.crypto
                .open(&k.data, &associated(t, c, row), sealed)
                .ok()
        });
        if opened.is_none() {
            self.unreadable.fetch_add(1, Ordering::Relaxed);
        }
        opened
    }

    /// Opens a text value, as [`Reading`].
    pub fn read(&self, t: Table, c: Column, row: RowKey<'_>, sealed: &[u8]) -> Reading {
        let Some(bytes) = self.open(t, c, row, sealed) else {
            return Reading::Unreadable;
        };
        match String::from_utf8(bytes) {
            Ok(text) => Reading::Value(Plain::new(text)),
            Err(e) => {
                let mut bytes = e.into_bytes();
                wipe(&mut bytes);
                self.unreadable.fetch_add(1, Ordering::Relaxed);
                Reading::Unreadable
            }
        }
    }

    /// HMAC-SHA256 under the lookup key (RFC 2104), for lookups without opening a value.
    pub fn lookup_hash(&self, norm: &str) -> Result<[u8; 32], DbError> {
        let keys = self.keys.as_ref().ok_or(DbError::Locked)?;
        let mut inner_pad = [0x36u8; 64];
        let mut outer_pad = [0x5cu8; 64];
        for (i, k) in keys.lookup.expose_bytes().iter().enumerate() {
            inner_pad[i] ^= k;
            outer_pad[i] ^= k;
        }
        let inner = self
            .crypto
            .sha256(&mut (&inner_pad[..]).chain(norm.as_bytes()));
        let hash =
            inner.and_then(|inner| self.crypto.sha256(&mut (&outer_pad[..]).chain(&inner[..])));
        wipe(&mut inner_pad);
        wipe(&mut outer_pad);
        hash.map_err(DbError::Keys)
    }

    /// A new row uid.
    pub(crate) fn new_uid(&self) -> [u8; 16] {
        self.crypto.uuid_v7()
    }

    /// `None` for a key that is gone.
    fn read_key(&self, name: &str) -> Result<Option<DataKey>, DbError> {
        let Some(secrets) = &self.secrets else {
            return Ok(None);
        };
        let Some(wrapped) = secrets.get(name).map_err(DbError::Keys)? else {
            return Ok(None);
        };
        DataKey::from_wrapped(&*self.crypto, &wrapped)
            .map(Some)
            .map_err(DbError::Keys)
    }

    fn put_new_key(&self, name: &str) -> Result<DataKey, DbError> {
        let key = DataKey::generate(&*self.crypto);
        let Some(secrets) = &self.secrets else {
            return Ok(key);
        };
        let wrapped = key.wrap(&*self.crypto).map_err(DbError::Keys)?;
        for _ in 0..KEY_WRITES {
            secrets.put(name, &wrapped).map_err(DbError::Keys)?;
            if secrets.get(name).map_err(DbError::Keys)?.as_ref() == Some(&wrapped) {
                return Ok(key);
            }
            std::thread::sleep(KEY_WRITE_WAIT);
        }
        Err(DbError::Keys(PlatformError::Busy))
    }

    /// New keys over whatever is there, so a delete that wrongly said "not found" cannot leave an
    /// old key in use after a forget.
    pub(crate) fn make_new_keys(&mut self) -> Result<(), DbError> {
        let data = self.put_new_key(DATA_KEY_NAME)?;
        let lookup = self.put_new_key(LOOKUP_KEY_NAME)?;
        self.keys = Some(Keys { data, lookup });
        Ok(())
    }

    fn key_or_new(&self, name: &str) -> Result<DataKey, DbError> {
        match self.read_key(name) {
            Ok(Some(key)) => Ok(key),
            Ok(None) | Err(DbError::Keys(PlatformError::Denied)) => self.put_new_key(name),
            Err(e) => Err(e),
        }
    }

    /// Keeps the keys that open, replaces the others, then holds both. A key that does not open is
    /// replaced for good, so this runs only with no sealed row in the store, or when the user chose
    /// a new memory.
    pub(crate) fn create_missing_keys(&mut self) -> Result<(), DbError> {
        let data = self.key_or_new(DATA_KEY_NAME)?;
        let lookup = self.key_or_new(LOOKUP_KEY_NAME)?;
        self.keys = Some(Keys { data, lookup });
        Ok(())
    }

    fn delete_credential(&self, name: &str) -> Result<(), DbError> {
        match self.secrets.as_ref().map(|s| s.delete(name)) {
            None | Some(Ok(())) | Some(Err(PlatformError::NotFound)) => Ok(()),
            Some(Err(e)) => Err(DbError::Keys(e)),
        }
    }

    /// Crypto-erasure, first half. On an error nothing has changed. After it, every sealed value
    /// in the file and its old pages is unreadable.
    pub(crate) fn delete_data_key(&mut self) -> Result<(), DbError> {
        self.delete_credential(DATA_KEY_NAME)?;
        self.keys = None;
        Ok(())
    }

    /// Crypto-erasure, second half: old hashes can no longer be tested against guesses.
    pub(crate) fn delete_lookup_key(&mut self) -> Result<(), DbError> {
        self.delete_credential(LOOKUP_KEY_NAME)
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::Secret;
    use cay_platform::fakes::{FakeCrypto, FakeSecrets, PROTECT_MARKER};
    use proptest::prelude::*;

    use super::*;

    fn fakes() -> (Arc<FakeCrypto>, Arc<FakeSecrets>) {
        (Arc::default(), Arc::default())
    }

    fn unlocked() -> (Sealer, Arc<FakeSecrets>) {
        let (c, s) = fakes();
        let mut sealer = Sealer::new(c, s.clone());
        sealer.create_missing_keys().unwrap();
        (sealer, s)
    }

    const UID: [u8; 16] = [7; 16];
    const ROW: RowKey<'static> = RowKey::Key("k");

    #[test]
    fn associated_data_is_table_column_and_row() {
        let a = associated(Table::Facts, Column::Value, ROW);
        assert_eq!(a, b"facts\0value_enc\0k");
        let a = associated(Table::Aliases, Column::Spoken, RowKey::Rowid(1));
        assert_eq!(a, b"aliases\0spoken_enc\0\x01\0\0\0\0\0\0\0");
        let a = associated(Table::Memories, Column::Text, RowKey::Uid(&UID));
        assert_eq!(&a[..18], b"memories\0text_enc\0");
        assert_eq!(&a[18..], &UID);
    }

    proptest! {
        #[test]
        fn a_value_opens_only_where_it_was_sealed(
            plain in proptest::collection::vec(any::<u8>(), 0..64),
            id in any::<i64>(),
            other in any::<i64>(),
        ) {
            let (s, _) = unlocked();
            let row = RowKey::Rowid(id);
            let sealed = s.seal(Table::Aliases, Column::Target, row, &plain).unwrap();
            prop_assert_eq!(s.open(Table::Aliases, Column::Target, row, &sealed), Some(plain));
            prop_assert!(s.open(Table::Aliases, Column::Spoken, row, &sealed).is_none());
            prop_assert!(s.open(Table::Facts, Column::Target, row, &sealed).is_none());
            if other != id {
                prop_assert!(s.open(Table::Aliases, Column::Target, RowKey::Rowid(other), &sealed).is_none());
            }
        }
    }

    #[test]
    fn failures_to_open_are_counted_and_print_nothing() {
        let (s, _) = unlocked();
        assert_eq!(s.unreadable(), 0);
        let got = s.read(Table::Facts, Column::Value, ROW, b"junk");
        assert!(matches!(got, Reading::Unreadable));
        assert_eq!(s.unreadable(), 1);
        let shown = format!("{s:?} {:?}", Plain::new("Mom's number".into()));
        assert!(!shown.contains("Mom"), "{shown}");
    }

    #[test]
    fn first_use_stores_only_wrapped_keys_and_a_second_sealer_reads_the_values() {
        let (c, s) = fakes();
        let mut first = Sealer::new(c.clone(), s.clone());
        first.create_missing_keys().unwrap();
        let sealed = first.seal(Table::Facts, Column::Value, ROW, b"v").unwrap();
        for name in [DATA_KEY_NAME, LOOKUP_KEY_NAME] {
            assert!(s.state().store[name].0.starts_with(PROTECT_MARKER));
        }
        let mut second = Sealer::new(c, s);
        second.unlock().unwrap();
        assert_eq!(
            second
                .open(Table::Facts, Column::Value, ROW, &sealed)
                .unwrap(),
            b"v"
        );
        assert_eq!(
            first.lookup_hash("mom").unwrap(),
            second.lookup_hash("mom").unwrap()
        );
    }

    #[test]
    fn the_two_keys_differ_and_a_lookup_depends_on_its_text() {
        let (a, s) = unlocked();
        let store = s.state().store.clone();
        assert_ne!(store[DATA_KEY_NAME], store[LOOKUP_KEY_NAME]);
        assert_ne!(a.lookup_hash("mom").unwrap(), a.lookup_hash("dad").unwrap());
    }

    #[test]
    fn locking_refuses_everything_until_unlocked_again() {
        let (mut s, _) = unlocked();
        let sealed = s.seal(Table::Facts, Column::Value, ROW, b"v").unwrap();
        s.lock();
        assert!(!s.is_unlocked());
        assert!(matches!(
            s.seal(Table::Facts, Column::Value, ROW, b"v"),
            Err(DbError::Locked)
        ));
        assert!(matches!(s.lookup_hash("x"), Err(DbError::Locked)));
        assert!(s.open(Table::Facts, Column::Value, ROW, &sealed).is_none());
        s.unlock().unwrap();
        assert!(s.open(Table::Facts, Column::Value, ROW, &sealed).is_some());
    }

    #[test]
    fn a_one_use_key_is_gone_afterwards_and_a_held_key_stays() {
        let (mut s, _) = unlocked();
        s.lock();
        let sealed = s
            .with_one_use_key(|s| s.seal(Table::Facts, Column::Value, ROW, b"v"))
            .unwrap()
            .unwrap();
        assert!(!s.is_unlocked());
        s.unlock().unwrap();
        s.with_one_use_key(|s| {
            assert!(s.open(Table::Facts, Column::Value, ROW, &sealed).is_some())
        })
        .unwrap();
        assert!(s.is_unlocked());
    }

    #[test]
    fn a_failing_credential_store_is_not_a_missing_key() {
        let (c, s) = fakes();
        let mut sealer = Sealer::new(c, s.clone());
        s.log.fail_next("get", PlatformError::Busy);
        assert!(matches!(
            sealer.unlock(),
            Err(DbError::Keys(PlatformError::Busy))
        ));
        assert!(matches!(sealer.unlock(), Err(DbError::KeyMissing)));
    }

    #[test]
    fn a_key_that_does_not_open_is_not_a_missing_key() {
        let (mut sealer, s) = unlocked();
        sealer.lock();
        s.state()
            .store
            .insert(DATA_KEY_NAME.into(), Secret(b"not wrapped".to_vec()));
        assert!(matches!(
            sealer.unlock(),
            Err(DbError::Keys(PlatformError::Denied))
        ));
    }

    #[test]
    fn a_session_key_survives_a_lock() {
        let c: Arc<FakeCrypto> = Arc::default();
        let mut s = Sealer::session_only(c);
        s.lock();
        assert!(s.is_unlocked());
    }
}
