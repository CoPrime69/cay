//! The Recycle Bin's size limit, from the user's per-volume Bin settings.
//!
//! `SHQueryRecycleBin` reports what the Bin holds now, not its limit, so it is not used here.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use cay_platform::{PlatformError, Result};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::Storage::FileSystem::{
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};

use super::verbatim;
use crate::error::{from_win32, last_error};

/// The longest Win32 path, in UTF-16 units.
const MAX_PATH_UNITS: usize = 32_768;
/// Where Explorer keeps each volume's Bin settings, under a key named by the volume's GUID.
const BITBUCKET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\";

/// The GUID (`{...}`) of the volume that holds `path`, which must be absolute.
pub(super) fn volume_id(path: &Path) -> Result<String> {
    let path = wide(verbatim(path).as_os_str());
    let mut mount = vec![0u16; MAX_PATH_UNITS];
    // SAFETY: `path` is NUL-terminated and `mount` is writable for its stated length.
    if unsafe { GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } == 0 {
        return Err(last_error());
    }
    // The mount point comes back as given, `\\?\` included; the next call wants it without.
    let len = mount.iter().position(|&c| c == 0).unwrap_or(mount.len());
    let start = if mount[..len].starts_with(&wide_str(r"\\?\")[..4]) {
        4
    } else {
        0
    };
    let mount: Vec<u16> = mount[start..=len].to_vec();
    // A volume GUID path is `\\?\Volume{GUID}\`, 49 units and a NUL.
    let mut name = [0u16; 50];
    // SAFETY: `mount` is NUL-terminated and `name` is writable for its stated length.
    if unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    } == 0
    {
        return Err(last_error());
    }
    let name = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
    match (name.find('{'), name.find('}')) {
        (Some(a), Some(b)) if a < b => Ok(name[a..=b].to_owned()),
        _ => Err(PlatformError::NotFound),
    }
}

/// The Bin's size limit in bytes on the volume with GUID `id`: 0 when the volume deletes outright,
/// `NotFound` when it has no Bin settings.
pub(super) fn bin_quota(id: &str) -> Result<u64> {
    let key = wide_str(&format!("{BITBUCKET}{id}"));
    if dword(&key, "NukeOnDelete")?.unwrap_or(0) != 0 {
        return Ok(0);
    }
    let megabytes = dword(&key, "MaxCapacity")?.ok_or(PlatformError::NotFound)?;
    Ok(u64::from(megabytes) << 20)
}

/// A DWORD value under HKCU `key`, `None` when the key or value is absent.
fn dword(key: &[u16], value: &str) -> Result<Option<u32>> {
    let value = wide_str(value);
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: both names are NUL-terminated, and `data` is writable for `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&raw mut data).cast(),
            &mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(Some(data)),
        ERROR_FILE_NOT_FOUND => Ok(None),
        other => Err(from_win32(other)),
    }
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
