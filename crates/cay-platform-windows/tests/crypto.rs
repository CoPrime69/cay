//! `WinCrypto` and `WinSecrets` on the real OS. Secrets use only a name unique to each test run,
//! deleted afterwards; no other credential is read or touched.

#![cfg(windows)]

use std::io::{self, Read};

use cay_platform::{Crypto, DataKey, PlatformError, Secret, Secrets};
use cay_platform_windows::{WinCrypto, WinSecrets};
use proptest::prelude::*;

const C: WinCrypto = WinCrypto;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn protect_round_trips_and_hides_the_bytes() {
    for plain in [&b""[..], b"x", &[7u8; 5000]] {
        let sealed = C.protect(plain).unwrap();
        assert_ne!(sealed, plain);
        assert_eq!(C.unprotect(&sealed).unwrap(), plain);
    }
    let sealed = C.protect(b"a recognisable secret").unwrap();
    assert!(!sealed.windows(12).any(|w| w == b"recognisable"));
}

#[test]
fn tampered_or_truncated_data_is_denied() {
    let mut sealed = C.protect(b"secret").unwrap();
    let last = sealed.len() - 1;
    assert_eq!(C.unprotect(&sealed[..last]), Err(PlatformError::Denied));
    sealed[last] ^= 1;
    assert_eq!(C.unprotect(&sealed), Err(PlatformError::Denied));
    assert_eq!(C.unprotect(b""), Err(PlatformError::Denied));
}

#[test]
fn sha256_matches_the_standard_vectors() {
    let hash = |b: &[u8]| C.sha256(&mut &*b).unwrap().to_vec();
    assert_eq!(
        hash(b""),
        unhex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
    assert_eq!(
        hash(b"abc"),
        unhex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
    );
    // One million 'a's, past the read chunk.
    assert_eq!(
        hash(&vec![b'a'; 1_000_000]),
        unhex("cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0")
    );
}

#[test]
fn sha256_reports_a_read_error() {
    struct Bad;
    impl Read for Bad {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(5))
        }
    }
    assert_eq!(C.sha256(&mut Bad), Err(PlatformError::Denied));
}

#[test]
fn random_fills_and_differs() {
    let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
    C.random(&mut a);
    C.random(&mut b);
    assert_ne!(a, [0u8; 32]);
    assert_ne!(a, b);
    C.random(&mut []);
}

#[test]
fn uuid_v4_has_the_version_variant_and_shape() {
    let (a, b) = (C.uuid_v4(), C.uuid_v4());
    assert_ne!(a, b);
    let parts: Vec<&str> = a.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    // Many, because unset bits would still look right one time in four or sixteen.
    for _ in 0..200 {
        let u = C.uuid_v4();
        assert_eq!(&u[14..15], "4");
        assert!(matches!(&u[19..20], "8" | "9" | "a" | "b"));
    }
    assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()));
}

/// RFC 6979 A.2.5, P-256 with SHA-256, message "sample".
fn vector() -> (Vec<u8>, Vec<u8>) {
    let key = unhex(concat!(
        "04",
        "60FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB6",
        "7903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299"
    ));
    let sig = unhex(concat!(
        "EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716",
        "F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8"
    ));
    (key, sig)
}

#[test]
fn verify_accepts_the_published_vector() {
    let (key, sig) = vector();
    assert_eq!(C.verify_p256(b"sample", &sig, &key), Ok(true));
}

#[test]
fn verify_rejects_another_message_or_a_changed_signature() {
    let (key, mut sig) = vector();
    assert_eq!(C.verify_p256(b"samplf", &sig, &key), Ok(false));
    sig[10] ^= 1;
    assert_eq!(C.verify_p256(b"sample", &sig, &key), Ok(false));
}

#[test]
fn verify_rejects_a_malformed_signature_without_passing() {
    let (key, sig) = vector();
    assert_eq!(C.verify_p256(b"sample", &sig[..63], &key), Ok(false));
    assert_eq!(C.verify_p256(b"sample", &[], &key), Ok(false));
    assert_eq!(C.verify_p256(b"sample", &[0; 64], &key), Ok(false));
}

#[test]
fn verify_refuses_a_malformed_key() {
    let (mut key, sig) = vector();
    assert!(C.verify_p256(b"sample", &sig, &key[1..]).is_err());
    key[0] = 2;
    assert!(C.verify_p256(b"sample", &sig, &key).is_err());
    key[0] = 4;
    key[64] ^= 1; // Off the curve.
    assert!(C.verify_p256(b"sample", &sig, &key).is_err());
}

// --- Credential Manager, under a name no one else uses ---

