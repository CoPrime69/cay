//! `Files` on the shell's Recycle Bin (docs/architecture.md, "Windows backend").

mod bin;
mod op;
mod quota;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::{fs, io, panic, thread};

use cay_platform::{Files, PlatformError, RecycleReceipt, Result};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
    COPYENGINE_E_ACCESSDENIED_READONLY, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_DEST,
    COPYENGINE_E_SHARING_VIOLATION_SRC,
};
use windows_sys::Win32::Foundation::ERROR_FILE_TOO_LARGE;

use crate::error::from_win32;

/// How often a running recycle asks the caller's `stop` (est.).
const POLL: Duration = Duration::from_millis(10);

/// [`Files`] on the shell's `IFileOperation` and Recycle Bin folder.
///
/// - `recycle` first sizes every path (a folder's files summed, links not followed) and refuses
///   the whole call with `Os(ERROR_FILE_TOO_LARGE)` when the paths on one volume add up to more
///   than that volume's [`bin_quota`](Files::bin_quota), because the shell destroys an item too
///   big for the Bin instead of recycling it. Then one `IFileOperation` recycles them in order
///   (`FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING`, no other UI, stop at the first failure).
///   Its progress sink refuses the next item, or the next progress step of the current one,
///   once `stop` has returned true; a shell item moves as one rename into the Bin, so it is
///   either there or still in place. A failure other than a stop puts back the items already
///   recycled, so an error leaves every path where it was (an item that cannot be put back stays
///   in the Bin). Each receipt time is when the shell started moving the item.
/// - `restore` finds each item in the Recycle Bin folder by original path and deletion time
///   (the Bin keeps the time to the second, so the nearest within 2 s (est.)), then invokes each
///   one's "undelete" verb. It restores nothing and is `NotFound` when an item is no longer in
///   the Bin, and `Os(ERROR_ALREADY_EXISTS)` when something now occupies an original path: the
///   verb would otherwise open a "Replace or Skip" dialog even with UI turned off.
/// - `bin_quota` is the volume's Recycle Bin size (`MaxCapacity` under the user's per-volume
///   `BitBucket` key), 0 when the volume deletes outright (`NukeOnDelete`), and `NotFound` for a
///   volume without Bin settings (a network share, or a drive Explorer has never listed).
///
/// Shell COM runs on a new single-threaded-apartment thread for each call; `stop` stays on the
/// calling thread, asked between the files of the sizing walk and every 10 ms (est.) while the
/// shell works. Every path Cay's own calls use carries the `\\?\` prefix; the shell gets the plain
/// absolute path because it rejects the prefix, and it handles paths longer than `MAX_PATH`.
#[derive(Debug, Default)]
pub struct WinFiles;

impl Files for WinFiles {
    fn recycle(&self, paths: &[PathBuf], stop: &mut dyn FnMut() -> bool) -> Result<RecycleReceipt> {
        let stopped = RecycleReceipt {
            items: Vec::new(),
            size: 0,
        };
        let mut items = Vec::with_capacity(paths.len());
        let mut per_volume: HashMap<String, u64> = HashMap::new();
        for p in paths {
            let path = plain(&std::path::absolute(p).map_err(io_error)?);
            let Some(size) = tree_size(&path, stop)? else {
                return Ok(stopped);
            };
            *per_volume.entry(quota::volume_id(&path)?).or_default() += size;
            items.push(op::Item { path, size });
        }
        for (volume, size) in &per_volume {
            if *size > quota::bin_quota(volume)? {
                return Err(from_win32(ERROR_FILE_TOO_LARGE));
            }
        }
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
        let vol = std::path::absolute(vol).map_err(io_error)?;
        quota::bin_quota(&quota::volume_id(&vol)?)
    }
}

/// The bytes under `path`: a file's size, or a folder's files summed without following links;
/// `None` once `stop` returns true, which it is asked before each entry.
fn tree_size(path: &Path, stop: &mut dyn FnMut() -> bool) -> Result<Option<u64>> {
    if stop() {
        return Ok(None);
    }
    let root = fs::symlink_metadata(verbatim(path)).map_err(io_error)?;
    if !root.is_dir() {
        return Ok(Some(root.len()));
    }
    let mut total = 0u64;
    let mut folders = vec![verbatim(path)];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).map_err(io_error)? {
            if stop() {
                return Ok(None);
            }
            let entry = entry.map_err(io_error)?;
            // A directory entry's metadata never follows a link, and costs no extra call here.
            let meta = entry.metadata().map_err(io_error)?;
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
            .map_err(io_error)?;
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

/// Maps a COM error: the shell copy engine's in-use, denied and not-found codes to their
/// variant, a wrapped Win32 code (`0x8007xxxx`) as `from_win32` does, anything else to
/// `Os(hresult)`.
fn from_hresult(e: windows_core::Error) -> PlatformError {
    match e.code() {
        COPYENGINE_E_SHARING_VIOLATION_SRC | COPYENGINE_E_SHARING_VIOLATION_DEST => {
            PlatformError::Busy
        }
        COPYENGINE_E_ACCESS_DENIED_SRC
        | COPYENGINE_E_ACCESS_DENIED_DEST
        | COPYENGINE_E_ACCESSDENIED_READONLY
        | COPYENGINE_E_REQUIRES_ELEVATION => PlatformError::Denied,
        COPYENGINE_E_PATH_NOT_FOUND_SRC => PlatformError::NotFound,
        hr if (hr.0 as u32) >> 16 == 0x8007 => from_win32(hr.0 as u32 & 0xFFFF),
        hr => PlatformError::Os((hr.0 as u32).into()),
    }
}

/// Maps an I/O error by its OS code; one without a code is `Os(0)`.
fn io_error(e: io::Error) -> PlatformError {
    e.raw_os_error()
        .map_or(PlatformError::Os(0), |code| from_win32(code as u32))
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
    fn hresults_map_to_their_variant() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
        let map = |hr| from_hresult(windows_core::Error::from_hresult(hr));
        // A file open elsewhere without delete sharing, as an editor holds it.
        assert_eq!(map(COPYENGINE_E_SHARING_VIOLATION_SRC), PlatformError::Busy);
        assert_eq!(map(COPYENGINE_E_ACCESS_DENIED_SRC), PlatformError::Denied);
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
    }
}
