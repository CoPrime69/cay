//! `WinCrypto` and `WinSecrets` on the real OS. Secrets use only a name unique to each test run,
//! deleted afterwards; no other credential is read or touched.

#![cfg(windows)]

use std::io::{self, Read};

use cay_platform::{Crypto, PlatformError, Secret, Secrets};
use cay_platform_windows::{WinCrypto, WinSecrets};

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
