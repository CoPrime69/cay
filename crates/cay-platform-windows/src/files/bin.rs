//! Finding recycled items in the Recycle Bin folder and putting them back with its "undelete"
//! verb; Windows has no restore API.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use cay_platform::{PlatformError, Result};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, FILETIME, PROPERTYKEY};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantClear, PropVariantToBSTR, PropVariantToFileTime,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_FASTPROPERTIESONLY, IPropertyStore};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, FOLDERID_RecycleBinFolder,
    IContextMenu, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI,
    SHGetKnownFolderItem, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, HMENU, SW_SHOWNORMAL};
use windows_core::{GUID, Interface, s};

use super::{plain, verbatim};
use crate::error::{from_hresult, from_win32};

/// The property set of a recycled item's origin (`FMTID_Displaced`).
const DISPLACED: GUID = GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871);
/// `System.Recycle.DeletedFrom`: the folder the item was deleted from.
const DELETED_FROM: PROPERTYKEY = PROPERTYKEY {
    fmtid: DISPLACED,
    pid: 2,
};
/// `System.Recycle.DateDeleted`, kept to the second.
const DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: DISPLACED,
    pid: 3,
};
/// `System.ItemNameDisplay`: the item's original name.
const NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 10,
};
/// How far a receipt time may be from the Bin's deletion time, which is kept to the second (est.).
const SLACK: Duration = Duration::from_secs(2);
/// Bin items read per enumeration call.
const BATCH: usize = 64;
/// The command ids the context menu may use.
const LAST_ID: u32 = 0x7FFF;

/// Puts `items` back where they were deleted from. Restores nothing when one is no longer in the
/// Bin (`NotFound`) or its original path is taken (`Os(ERROR_ALREADY_EXISTS)`). Each path is
/// checked again just before its own undelete, so one taken meanwhile stops the restore there
/// and leaves it and the rest in the Bin.
pub(super) fn restore(items: &[(PathBuf, SystemTime)]) -> Result<()> {
    let mut targets = Vec::with_capacity(items.len());
    for ((path, _), found) in items.iter().zip(find(items)?) {
        let (entry, _) = found.ok_or(PlatformError::NotFound)?;
        vacant(path)?;
        targets.push((path, entry));
    }
    targets.iter().try_for_each(|(path, entry)| {
        vacant(path)?;
        undelete(entry)
    })
}

/// `Os(ERROR_ALREADY_EXISTS)` when something occupies `path`: undelete over it opens a "Replace
/// or Skip" dialog even with UI off.
fn vacant(path: &Path) -> Result<()> {
    if fs::symlink_metadata(verbatim(path)).is_ok() {
        return Err(from_win32(ERROR_ALREADY_EXISTS.0));
    }
    Ok(())
}

/// For each item, the Bin entry deleted from its path nearest its time, within [`SLACK`].
fn find(items: &[(PathBuf, SystemTime)]) -> Result<Vec<Option<(IShellItem, Duration)>>> {
    let wanted: Vec<(String, String)> = items
        .iter()
        .map(|(p, _)| {
            let p = plain(p);
            let folder = p.parent().map(fold).unwrap_or_default();
            let name = p
                .file_name()
                .map(|n| fold(Path::new(n)))
                .unwrap_or_default();
            (folder, name)
        })
        .collect();
    let mut best: Vec<Option<(IShellItem, Duration)>> = vec![None; items.len()];
    // SAFETY: COM is initialised on this thread; the result is an owned interface.
    let bin: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) }
            .map_err(from_hresult)?;
    // SAFETY: the Bin folder item is alive.
    let entries: IEnumShellItems =
        unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.map_err(from_hresult)?;
    loop {
        let mut batch: [Option<IShellItem>; BATCH] = std::array::from_fn(|_| None);
        let mut got = 0u32;
        // SAFETY: the enumerator is alive and `batch` holds BATCH empty slots.
        unsafe { entries.Next(&mut batch, Some(&mut got)) }.map_err(from_hresult)?;
        if got == 0 {
            break;
        }
        for entry in batch.into_iter().flatten() {
            // An entry whose origin cannot be read is not one Cay recycled.
            let Some((folder, name, deleted)) = origin(&entry) else {
                continue;
            };
            for (i, (_, at)) in items.iter().enumerate() {
                let so_far = best[i].as_ref().map(|(_, g)| *g);
                if let Some(gap) = closer((&wanted[i].0, *at), (&folder, deleted), so_far)
                    && names_match(&entry, &name, &wanted[i].1)
                {
                    best[i] = Some((entry.clone(), gap));
                }
            }
        }
    }
    Ok(best)
}