struct TestCred(String);

impl TestCred {
    fn new(tag: &str) -> Self {
        Self(format!("CayTest/{tag}/{}", C.uuid_v4()))
    }
}

impl Drop for TestCred {
    fn drop(&mut self) {
        let _ = WinSecrets.delete(&self.0);
    }
}

#[test]
fn a_secret_round_trips_overwrites_and_deletes() {
    let n = TestCred::new("round");
    assert_eq!(WinSecrets.get(&n.0), Ok(None));
    WinSecrets.put(&n.0, &Secret(vec![0, 1, 255])).unwrap();
    assert_eq!(WinSecrets.get(&n.0), Ok(Some(Secret(vec![0, 1, 255]))));
    WinSecrets.put(&n.0, &Secret(vec![9])).unwrap();
    assert_eq!(WinSecrets.get(&n.0), Ok(Some(Secret(vec![9]))));
    WinSecrets.put(&n.0, &Secret(Vec::new())).unwrap();
    assert_eq!(WinSecrets.get(&n.0), Ok(Some(Secret(Vec::new()))));
    WinSecrets.delete(&n.0).unwrap();
    assert_eq!(WinSecrets.get(&n.0), Ok(None));
}

#[test]
fn deleting_a_missing_secret_is_not_found() {
    let n = TestCred::new("missing");
    assert_eq!(WinSecrets.delete(&n.0), Err(PlatformError::NotFound));
}

#[test]
fn a_name_with_a_nul_is_refused() {
    let n = "CayTest/nul\0x";
    assert!(matches!(WinSecrets.get(n), Err(PlatformError::Os(_))));
    assert!(matches!(
        WinSecrets.put(n, &Secret(vec![1])),
        Err(PlatformError::Os(_))
    ));
    assert!(matches!(WinSecrets.delete(n), Err(PlatformError::Os(_))));
}

#[test]
fn a_blob_over_the_windows_limit_is_an_error_and_writes_nothing() {
    let n = TestCred::new("big");
    assert!(WinSecrets.put(&n.0, &Secret(vec![1; 2561])).is_err());
    assert_eq!(WinSecrets.get(&n.0), Ok(None));
}

// --- Sealing ---

/// A chosen key can only arrive the way a real one does: through its wrapped form.
fn key_of(bytes: &[u8]) -> DataKey {
    DataKey::from_wrapped(&C, &Secret(C.protect(bytes).unwrap())).unwrap()
}

const K15: &str = "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308";
const N15: &str = "cafebabefacedbaddecaf888";
const P16: &str = "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39";
const C16: &str = "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662";

/// The AES-256 cases of the GCM specification (McGrew and Viega, test cases 13 to 16):
/// key, nonce, associated data, plaintext, ciphertext, tag.
const VECTORS: [[&str; 6]; 4] = [
    [
        "0000000000000000000000000000000000000000000000000000000000000000",
        "000000000000000000000000",
        "",
        "",
        "",
        "530f8afbc74536b9a963b4f1c4cb738b",
    ],
    [
        "0000000000000000000000000000000000000000000000000000000000000000",
        "000000000000000000000000",
        "",
        "00000000000000000000000000000000",
        "cea7403d4d606b6e074ec5d3baf39d18",
        "d0d1c8a799996bf0265b98b5d48ab919",
    ],
    [
        K15,
        N15,
        "",
        "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255",
        "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662898015ad",
        "b094dac5d93471bdec1a502270e3cc6c",
    ],
    [
        K15,
        N15,
        "feedfacedeadbeeffeedfacedeadbeefabaddad2",
        P16,
        C16,
        "76fc6ece0f4e1768cddf8853bb2d551b",
    ],
];

#[test]
fn open_reads_the_standard_gcm_vectors() {
    for [k, n, a, p, c, t] in VECTORS {
        let sealed = [vec![1], unhex(n), unhex(c), unhex(t)].concat();
        assert_eq!(C.open(&key_of(&unhex(k)), &unhex(a), &sealed), Ok(unhex(p)));
    }
}

#[test]
fn a_sealed_value_has_the_documented_shape_and_a_fresh_nonce() {
    let key = DataKey::generate(&C);
    let plain = b"a recognisable value";
    let (a, b) = (
        C.seal(&key, b"aad", plain).unwrap(),
        C.seal(&key, b"aad", plain).unwrap(),
    );
    assert_eq!(a.len(), 1 + 12 + plain.len() + 16);
    assert_eq!(a[0], 1);
    assert_ne!(a[1..13], b[1..13], "a nonce was reused");
    assert!(!a.windows(12).any(|w| w == b"recognisable"));
}

