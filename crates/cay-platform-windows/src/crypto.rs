//! `Crypto` on DPAPI and CNG (docs/architecture.md, "Windows backend").

use std::io::{ErrorKind, Read};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use cay_platform::{Crypto, DataKey, PlatformError, Result, wipe};
use windows_sys::Win32::Foundation::{
    ERROR_NOT_ENOUGH_MEMORY, ERROR_OUTOFMEMORY, GetLastError, LocalFree, STATUS_AUTH_TAG_MISMATCH,
    STATUS_INVALID_SIGNATURE,
};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_AES_GCM_ALG_HANDLE, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO, BCRYPT_ECCKEY_BLOB,
    BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
    BCRYPT_HASH_HANDLE, BCRYPT_KEY_HANDLE, BCRYPT_OBJECT_LENGTH, BCRYPT_SHA256_ALG_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCreateHash, BCryptDecrypt, BCryptDestroyHash,
    BCryptDestroyKey, BCryptEncrypt, BCryptFinishHash, BCryptGenRandom, BCryptGenerateSymmetricKey,
    BCryptGetProperty, BCryptHashData, BCryptImportKeyPair, BCryptVerifySignature,
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use crate::error::{INVALID, from_io, last_error};

/// A raw `r || s` signature on P-256.
const SIG_LEN: usize = 64;
/// An uncompressed SEC1 public key: `0x04 || x || y`.
const KEY_LEN: usize = 65;
const READ_CHUNK: usize = 64 * 1024;
/// A sealed value: `version | nonce | ciphertext | tag`.
const SEAL_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const HEADER_LEN: usize = 1 + NONCE_LEN;
const TAG_LEN: usize = 16;
/// The RPC server behind DPAPI is not up, or is overloaded.
const RPC_S_SERVER_UNAVAILABLE: u32 = 1722;
const RPC_S_SERVER_TOO_BUSY: u32 = 1723;

/// [`Crypto`] on DPAPI (user scope) and CNG's built-in algorithm handles, so nothing is opened or
/// cached. `seal` and `open` are AES-256-GCM. `verify_p256` takes a raw 64-byte `r || s` signature and a 65-byte uncompressed public
/// key over the message's SHA-256: a malformed signature or a wrong one is `Ok(false)`, a malformed
/// key is an error, and neither ever passes.
#[derive(Debug, Default)]
pub struct WinCrypto;

fn check(status: i32) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(PlatformError::Os(i64::from(status as u32)))
    }
}

fn blob(b: &[u8]) -> Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(b.len()).map_err(|_| INVALID)?,
        pbData: b.as_ptr().cast_mut(),
    })
}

/// Copies a blob DPAPI allocated, then frees it.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    // SAFETY: on success DPAPI gives a LocalAlloc'd buffer of cbData bytes, freed here once; an
    // empty result may have a null pointer, which is not read.
    unsafe {
        let v = if out.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
        };
        LocalFree(out.pbData.cast());
        v
    }
}

/// Copies a buffer holding plaintext, then overwrites it, so nothing readable is left when the
/// OS's allocator takes it back.
///
/// # Safety
/// `p` must be valid for reads and writes of `len` bytes, or `len` must be 0.
pub(crate) unsafe fn copy_and_wipe(p: *mut u8, len: usize) -> Vec<u8> {
    if len == 0 {
        return Vec::new();
    }
    // SAFETY: the caller's contract; volatile so the writes to a buffer about to be freed stay.
    unsafe {
        let v = std::slice::from_raw_parts(p, len).to_vec();
        for i in 0..len {
            p.add(i).write_volatile(0);
        }
        v
    }
}

/// `Denied` means these bytes will not open for this user. A shortage or a DPAPI service not up yet
/// says nothing about the bytes, so it keeps its code and a caller does not give up on the store.
fn unprotect_error(code: u32) -> PlatformError {
    match code {
        ERROR_NOT_ENOUGH_MEMORY
        | ERROR_OUTOFMEMORY
        | RPC_S_SERVER_UNAVAILABLE
        | RPC_S_SERVER_TOO_BUSY => PlatformError::Os(code.into()),
        _ => PlatformError::Denied,
    }
}

