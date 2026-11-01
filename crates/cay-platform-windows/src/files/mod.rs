//! `Files` on the shell's Recycle Bin (docs/architecture.md, "Windows backend").

mod bin;
mod op;
mod quota;

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{fs, panic, thread};

use cay_platform::{Files, PlatformError, RecycleReceipt, Result, STAGING_SUFFIX};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_FILE_EXISTS, ERROR_FILE_TOO_LARGE,
    GetLastError,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetLongPathNameW, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

use crate::error::{from_hresult, from_io, from_win32, last_error};
use crate::process::launch::wide;

/// How often a running recycle asks the caller's `stop` (est.).
const POLL: Duration = Duration::from_millis(10);

/// [`Files`] on the shell's `IFileOperation` and Recycle Bin folder.
///
/// - `recycle` first sizes every path (a folder's files summed, links not followed) and refuses
///   the whole call with `Os(ERROR_FILE_TOO_LARGE)` when the paths on one volume add up to more
///   than that volume's [`bin_quota`](Files::bin_quota), or when that quota is 0, because the
///   shell would destroy them instead of recycling them. A path inside a `$Recycle.Bin` folder,
///   or on a volume without Bin settings, is refused with `Unsupported`. Then one `IFileOperation` recycles them
///   in order (`FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING`, no other UI, stop at the first
///   failure). Its progress sink refuses the next item, or the next progress step of the current
///   one, once `stop` has returned true; a shell item moves as one rename into the Bin, so it is
///   either there or still in place. The sink also refuses, with `Unsupported`, an item the shell
///   is about to destroy rather than recycle, which it does for some paths with no warning. The
///   nuke warning is the last guard: for an item over the quota the shell asks "permanently
///   delete it?" in a dialog even with no other UI, which blocks the call, `stop` included, until
///   answered. A failure other than a stop puts back the items already recycled, so an error
///   leaves every path where it was, and so does an end without a stop before every item reached
///   the Bin. When an item cannot be put back it stays in the Bin and the call fails with
///   `restore`'s error for it (`NotFound`, `Os(ERROR_ALREADY_EXISTS)`, ...) instead of the first
///   failure. Each receipt path is the long form, every 8.3 short name expanded, since the Bin
///   records that form; each receipt time is when the shell started moving the item.
/// - `restore` finds each item in the Recycle Bin folder by original path and deletion time
///   (the Bin keeps the time to the second, so the nearest within 2 s (est.)) whose `$I` record
///   gives the item's whole original path, since a shown name may hide its extension;
///   then it invokes each
///   one's "undelete" verb and removes the `$I` record the verb leaves behind. It restores nothing
///   and is `NotFound` when an item is no longer in the Bin, and `Os(ERROR_ALREADY_EXISTS)` when
///   something now occupies an original path: the verb would otherwise open a "Replace or Skip"
///   dialog even with UI turned off.
/// - `bin_quota` is the volume's Recycle Bin size (`MaxCapacity` under the user's per-volume
///   `BitBucket` key, capped by the `RecycleBinSize` policy's percentage of the volume), 0 when
///   the volume (`NukeOnDelete`) or the `NoRecycleFiles` policy deletes outright, and `NotFound`
///   for a volume without Bin settings (a network share, or a drive Explorer has never listed).
///
/// Shell COM runs on a new single-threaded-apartment thread for each call; `stop` stays on the
/// calling thread, asked between the files of the sizing walk and every 10 ms (est.) while the
/// shell works. Every path Cay's own calls use carries the `\\?\` prefix; the shell gets the plain
/// absolute path because it rejects the prefix, and it parses paths longer than `MAX_PATH`.
#[derive(Debug, Default)]
pub struct WinFiles;