#[test]
fn every_change_to_a_sealed_value_is_denied() {
    let key = DataKey::generate(&C);
    let aad = b"facts\0value_enc\0k";
    let sealed = C.seal(&key, aad, b"value").unwrap();
    for i in 0..sealed.len() {
        let mut bad = sealed.clone();
        bad[i] ^= 1;
        assert_eq!(
            C.open(&key, aad, &bad),
            Err(PlatformError::Denied),
            "byte {i}"
        );
    }
    for n in 0..sealed.len() {
        assert_eq!(
            C.open(&key, aad, &sealed[..n]),
            Err(PlatformError::Denied),
            "{n} bytes"
        );
    }
    let longer = [&sealed[..], &[0]].concat();
    assert_eq!(C.open(&key, aad, &longer), Err(PlatformError::Denied));
}

#[test]
fn a_value_opens_only_under_its_own_aad_and_key() {
    let key = DataKey::generate(&C);
    let sealed = C.seal(&key, b"row 1", b"value").unwrap();
    assert_eq!(C.open(&key, b"row 2", &sealed), Err(PlatformError::Denied));
    assert_eq!(C.open(&key, b"", &sealed), Err(PlatformError::Denied));
    let other = DataKey::generate(&C);
    assert_eq!(
        C.open(&other, b"row 1", &sealed),
        Err(PlatformError::Denied)
    );
    assert_eq!(C.open(&key, b"row 1", &sealed).unwrap(), b"value");
}

proptest! {
    #[test]
    fn seal_then_open_returns_the_value(
        aad in proptest::collection::vec(any::<u8>(), 0..64),
        plain in proptest::collection::vec(any::<u8>(), 0..2048),
    ) {
        let key = DataKey::generate(&C);
        let sealed = C.seal(&key, &aad, &plain).unwrap();
        prop_assert_eq!(sealed.len(), plain.len() + 29);
        prop_assert_eq!(C.open(&key, &aad, &sealed).unwrap(), plain);
    }

    #[test]
    fn a_changed_aad_never_opens(
        aad in proptest::collection::vec(any::<u8>(), 1..64),
        at in any::<proptest::sample::Index>(),
        flip in 1u8..=255,
    ) {
        let key = DataKey::generate(&C);
        let sealed = C.seal(&key, &aad, b"value").unwrap();
        let mut other = aad.clone();
        other[at.index(aad.len())] ^= flip;
        prop_assert_eq!(C.open(&key, &other, &sealed), Err(PlatformError::Denied));
    }
}

#[test]
fn the_data_key_survives_dpapi_and_credential_manager() {
    let n = TestCred::new("data-key");
    let key = DataKey::generate(&C);
    let sealed = C.seal(&key, b"aad", b"value").unwrap();
    WinSecrets.put(&n.0, &key.wrap(&C).unwrap()).unwrap();
    drop(key);
    let stored = WinSecrets.get(&n.0).unwrap().unwrap();
    let back = DataKey::from_wrapped(&C, &stored).unwrap();
    assert_eq!(C.open(&back, b"aad", &sealed).unwrap(), b"value");
}

#[test]
fn a_bad_wrapped_key_is_denied() {
    let short = Secret(C.protect(&[1; 31]).unwrap());
    assert_eq!(
        DataKey::from_wrapped(&C, &short).unwrap_err(),
        PlatformError::Denied
    );
    let long = Secret(C.protect(&[1; 33]).unwrap());
    assert_eq!(
        DataKey::from_wrapped(&C, &long).unwrap_err(),
        PlatformError::Denied
    );
    let mut tampered = DataKey::generate(&C).wrap(&C).unwrap();
    *tampered.0.last_mut().unwrap() ^= 1;
    assert_eq!(
        DataKey::from_wrapped(&C, &tampered).unwrap_err(),
        PlatformError::Denied
    );
}

#[test]
fn uuid_v7_carries_the_time_the_version_and_the_variant() {
    let ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    let before = ms();
    let u = C.uuid_v7();
    let after = ms();
    let mut stamp = [0u8; 8];
    stamp[2..].copy_from_slice(&u[..6]);
    let stamp = u64::from_be_bytes(stamp);
    assert!(
        (before..=after).contains(&stamp),
        "{before} {stamp} {after}"
    );
    assert_eq!(u[6] >> 4, 7);
    assert_eq!(u[8] >> 6, 2);
    let all: std::collections::HashSet<_> = (0..10_000).map(|_| C.uuid_v7()).collect();
    assert_eq!(all.len(), 10_000);
}