/// How far a Bin entry (its origin folder and deletion time) is from a receipt item (its folder
/// and recycle time), when it was deleted from that folder within [`SLACK`] and is nearer than
/// the best gap `so_far`; `None` otherwise.
fn closer(
    item: (&str, SystemTime),
    entry: (&str, SystemTime),
    so_far: Option<Duration>,
) -> Option<Duration> {
    let gap = entry
        .1
        .duration_since(item.1)
        .unwrap_or_else(|e| e.duration());
    (item.0 == entry.0 && gap <= SLACK && so_far.is_none_or(|g| gap < g)).then_some(gap)
}

/// Whether a Bin entry shown as `shown` is the item first named `name` (both folded). Windows may
/// hide a known extension in the shown name; the entry's own file in the Bin keeps it.
fn names_match(entry: &IShellItem, shown: &str, name: &str) -> bool {
    if shown == name {
        return true;
    }
    let want = Path::new(name);
    let (Some(stem), Some(ext)) = (want.file_stem(), want.extension()) else {
        return false;
    };
    if shown != stem.to_string_lossy() {
        return false;
    }
    stored(entry).is_some_and(|file| Path::new(&fold(&file)).extension() == Some(ext))
}

/// The entry's own file in the Bin (`$R...`).
fn stored(entry: &IShellItem) -> Option<PathBuf> {
    // SAFETY: the entry is alive; the returned string is freed below.
    let file = unsafe { entry.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    // SAFETY: GetDisplayName returned a NUL-terminated string.
    let path = unsafe { file.to_string() }.ok();
    // SAFETY: the string came from the shell's task allocator and is not used after this.
    unsafe { CoTaskMemFree(Some(file.0 as _)) };
    path.map(PathBuf::from)
}

/// The folder an entry was deleted from, its shown name (both folded) and its deletion time.
fn origin(entry: &IShellItem) -> Option<(String, String, SystemTime)> {
    let entry: IShellItem2 = entry.cast().ok()?;
    // SAFETY: the entry is alive and the keys outlive the call.
    let store: IPropertyStore = unsafe {
        entry.GetPropertyStoreForKeys(&[DELETED_FROM, NAME, DATE_DELETED], GPS_FASTPROPERTIESONLY)
    }
    .ok()?;
    let folder = Value::get(&store, &DELETED_FROM)?.string()?;
    let name = Value::get(&store, &NAME)?.string()?;
    let deleted = Value::get(&store, &DATE_DELETED)?.time()?;
    Some((
        fold(&plain(Path::new(&folder))),
        fold(Path::new(&name)),
        deleted,
    ))
}

/// Invokes an entry's "undelete" verb, which moves it back to where it was deleted from.
fn undelete(entry: &IShellItem) -> Result<()> {
    let file = stored(entry);
    // SAFETY: the entry is alive.
    let menu: IContextMenu =
        unsafe { entry.BindToHandler(None, &BHID_SFUIObject) }.map_err(from_hresult)?;
    let popup = Popup::new()?;
    // SAFETY: the handler is alive and `popup` is a menu this thread owns.
    unsafe { menu.QueryContextMenu(popup.0, 0, 1, LAST_ID, CMF_NORMAL) }
        .ok()
        .map_err(from_hresult)?;
    let info = CMINVOKECOMMANDINFO {
        cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: s!("undelete"),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is filled in as the call requires and outlives it.
    unsafe { menu.InvokeCommand(&info) }.map_err(from_hresult)?;
    // The verb moves the item's `$R` file back but leaves its `$I` record, which the Bin no longer
    // shows; remove that record once the item is out of the Bin.
    if let Some(file) = file
        && let Some(record) = record_of(&file)
        && fs::symlink_metadata(verbatim(&file)).is_err()
    {
        let _ = fs::remove_file(verbatim(&record));
    }
    Ok(())
}

/// The `$I` record beside a Bin file named `$R<id>`, which keeps the item's origin.
fn record_of(file: &Path) -> Option<PathBuf> {
    let id = file.file_name()?.to_str()?.strip_prefix("$R")?;
    Some(file.with_file_name(format!("$I{id}")))
}

/// An empty popup menu for a context menu handler to fill, destroyed on drop.
struct Popup(HMENU);

impl Popup {
    fn new() -> Result<Popup> {
        // SAFETY: no preconditions; the menu is owned by the guard.
        unsafe { CreatePopupMenu() }
            .map(Popup)
            .map_err(from_hresult)
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: the menu was created by this guard and is not used after this.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// One property value, cleared on drop.
struct Value(PROPVARIANT);

impl Value {
    fn get(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<Value> {
        // SAFETY: the store is alive; the value is owned by the guard.
        unsafe { store.GetValue(key) }.ok().map(Value)
    }

    fn string(&self) -> Option<String> {
        // SAFETY: the value is initialised; the BSTR is owned and freed on drop.
        let s = unsafe { PropVariantToBSTR(&self.0) }.ok()?.to_string();
        (!s.is_empty()).then_some(s)
    }

    fn time(&self) -> Option<SystemTime> {
        // SAFETY: the value is initialised.
        let ft = unsafe { PropVariantToFileTime(&self.0, PSTF_UTC) }.ok()?;
        from_filetime(ft)
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        // SAFETY: the value came from GetValue and is not used after this.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

/// A FILETIME (100 ns ticks since 1601, UTC) as a `SystemTime`; `None` for a zero time.
fn from_filetime(ft: FILETIME) -> Option<SystemTime> {
    /// 1601-01-01 to 1970-01-01, in 100 ns ticks.
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    if ticks == 0 {
        return None;
    }
    let unix = |t: u64| Duration::from_nanos(t.saturating_mul(100));
    if ticks >= UNIX_EPOCH_TICKS {
        SystemTime::UNIX_EPOCH.checked_add(unix(ticks - UNIX_EPOCH_TICKS))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(unix(UNIX_EPOCH_TICKS - ticks))
    }
}

/// A path as a comparison key: no `\\?\` prefix, no trailing separator, lower case.
fn fold(p: &Path) -> String {
    plain(p)
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetimes_convert_to_system_time() {
        let at = |ticks: u64| FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        assert_eq!(
            from_filetime(at(116_444_736_000_000_000)),
            Some(SystemTime::UNIX_EPOCH)
        );
        assert_eq!(
            from_filetime(at(116_444_736_010_000_000)),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        );
        assert_eq!(from_filetime(at(0)), None);
    }

    #[test]
    fn the_nearest_entry_from_the_same_folder_within_the_slack_matches() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let secs = Duration::from_secs;
        let here = r"c:\temp";
        // Kept to the second, so the Bin's time may be just before or after the receipt's.
        assert_eq!(
            closer((here, at), (here, at - secs(1)), None),
            Some(secs(1))
        );
        assert_eq!(
            closer((here, at), (here, at + secs(2)), None),
            Some(secs(2))
        );
        assert_eq!(closer((here, at), (here, at + secs(3)), None), None);
        assert_eq!(closer((here, at), (r"c:\other", at), None), None);
        // Two entries from the same path: the nearer one wins, whichever comes first.
        assert_eq!(closer((here, at), (here, at), Some(secs(1))), Some(secs(0)));
        assert_eq!(
            closer((here, at), (here, at + secs(2)), Some(secs(1))),
            None
        );
        assert_eq!(
            closer((here, at), (here, at + secs(1)), Some(secs(1))),
            None
        );
    }

    #[test]
    fn a_bin_files_record_is_its_i_twin() {
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1\");
        assert_eq!(
            record_of(&bin.join("$R0HZKFX.txt")),
            Some(bin.join("$I0HZKFX.txt"))
        );
        assert_eq!(record_of(&bin.join("$I0HZKFX.txt")), None);
        assert_eq!(record_of(&bin.join("desktop.ini")), None);
    }

    #[test]
    fn keys_ignore_prefix_case_and_trailing_separator() {
        assert_eq!(
            fold(Path::new(r"\\?\C:\Temp\A\")),
            fold(Path::new(r"c:\temp\a"))
        );
        assert_ne!(fold(Path::new(r"C:\Temp\A")), fold(Path::new(r"C:\Temp\B")));
    }
}