impl Files for WinFiles {
    fn recycle(&self, paths: &[PathBuf], stop: &mut dyn FnMut() -> bool) -> Result<RecycleReceipt> {
        let stopped = RecycleReceipt {
            items: Vec::new(),
            size: 0,
        };
        let mut items = Vec::with_capacity(paths.len());
        let mut volumes = Vec::with_capacity(paths.len());
        for p in paths {
            let path = std::path::absolute(p).map_err(|e| from_io(&e))?;
            // Checked again in the long form, since a short name can spell the Bin folder too.
            if in_recycle_bin(&path) {
                return Err(PlatformError::Unsupported);
            }
            let path = long(&path)?;
            if in_recycle_bin(&path) {
                return Err(PlatformError::Unsupported);
            }
            let Some(size) = tree_size(&path, stop)? else {
                return Ok(stopped);
            };
            volumes.push((quota::volume_id(&path).map_err(no_bin)?, size));
            items.push(op::Item { path, size });
        }
        fits(&volumes, quota::bin_quota)?;
        if items.is_empty() || stop() {
            return Ok(stopped);
        }
        let flag = Arc::new(AtomicBool::new(false));
        let sink_flag = Arc::clone(&flag);
        let moved = on_sta(
            || op::recycle(&items, sink_flag),
            || {
                if stop() {
                    flag.store(true, Ordering::Relaxed);
                }
            },
        )?;
        Ok(RecycleReceipt {
            size: moved.iter().map(|&(i, _)| items[i].size).sum(),
            items: moved
                .into_iter()
                .map(|(i, at)| (items[i].path.clone(), at))
                .collect(),
        })
    }

    fn restore(&self, r: &RecycleReceipt) -> Result<()> {
        if r.items.is_empty() {
            return Ok(());
        }
        on_sta(|| bin::restore(&r.items), || {})
    }

    fn bin_quota(&self, vol: &Path) -> Result<u64> {
        let vol = std::path::absolute(vol).map_err(|e| from_io(&e))?;
        quota::bin_quota(&quota::volume_id(&vol)?)
    }

    fn create_dir(&self, path: &Path) -> Result<()> {
        fs::create_dir(verbatim(
            &std::path::absolute(path).map_err(|e| from_io(&e))?,
        ))
        .map_err(|e| match e.raw_os_error() {
            Some(c) if is_taken(c as u32) => PlatformError::Busy,
            _ => from_io(&e),
        })
    }

    fn rename_no_replace(&self, from: &Path, to: &Path) -> Result<()> {
        let from =
            wide(verbatim(&std::path::absolute(from).map_err(|e| from_io(&e))?).as_os_str())?;
        let to = wide(verbatim(&std::path::absolute(to).map_err(|e| from_io(&e))?).as_os_str())?;
        // SAFETY: both are NUL-terminated wide strings that outlive the call. Leaving out
        // MOVEFILE_REPLACE_EXISTING is what makes an existing `to` an error.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
            // SAFETY: reads this thread's last error, with no arguments.
            let code = unsafe { GetLastError() };
            return Err(if is_taken(code) {
                PlatformError::Busy
            } else {
                from_win32(code)
            });
        }
        Ok(())
    }

    fn dir_is_empty(&self, path: &Path) -> Result<bool> {
        let path = verbatim(&std::path::absolute(path).map_err(|e| from_io(&e))?);
        let mut entries = fs::read_dir(path).map_err(|e| from_io(&e))?;
        match entries.next() {
            None => Ok(true),
            Some(Ok(_)) => Ok(false),
            Some(Err(e)) => Err(from_io(&e)),
        }
    }

    fn remove_staging_dir(&self, path: &Path) -> Result<()> {
        if !path.to_string_lossy().ends_with(STAGING_SUFFIX) {
            return Err(PlatformError::Denied);
        }
        let path = verbatim(&std::path::absolute(path).map_err(|e| from_io(&e))?);
        // Removing a junction ignores what its target holds, so "empty" would prove nothing.
        if fs::symlink_metadata(&path)
            .map_err(|e| from_io(&e))?
            .is_symlink()
        {
            return Err(PlatformError::Denied);
        }
        fs::remove_dir(path).map_err(|e| match e.raw_os_error() {
            Some(c) if c as u32 == ERROR_DIR_NOT_EMPTY => PlatformError::Busy,
            _ => from_io(&e),
        })
    }

    fn clean_name(&self, raw: &str) -> Option<String> {
        clean_name(raw)
    }
}

/// The longest name [`clean_name`] returns, in UTF-16 units: NTFS's 255 less the staging name's dot and
/// [`STAGING_SUFFIX`].
const NAME_MAX: usize = 255 - 1 - STAGING_SUFFIX.len();