/// What `BCryptVerifySignature`'s status means: only `STATUS_SUCCESS` passes.
fn verdict(status: i32) -> Result<bool> {
    if status == STATUS_INVALID_SIGNATURE {
        return Ok(false);
    }
    check(status).map(|()| true)
}

fn sha256_of(r: &mut dyn Read) -> Result<[u8; 32]> {
    struct Hash(BCRYPT_HASH_HANDLE);
    impl Drop for Hash {
        fn drop(&mut self) {
            // SAFETY: the handle came from BCryptCreateHash and is destroyed once.
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
    let mut handle = ptr::null_mut();
    // SAFETY: a pseudo-handle needs no open; with no object buffer CNG allocates its own.
    check(unsafe {
        BCryptCreateHash(
            BCRYPT_SHA256_ALG_HANDLE,
            &mut handle,
            ptr::null_mut(),
            0,
            ptr::null(),
            0,
            0,
        )
    })?;
    let hash = Hash(handle);
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(from_io(&e)),
        };
        // SAFETY: `buf[..n]` is valid; CNG does not write through the input pointer.
        check(unsafe { BCryptHashData(hash.0, buf.as_ptr().cast_mut(), n as u32, 0) })?;
    }
    let mut out = [0u8; 32];
    // SAFETY: `out` is the 32 bytes SHA-256 finishes into.
    check(unsafe { BCryptFinishHash(hash.0, out.as_mut_ptr(), 32, 0) })?;
    Ok(out)
}

/// An AES-256-GCM key in a key object this process owns, so the expanded key is wiped here and
/// does not depend on what CNG does with memory it allocated itself.
struct GcmKey {
    handle: BCRYPT_KEY_HANDLE,
    object: Vec<u8>,
}

impl GcmKey {
    fn new(key: &DataKey) -> Result<Self> {
        let (mut len, mut written) = (0u32, 0u32);
        // SAFETY: a pseudo-handle needs no open; `len` is the 4 bytes this property fills.
        check(unsafe {
            BCryptGetProperty(
                BCRYPT_AES_GCM_ALG_HANDLE,
                BCRYPT_OBJECT_LENGTH,
                (&raw mut len).cast(),
                4,
                &mut written,
                0,
            )
        })?;
        let mut object = vec![0u8; len as usize];
        let mut handle = ptr::null_mut();
        let bytes = key.expose_bytes();
        // SAFETY: `object` outlives the handle (see `Drop`) and CNG only reads `bytes`.
        let status = unsafe {
            BCryptGenerateSymmetricKey(
                BCRYPT_AES_GCM_ALG_HANDLE,
                &mut handle,
                object.as_mut_ptr(),
                len,
                bytes.as_ptr(),
                bytes.len() as u32,
                0,
            )
        };
        if let Err(e) = check(status) {
            wipe(&mut object);
            return Err(e);
        }
        Ok(Self { handle, object })
    }
}

impl Drop for GcmKey {
    fn drop(&mut self) {
        // SAFETY: the handle came from BCryptGenerateSymmetricKey and is destroyed once.
        unsafe { BCryptDestroyKey(self.handle) };
        wipe(&mut self.object);
    }
}

/// The mode information for one GCM call. Its pointers borrow the caller's slices, which outlive it.
fn gcm_info(
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    tag: *mut u8,
) -> Result<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO> {
    Ok(BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
        dwInfoVersion: 1,
        pbNonce: nonce.as_ptr().cast_mut(),
        cbNonce: NONCE_LEN as u32,
        pbAuthData: aad.as_ptr().cast_mut(),
        cbAuthData: u32::try_from(aad.len()).map_err(|_| INVALID)?,
        pbTag: tag,
        cbTag: TAG_LEN as u32,
        pbMacContext: ptr::null_mut(),
        cbMacContext: 0,
        cbAAD: 0,
        cbData: 0,
        dwFlags: 0,
    })
}

