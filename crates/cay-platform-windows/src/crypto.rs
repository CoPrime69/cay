//! `Crypto` on DPAPI and CNG (docs/architecture.md, "Windows backend").

use std::io::{ErrorKind, Read};
use std::ptr;

use cay_platform::{Crypto, PlatformError, Result};
use windows_sys::Win32::Foundation::{LocalFree, STATUS_INVALID_SIGNATURE};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_ECCKEY_BLOB, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALG_HANDLE,
    BCRYPT_ECDSA_PUBLIC_P256_MAGIC, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptCreateHash, BCryptDestroyHash, BCryptDestroyKey,
    BCryptFinishHash, BCryptGenRandom, BCryptHashData, BCryptImportKeyPair, BCryptVerifySignature,
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use crate::error::{INVALID, from_io, last_error};

/// A raw `r || s` signature on P-256.
const SIG_LEN: usize = 64;
/// An uncompressed SEC1 public key: `0x04 || x || y`.
const KEY_LEN: usize = 65;
const READ_CHUNK: usize = 64 * 1024;

/// [`Crypto`] on DPAPI (user scope) and CNG's built-in algorithm handles, so nothing is opened or
/// cached. `verify_p256` takes a raw 64-byte `r || s` signature and a 65-byte uncompressed public
/// key over the message's SHA-256: a malformed signature or a wrong one is `Ok(false)`, a malformed
/// key is an error, and neither ever passes.
#[derive(Debug, Default)]
pub struct WinCrypto;

fn check(status: i32) -> Result<()> {
    if status >= 0 {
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

    /// `Denied` for anything this user cannot decrypt: tampered, truncated or another user's.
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
            return Err(PlatformError::Denied);
        }
        Ok(take(out))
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
            assert!(status >= 0, "the system RNG failed: {status:#x}");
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
        if status == STATUS_INVALID_SIGNATURE {
            return Ok(false);
        }
        check(status).map(|()| true)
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
}
