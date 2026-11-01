//! `Secrets` on Credential Manager (docs/architecture.md, "Windows backend").

use std::ffi::OsStr;
use std::ptr;

use cay_platform::{Result, Secret, Secrets};
use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};

use crate::error::{INVALID, from_win32, last_error};
use crate::process::launch::wide;

/// [`Secrets`] as generic credentials of the current user, kept on this PC and never roamed.
/// Windows limits a blob to 2560 bytes and refuses a larger one with an `Os` error. A name with
/// a NUL is refused. The bytes are never logged, and `Secret`'s `Debug` hides them.
#[derive(Debug, Default)]
pub struct WinSecrets;

impl Secrets for WinSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        let target = wide(OsStr::new(name))?;
        let mut cred: *mut CREDENTIALW = ptr::null_mut();
        // SAFETY: `target` is NUL-terminated and `cred` is written on success, then read for the
        // blob's stated length and freed once. An empty blob may have a null pointer, not read.
        unsafe {
            if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
                return match GetLastError() {
                    ERROR_NOT_FOUND => Ok(None),
                    code => Err(from_win32(code)),
                };
            }
            let c = &*cred;
            let bytes = if c.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
            };
            CredFree(cred.cast());
            Ok(Some(Secret(bytes)))
        }
    }

    fn put(&self, name: &str, s: &Secret) -> Result<()> {
        let mut target = wide(OsStr::new(name))?;
        let size = u32::try_from(s.0.len()).map_err(|_| INVALID)?;
        // SAFETY: all-zero is valid for this plain struct: null pointers and zero counts.
        let mut cred: CREDENTIALW = unsafe { std::mem::zeroed() };
        cred.Type = CRED_TYPE_GENERIC;
        cred.TargetName = target.as_mut_ptr();
        cred.CredentialBlobSize = size;
        cred.CredentialBlob = s.0.as_ptr().cast_mut();
        cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
        // SAFETY: `cred`'s pointers borrow `target` and `s`, which outlive the call and are only read.
        if unsafe { CredWriteW(&cred, 0) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        let target = wide(OsStr::new(name))?;
        // SAFETY: `target` is NUL-terminated.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }
}