/// [`Crypto::seal`] with a chosen nonce; `seal` is the only production caller.
fn seal_with(
    key: &DataKey,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let input_len = u32::try_from(plaintext.len()).map_err(|_| INVALID)?;
    let mut out = vec![0u8; HEADER_LEN + plaintext.len() + TAG_LEN];
    out[0] = SEAL_VERSION;
    out[1..HEADER_LEN].copy_from_slice(nonce);
    let (ct, tag) = out[HEADER_LEN..].split_at_mut(plaintext.len());
    let info = gcm_info(nonce, aad, tag.as_mut_ptr())?;
    let gcm = GcmKey::new(key)?;
    let mut written = 0u32;
    // SAFETY: `info`'s pointers and both slices are valid for their lengths during the call.
    check(unsafe {
        BCryptEncrypt(
            gcm.handle,
            plaintext.as_ptr(),
            input_len,
            (&raw const info).cast(),
            ptr::null_mut(),
            0,
            ct.as_mut_ptr(),
            input_len,
            &mut written,
            0,
        )
    })?;
    Ok(out)
}

/// What a failed decryption means: bytes that do not authenticate are `Denied`, like any other
/// bytes that will not open; a failure of the OS keeps its code.
fn open_error(status: i32) -> PlatformError {
    if status == STATUS_AUTH_TAG_MISMATCH {
        PlatformError::Denied
    } else {
        PlatformError::Os(i64::from(status as u32))
    }
}

/// Decrypts into `out`. On any failure `out` holds no plaintext: CNG may have written unverified
/// bytes before the tag check failed, and those are wiped here.
fn open_into(key: &DataKey, aad: &[u8], sealed: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if sealed.len() < HEADER_LEN + TAG_LEN || sealed[0] != SEAL_VERSION {
        return Err(PlatformError::Denied);
    }
    let (header, rest) = sealed.split_at(HEADER_LEN);
    let (ct, tag) = rest.split_at(rest.len() - TAG_LEN);
    let nonce: &[u8; NONCE_LEN] = header[1..].try_into().map_err(|_| INVALID)?;
    let input_len = u32::try_from(ct.len()).map_err(|_| INVALID)?;
    // CNG takes the expected tag through a mutable pointer and only reads it.
    let info = gcm_info(nonce, aad, tag.as_ptr().cast_mut())?;
    let gcm = GcmKey::new(key)?;
    out.clear();
    out.resize(ct.len(), 0);
    let mut written = 0u32;
    // SAFETY: `info`'s pointers and both buffers are valid for their lengths during the call.
    let status = unsafe {
        BCryptDecrypt(
            gcm.handle,
            ct.as_ptr(),
            input_len,
            (&raw const info).cast(),
            ptr::null_mut(),
            0,
            out.as_mut_ptr(),
            input_len,
            &mut written,
            0,
        )
    };
    if status != 0 {
        wipe(out);
        return Err(open_error(status));
    }
    Ok(())
}

/// Sets a UUIDv7's time, version and variant over 16 random bytes (RFC 9562, section 5.7).
fn stamp_v7(ms: u64, mut b: [u8; 16]) -> [u8; 16] {
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = (b[6] & 0x0F) | 0x70;
    b[8] = (b[8] & 0x3F) | 0x80;
    b
}

impl Crypto for WinCrypto {
    fn protect(&self, b: &[u8]) -> Result<Vec<u8>> {
        let input = blob(b)?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // SAFETY: `input` borrows `b` for the call and DPAPI only reads it; `out` is written on
        // success. UI_FORBIDDEN so it can never open a dialog.
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(take(out))
    }