/// Reserved and control characters stripped, surrounding spaces and trailing dots trimmed. `None` when
/// nothing is left, the name is too long, or it is a device name such as `CON`. The `\\?\` prefix on
/// Cay's paths would let those through, leaving something Explorer can neither open nor delete.
fn clean_name(raw: &str) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect();
    let name = kept
        .trim()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = name.split('.').next().unwrap_or("").trim().to_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    let device = numbered
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        );
    let fits = name.encode_utf16().count() <= NAME_MAX;
    (!name.is_empty() && !device && fits).then(|| name.to_string())
}

fn is_taken(code: u32) -> bool {
    code == ERROR_ALREADY_EXISTS || code == ERROR_FILE_EXISTS
}

/// `Os(ERROR_FILE_TOO_LARGE)` when the sizes on one volume add up to more than its quota, or its
/// quota is 0: the Bin would not keep them all. `Unsupported` when a volume has no Bin settings.
fn fits(sizes: &[(String, u64)], quota: impl Fn(&str) -> Result<u64>) -> Result<()> {
    let mut per_volume: HashMap<&str, u64> = HashMap::new();
    for (volume, size) in sizes {
        *per_volume.entry(volume).or_default() += size;
    }
    for (volume, size) in per_volume {
        let quota = quota(volume).map_err(no_bin)?;
        if quota == 0 || size > quota {
            return Err(from_win32(ERROR_FILE_TOO_LARGE));
        }
    }
    Ok(())
}

/// A sized path whose volume or Bin settings are `NotFound` is not a missing path: it is on a
/// volume without a Bin, such as a share, so it cannot be recycled.
fn no_bin(e: PlatformError) -> PlatformError {
    match e {
        PlatformError::NotFound => PlatformError::Unsupported,
        e => e,
    }
}

/// Whether `path` is in a volume's `$Recycle.Bin` folder, where a delete is permanent.
fn in_recycle_bin(path: &Path) -> bool {
    path.components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case("$Recycle.Bin"))
}

