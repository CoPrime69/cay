//! The Recycle Bin's size limit, from the user's per-volume Bin settings and Explorer's policies.
//!
//! `SHQueryRecycleBin` reports what the Bin holds now, not its limit, so it is not used here.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use cay_platform::{PlatformError, Result};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};

use super::verbatim;
use crate::error::{from_win32, last_error};

/// The longest Win32 path, in UTF-16 units.
const MAX_PATH_UNITS: usize = 32_768;
/// Where Explorer keeps each volume's Bin settings, under a key named by the volume's GUID.
const BITBUCKET: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\";
/// Explorer's group policies, set for the machine (HKLM) or the user (HKCU).
const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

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
    let policies = wide_str(POLICIES);
    let policy = |value| -> Result<Vec<u32>> {
        let machine = dword(HKEY_LOCAL_MACHINE, &policies, value)?;
        Ok(machine
            .into_iter()
            .chain(dword(HKEY_CURRENT_USER, &policies, value)?)
            .collect())
    };
    let percent = policy("RecycleBinSize")?.into_iter().min();
    Settings {
        no_recycle: policy("NoRecycleFiles")?.iter().any(|&v| v != 0),
        nuke_on_delete: dword(HKEY_CURRENT_USER, &key, "NukeOnDelete")?.unwrap_or(0) != 0,
        max_capacity_mb: dword(HKEY_CURRENT_USER, &key, "MaxCapacity")?,
        percent,
        volume: if percent.is_some() {
            volume_size(id)?
        } else {
            0
        },
    }
    .quota()
}

/// What decides a volume's Bin size.
struct Settings {
    /// The `NoRecycleFiles` policy, for the machine or the user: every delete is permanent.
    no_recycle: bool,
    /// The volume's own "Don't move files to the Recycle Bin" (`NukeOnDelete`).
    nuke_on_delete: bool,
    /// The volume's Bin size in MiB (`MaxCapacity`), `None` when it has no Bin settings.
    max_capacity_mb: Option<u32>,
    /// The smallest `RecycleBinSize` policy: a percentage of every volume.
    percent: Option<u32>,
    /// The volume's size in bytes, read only when `percent` is set.
    volume: u64,
}

impl Settings {
    fn quota(&self) -> Result<u64> {
        if self.no_recycle || self.nuke_on_delete {
            return Ok(0);
        }
        let own = u64::from(self.max_capacity_mb.ok_or(PlatformError::NotFound)?) << 20;
        Ok(self
            .percent
            .map_or(own, |p| own.min(self.volume / 100 * u64::from(p.min(100)))))
    }
}

/// The size in bytes of the volume with GUID `id`.
fn volume_size(id: &str) -> Result<u64> {
    let root = wide_str(&format!(r"\\?\Volume{id}\"));
    let mut total = 0u64;
    // SAFETY: `root` is NUL-terminated and `total` is writable; the other outputs are optional.
    if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), ptr::null_mut(), &mut total, ptr::null_mut()) }
        == 0
    {
        return Err(last_error());
    }
    Ok(total)
}

/// A DWORD value under `hive`\`key`, `None` when the key or value is absent.
fn dword(hive: HKEY, key: &[u16], value: &str) -> Result<Option<u32>> {
    let value = wide_str(value);
    let mut data = 0u32;
    let mut size = size_of::<u32>() as u32;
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

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn settings() -> Settings {
        Settings {
            no_recycle: false,
            nuke_on_delete: false,
            max_capacity_mb: Some(1024),
            percent: None,
            volume: 0,
        }
    }

    #[test]
    fn the_quota_is_the_volumes_capacity_in_mib() {
        assert_eq!(settings().quota(), Ok(GIB));
    }

    #[test]
    fn a_volume_or_policy_that_deletes_outright_keeps_nothing() {
        let nuke = Settings {
            nuke_on_delete: true,
            ..settings()
        };
        let policy = Settings {
            no_recycle: true,
            ..settings()
        };
        assert_eq!(nuke.quota(), Ok(0));
        assert_eq!(policy.quota(), Ok(0));
    }

    #[test]
    fn the_size_policy_caps_the_quota_by_percent() {
        let capped = Settings {
            percent: Some(1),
            volume: 50 * GIB,
            ..settings()
        };
        let loose = Settings {
            percent: Some(10),
            volume: 50 * GIB,
            ..settings()
        };
        let zero = Settings {
            percent: Some(0),
            volume: 50 * GIB,
            ..settings()
        };
        assert_eq!(capped.quota(), Ok(50 * GIB / 100));
        assert_eq!(loose.quota(), Ok(GIB));
        assert_eq!(zero.quota(), Ok(0));
    }

    #[test]
    fn a_volume_without_bin_settings_is_not_found() {
        let none = Settings {
            max_capacity_mb: None,
            ..settings()
        };
        assert_eq!(none.quota(), Err(PlatformError::NotFound));
    }
}