    /// `Denied` for anything this user cannot decrypt: tampered, truncated or another user's. A
    /// memory shortage or an unavailable DPAPI service is `Os`. The OS's copy of the plaintext is
    /// wiped; the returned bytes are the caller's to wipe.
    fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>> {
        let input = blob(b)?;
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        // SAFETY: as in `protect`.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            // SAFETY: GetLastError only reads the calling thread's error value.
            return Err(unprotect_error(unsafe { GetLastError() }));
        }
        // SAFETY: on success DPAPI gives a LocalAlloc'd buffer of cbData bytes, freed here once.
        unsafe {
            let plain = copy_and_wipe(out.pbData, out.cbData as usize);
            LocalFree(out.pbData.cast());
            Ok(plain)
        }
    }

    fn sha256(&self, r: &mut dyn Read) -> Result<[u8; 32]> {
        sha256_of(r)
    }

    /// Panics if the system RNG fails: the trait has no error, and a key or nonce must never
    /// come from bytes that were not filled.
    fn random(&self, out: &mut [u8]) {
        for chunk in out.chunks_mut(u32::MAX as usize) {
            // SAFETY: `chunk` is valid for its length; the flag selects the system RNG, with no handle.
            let status = unsafe {
                BCryptGenRandom(
                    ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            assert!(status == 0, "the system RNG failed: {status:#x}");
        }
    }

    fn verify_p256(&self, msg: &[u8], sig: &[u8], pubkey: &[u8]) -> Result<bool> {
        if pubkey.len() != KEY_LEN || pubkey[0] != 4 {
            return Err(INVALID);
        }
        if sig.len() != SIG_LEN {
            return Ok(false);
        }
        let digest = sha256_of(&mut &*msg)?;
        // CNG's public blob: a header, then x and y.
        let header = BCRYPT_ECCKEY_BLOB {
            dwMagic: BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
            cbKey: 32,
        };
        let mut key_blob = Vec::with_capacity(8 + 64);
        key_blob.extend_from_slice(&header.dwMagic.to_le_bytes());
        key_blob.extend_from_slice(&header.cbKey.to_le_bytes());
        key_blob.extend_from_slice(&pubkey[1..]);
        let mut key = ptr::null_mut();
        // SAFETY: `key_blob` is valid for its length; a point off the curve is refused by status.
        check(unsafe {
            BCryptImportKeyPair(
                BCRYPT_ECDSA_P256_ALG_HANDLE,
                ptr::null_mut(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut key,
                key_blob.as_ptr(),
                key_blob.len() as u32,
                0,
            )
        })
        .map_err(|_| INVALID)?;
        // SAFETY: `digest` and `sig` are valid for their lengths and only read; `key` is live and
        // destroyed once.
        let status = unsafe {
            let status = BCryptVerifySignature(
                key,
                ptr::null(),
                digest.as_ptr(),
                32,
                sig.as_ptr(),
                SIG_LEN as u32,
                0,
            );
            BCryptDestroyKey(key);
            status
        };
        verdict(status)
    }

    fn uuid_v4(&self) -> String {
        let mut b = [0u8; 16];
        self.random(&mut b);
        b[6] = (b[6] & 0x0F) | 0x40;
        b[8] = (b[8] & 0x3F) | 0x80;
        let hex = |r: &[u8]| r.iter().map(|x| format!("{x:02x}")).collect::<String>();
        format!(
            "{}-{}-{}-{}-{}",
            hex(&b[..4]),
            hex(&b[4..6]),
            hex(&b[6..8]),
            hex(&b[8..10]),
            hex(&b[10..])
        )
    }

    /// The nonce comes from `random`, which panics rather than hand back unfilled bytes.
    fn seal(&self, key: &DataKey, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; NONCE_LEN];
        self.random(&mut nonce);
        seal_with(key, &nonce, aad, plaintext)
    }

    fn open(&self, key: &DataKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        let mut plain = Vec::new();
        open_into(key, aad, sealed, &mut plain)?;
        Ok(plain)
    }

    fn uuid_v7(&self) -> [u8; 16] {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let mut b = [0u8; 16];
        self.random(&mut b);
        stamp_v7(ms, b)
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::Secret;

    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Test case 16 of the GCM specification, in full: associated data and a partial last block.
    fn case_16() -> (DataKey, [u8; 12], Vec<u8>, Vec<u8>, Vec<u8>) {
        let k = unhex("feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308");
        let key = DataKey::from_wrapped(&WinCrypto, &Secret(WinCrypto.protect(&k).unwrap()));
        (
            key.unwrap(),
            unhex("cafebabefacedbaddecaf888").try_into().unwrap(),
            unhex("feedfacedeadbeeffeedfacedeadbeefabaddad2"),
            unhex(
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
            ),
            unhex(
                "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f66276fc6ece0f4e1768cddf8853bb2d551b",
            ),
        )
    }

    #[test]
    fn seal_writes_the_standard_gcm_vector() {
        let (key, nonce, aad, plain, ct_tag) = case_16();
        let sealed = seal_with(&key, &nonce, &aad, &plain).unwrap();
        assert_eq!(sealed[0], SEAL_VERSION);
        assert_eq!(sealed[1..HEADER_LEN], nonce);
        assert_eq!(sealed[HEADER_LEN..], ct_tag);
    }

    #[test]
    fn seal_writes_the_vector_for_an_empty_value() {
        let k = [0u8; 32];
        let key = DataKey::from_wrapped(&WinCrypto, &Secret(WinCrypto.protect(&k).unwrap()));
        let sealed = seal_with(&key.unwrap(), &[0; 12], b"", b"").unwrap();
        assert_eq!(
            sealed[HEADER_LEN..],
            unhex("530f8afbc74536b9a963b4f1c4cb738b")
        );
    }

    #[test]
    fn a_failed_open_leaves_no_plaintext_in_the_buffer() {
        let (key, nonce, aad, plain, _) = case_16();
        let mut sealed = seal_with(&key, &nonce, &aad, &plain).unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        let mut out = Vec::new();
        assert_eq!(
            open_into(&key, &aad, &sealed, &mut out),
            Err(PlatformError::Denied)
        );
        assert_eq!(out.len(), plain.len());
        assert!(out.iter().all(|b| *b == 0));
    }

    #[test]
    fn only_a_tag_mismatch_is_denied() {
        assert_eq!(open_error(STATUS_AUTH_TAG_MISMATCH), PlatformError::Denied);
        assert_eq!(
            open_error(0xC000_000Du32 as i32),
            PlatformError::Os(0xC000_000D)
        );
    }

    #[test]
    fn a_v7_stamp_keeps_the_time_and_the_random_bits() {
        let u = stamp_v7(0x0123_4567_89AB, [0xFF; 16]);
        assert_eq!(u[..6], [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB]);
        assert_eq!(u[6], 0x7F);
        assert_eq!(u[7], 0xFF);
        assert_eq!(u[8], 0xBF);
        assert_eq!(u[9..], [0xFF; 7]);
        let u = stamp_v7(0, [0; 16]);
        assert_eq!((u[6], u[8]), (0x70, 0x80));
    }

    #[test]
    fn only_success_passes_a_signature_check() {
        assert_eq!(verdict(0), Ok(true));
        assert_eq!(verdict(STATUS_INVALID_SIGNATURE), Ok(false));
        // A failure and two informational statuses: none is a pass.
        for status in [0xC000_000Du32 as i32, 0x4000_0000, 1] {
            assert!(verdict(status).is_err(), "{status:#x}");
        }
    }

    #[test]
    fn wiping_returns_the_bytes_and_leaves_zeroes() {
        let mut buf = *b"plain";
        // SAFETY: `buf` is valid for its length.
        let copy = unsafe { copy_and_wipe(buf.as_mut_ptr(), buf.len()) };
        assert_eq!(copy, b"plain");
        assert_eq!(buf, [0; 5]);
        // SAFETY: a zero length reads nothing.
        assert!(unsafe { copy_and_wipe(ptr::null_mut(), 0) }.is_empty());
    }

    #[test]
    fn only_a_shortage_or_a_missing_service_escapes_denied() {
        // ERROR_INVALID_DATA, NTE_BAD_DATA, NTE_BAD_KEY_STATE.
        for code in [13, 0x8009_0005, 0x8009_000B] {
            assert_eq!(unprotect_error(code), PlatformError::Denied, "{code:#x}");
        }
        for code in [ERROR_NOT_ENOUGH_MEMORY, RPC_S_SERVER_UNAVAILABLE] {
            assert_eq!(unprotect_error(code), PlatformError::Os(code.into()));
        }
    }
}
