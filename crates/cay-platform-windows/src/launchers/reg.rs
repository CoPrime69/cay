//! The few registry calls the launchers need.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;

use cay_platform::Result;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY, KEY_READ, REG_DWORD, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};

use crate::error::from_win32;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

/// A string value; `None` when it is missing, empty or of another type.
pub(super) fn string(hive: HKEY, key: &str, value: &str) -> Option<String> {
    let (key, value) = (wide(key), wide(value));
    let mut buf = vec![0u16; 512];
    loop {
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: both names are NUL-terminated, and `buf` is writable for `size` bytes.
        let status = unsafe {
            RegGetValueW(
                hive,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        match status {
            ERROR_MORE_DATA if buf.len() < 1 << 16 => buf.resize(buf.len() * 4, 0),
            ERROR_SUCCESS => {
                let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                let s = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
                return (!s.is_empty()).then_some(s);
            }
            _ => return None,
        }
    }
}

pub(super) fn dword(hive: HKEY, key: &str, value: &str) -> Option<u32> {
    let (key, value) = (wide(key), wide(value));
    let (mut data, mut size) = (0u32, 4u32);
    // SAFETY: both names are NUL-terminated, and `data` is writable for `size` bytes.
    let status = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut data).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}

fn set(hive: HKEY, key: &str, value: &str, kind: u32, data: &[u8]) -> Result<()> {
    let (key, value) = (wide(key), wide(value));
    // SAFETY: both names are NUL-terminated, and `data` is readable for its own length.
    let status = unsafe {
        RegSetKeyValueW(
            hive,
            key.as_ptr(),
            value.as_ptr(),
            kind,
            data.as_ptr().cast(),
            data.len() as u32,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(from_win32(status))
    }
}

pub(super) fn set_string(hive: HKEY, key: &str, value: &str, data: &str) -> Result<()> {
    let bytes: Vec<u8> = wide(data).iter().flat_map(|c| c.to_le_bytes()).collect();
    set(hive, key, value, REG_SZ, &bytes)
}

pub(super) fn set_dword(hive: HKEY, key: &str, value: &str, data: u32) -> Result<()> {
    set(hive, key, value, REG_DWORD, &data.to_le_bytes())
}

/// The names of a key's subkeys; none when it is missing.
pub(super) fn subkeys(hive: HKEY, key: &str) -> Vec<String> {
    let name = wide(key);
    let mut k: HKEY = ptr::null_mut();
    // SAFETY: `name` is NUL-terminated and `k` is writable.
    if unsafe { RegOpenKeyExW(hive, name.as_ptr(), 0, KEY_READ, &mut k) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut out = Vec::new();
    // A key name is at most 255 characters.
    let mut buf = [0u16; 256];
    for i in 0.. {
        let mut len = buf.len() as u32;
        // SAFETY: `k` is open, `buf` is writable for `len` characters, and the rest may be null.
        let status = unsafe {
            RegEnumKeyExW(
                k,
                i,
                buf.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
    }
    // SAFETY: opened above and closed once.
    unsafe { RegCloseKey(k) };
    out
}