/// The bytes under `path`: a file's size, or a folder's files summed without following links;
/// `None` once `stop` returns true, which it is asked before each entry.
fn tree_size(path: &Path, stop: &mut dyn FnMut() -> bool) -> Result<Option<u64>> {
    if stop() {
        return Ok(None);
    }
    let root = fs::symlink_metadata(verbatim(path)).map_err(|e| from_io(&e))?;
    if !root.is_dir() {
        return Ok(Some(root.len()));
    }
    let mut total = 0u64;
    let mut folders = vec![verbatim(path)];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).map_err(|e| from_io(&e))? {
            if stop() {
                return Ok(None);
            }
            let entry = entry.map_err(|e| from_io(&e))?;
            // A directory entry's metadata never follows a link, and costs no extra call here.
            let meta = entry.metadata().map_err(|e| from_io(&e))?;
            if meta.is_dir() {
                folders.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    Ok(Some(total))
}

/// Runs `f` on a new thread in a single-threaded apartment, as shell COM needs, and calls `poll`
/// on this thread every [`POLL`] until `f` returns. Every COM object `f` makes lives and dies on
/// that thread.
fn on_sta<T: Send>(f: impl FnOnce() -> Result<T> + Send, mut poll: impl FnMut()) -> Result<T> {
    let caller = thread::current();
    thread::scope(|s| {
        let worker = thread::Builder::new()
            .name("cay-files".into())
            .spawn_scoped(s, move || {
                let r = Apartment::enter().and_then(|_sta| f());
                caller.unpark();
                r
            })
            .map_err(|e| from_io(&e))?;
        while !worker.is_finished() {
            poll();
            thread::park_timeout(POLL);
        }
        worker.join().unwrap_or_else(|p| panic::resume_unwind(p))
    })
}

/// COM initialised on this thread as a single-threaded apartment until dropped.
struct Apartment;

impl Apartment {
    fn enter() -> Result<Apartment> {
        // SAFETY: called once on a new thread, paired with CoUninitialize in Drop.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
            .ok()
            .map_err(from_hresult)?;
        Ok(Apartment)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: CoInitializeEx succeeded on this thread, and every COM object made on it was
        // released before this guard drops.
        unsafe { CoUninitialize() }
    }
}

/// An existing `path`, plain, with every 8.3 short name in it expanded: the form the Bin's `$I`
/// records keep, so a receipt that keeps it matches them.
fn long(path: &Path) -> Result<PathBuf> {
    let wide = wide(verbatim(path).as_os_str())?;
    let mut buf = vec![0u16; wide.len()];
    loop {
        // SAFETY: `wide` is NUL-terminated and `buf` holds `buf.len()` units.
        let n = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        match n as usize {
            0 => return Err(last_error()),
            // Too small: `n` is the size needed, NUL included.
            n if n >= buf.len() => buf.resize(n, 0),
            n => return Ok(plain(Path::new(&OsString::from_wide(&buf[..n])))),
        }
    }
}

/// `path` with the `\\?\` prefix (`\\?\UNC\` for a share), for Cay's own file calls.
fn verbatim(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let head: OsString = match parts.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(d) => format!(r"\\?\{}:", d as char).into(),
            Prefix::UNC(server, share) => [r"\\?\UNC\".as_ref(), server, r"\".as_ref(), share]
                .into_iter()
                .collect(),
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    let mut out = PathBuf::from(head);
    out.extend(parts);
    out
}

/// `path` without a `\\?\` prefix, the form the shell parses.
fn plain(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let head: OsString = match parts.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::VerbatimDisk(d) => format!("{}:", d as char).into(),
            Prefix::VerbatimUNC(server, share) => [r"\\".as_ref(), server, r"\".as_ref(), share]
                .into_iter()
                .collect(),
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    let mut out = PathBuf::from(head);
    out.extend(parts);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_created_renamed_without_replacing_and_only_staging_is_removed() {
        let root = std::env::temp_dir().join(format!("cay-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files = WinFiles;
        assert_eq!(
            files.create_dir(&root.join("no").join("parent")),
            Err(PlatformError::NotFound)
        );
        files.create_dir(&root).unwrap();
        assert_eq!(files.create_dir(&root), Err(PlatformError::Busy));
        let (a, b) = (root.join("a"), root.join("b"));
        files.create_dir(&a).unwrap();
        files.create_dir(&b).unwrap();
        fs::write(b.join("keep"), "x").unwrap();
        assert_eq!(files.dir_is_empty(&a), Ok(true));
        assert_eq!(files.dir_is_empty(&b), Ok(false));
        let c = root.join("c.cay-partial");
        assert_eq!(files.dir_is_empty(&c), Err(PlatformError::NotFound));
        assert_eq!(
            files.dir_is_empty(&b.join("keep")),
            Err(PlatformError::NotFound)
        );
        assert_eq!(files.rename_no_replace(&a, &b), Err(PlatformError::Busy));
        assert_eq!(
            files.rename_no_replace(&a, &b.join("keep")),
            Err(PlatformError::Busy)
        );
        assert_eq!(fs::read(b.join("keep")).unwrap(), b"x");
        assert!(a.exists());
        assert_eq!(
            files.rename_no_replace(&root.join("gone"), &root.join("d")),
            Err(PlatformError::NotFound)
        );
        files.rename_no_replace(&a, &c).unwrap();
        assert!(c.is_dir() && !a.exists());
        fs::write(c.join("x"), "x").unwrap();
        assert_eq!(files.remove_staging_dir(&c), Err(PlatformError::Busy));
        fs::remove_file(c.join("x")).unwrap();
        files.create_dir(&a).unwrap();
        assert_eq!(files.remove_staging_dir(&a), Err(PlatformError::Denied));
        assert!(a.exists());
        files.remove_staging_dir(&c).unwrap();
        assert_eq!(files.remove_staging_dir(&c), Err(PlatformError::NotFound));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_junction_named_like_staging_is_left_alone() {
        let root = std::env::temp_dir().join(format!("cay-junction-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (target, link) = (root.join("target"), root.join("x.cay-partial"));
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep"), "x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert_eq!(
            WinFiles.remove_staging_dir(&link),
            Err(PlatformError::Denied)
        );
        assert!(link.exists() && target.join("keep").exists());
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn bad_names_are_cleaned_or_refused() {
        assert_eq!(clean_name("  we<ather> bot. "), Some("weather bot".into()));
        assert_eq!(clean_name("..\\..\\win"), Some("....win".into()));
        assert_eq!(clean_name("a\u{7}b\n"), Some("ab".into()));
        assert_eq!(clean_name("console"), Some("console".into()));
        assert_eq!(clean_name("comma"), Some("comma".into()));
        for bad in [
            "",
            "   ",
            "...",
            "<>",
            "con",
            "CON.txt",
            "lpt1",
            "Com9.x",
            "nul ",
            "COM\u{b9}",
            "conin$",
        ] {
            assert_eq!(clean_name(bad), None, "{bad:?}");
        }
        assert!(clean_name(&"a".repeat(NAME_MAX)).is_some());
        assert_eq!(clean_name(&"a".repeat(NAME_MAX + 1)), None);
        // Counted the way NTFS counts: an emoji is two units.
        assert_eq!(clean_name(&"\u{1F600}".repeat(NAME_MAX / 2 + 1)), None);
    }

    proptest::proptest! {
        #[test]
        fn a_clean_name_is_one_legal_component_and_stays_clean(raw in proptest::prelude::any::<String>()) {
            if let Some(n) = clean_name(&raw) {
                proptest::prop_assert!(!n.is_empty());
                proptest::prop_assert!(!n.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c)));
                proptest::prop_assert!(!n.ends_with(|c: char| c == '.' || c.is_whitespace()));
                let parts: Vec<_> = Path::new(&n).components().collect();
                proptest::prop_assert_eq!(parts.len(), 1);
                proptest::prop_assert!(matches!(parts[0], Component::Normal(_)));
                proptest::prop_assert_eq!(clean_name(&n), Some(n));
            }
        }
    }

    #[test]
    fn prefixes_are_added_and_removed() {
        let disk = Path::new(r"C:\a\b.txt");
        let share = Path::new(r"\\host\share\a");
        assert_eq!(verbatim(disk), Path::new(r"\\?\C:\a\b.txt"));
        assert_eq!(verbatim(share), Path::new(r"\\?\UNC\host\share\a"));
        assert_eq!(plain(&verbatim(disk)), disk);
        assert_eq!(plain(&verbatim(share)), share);
        // Already in the asked form: unchanged.
        assert_eq!(plain(disk), disk);
        assert_eq!(verbatim(&verbatim(disk)), verbatim(disk));
    }

    #[test]
    fn sizes_on_one_volume_add_up_against_its_quota() {
        let sizes = |list: &[(&str, u64)]| -> Vec<(String, u64)> {
            list.iter().map(|&(v, s)| (v.to_owned(), s)).collect()
        };
        let too_large = Err(from_win32(ERROR_FILE_TOO_LARGE));
        let quota = |v: &str| Ok(if v == "c" { 10 } else { 0 });
        assert_eq!(fits(&sizes(&[("c", 4), ("c", 6)]), quota), Ok(()));
        // Each fits alone; together they would push each other out of the Bin.
        assert_eq!(fits(&sizes(&[("c", 6), ("c", 5)]), quota), too_large);
        // A volume whose Bin keeps nothing refuses even an empty file.
        assert_eq!(fits(&sizes(&[("c", 1), ("d", 0)]), quota), too_large);
        // Volumes do not add up with each other.
        let quota = |v: &str| Ok(if v == "c" { 10 } else { 8 });
        assert_eq!(fits(&sizes(&[("c", 9), ("d", 8)]), quota), Ok(()));
        // A volume without Bin settings, such as a share, has no Bin to keep them in.
        let missing = |_: &str| Err(PlatformError::NotFound);
        assert_eq!(
            fits(&sizes(&[("c", 1)]), missing),
            Err(PlatformError::Unsupported)
        );
        let unreadable = |_: &str| Err(PlatformError::Denied);
        assert_eq!(
            fits(&sizes(&[("c", 1)]), unreadable),
            Err(PlatformError::Denied)
        );
    }

    #[test]
    fn a_path_inside_a_recycle_bin_folder_is_recognised() {
        assert!(in_recycle_bin(Path::new(
            r"C:\$Recycle.Bin\S-1-5-21-1\$RAB12CD.txt"
        )));
        assert!(in_recycle_bin(Path::new(r"\\?\D:\$RECYCLE.BIN")));
        assert!(!in_recycle_bin(Path::new(r"C:\Users\a\$Recycle.Bin.txt")));
        assert!(!in_recycle_bin(Path::new(r"C:\Users\a\notes")));
    }
}
