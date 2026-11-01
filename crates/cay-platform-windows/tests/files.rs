//! `WinFiles` on the real OS, in temporary folders. Every item a test recycles is restored before
//! the test ends (see `Scratch`), so no test leaves anything in the user's Recycle Bin.

#![cfg(windows)]

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use std::{env, process, ptr, thread};

use cay_platform::{Files, PlatformError, RecycleError, RecycleReceipt};
use cay_platform_windows::files::WinFiles;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_RecycleBinFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SIGDN_FILESYSPATH,
};
use windows_sys::Win32::Storage::FileSystem::{GetLongPathNameW, GetShortPathNameW};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;

/// `ERROR_FILE_TOO_LARGE`: an over-quota recycle.
const TOO_LARGE: PlatformError = PlatformError::Os(223);
/// `ERROR_ALREADY_EXISTS`: a restore onto a taken path.
const EXISTS: PlatformError = PlatformError::Os(183);
/// The stop bar: the current item finishes or rolls back within this of a stop.
const STOP_BAR: Duration = Duration::from_secs(1);

fn never() -> impl FnMut() -> bool {
    || false
}

/// A temporary folder whose recycled items are restored, and which is then removed, on drop.
struct Scratch {
    dir: PathBuf,
    receipts: Vec<RecycleReceipt>,
}

impl Scratch {
    fn new(name: &str) -> Scratch {
        // The long form, as the Bin records paths: a runner's `%TEMP%` may be an 8.3 short path.
        let dir = long(&env::temp_dir()).join(format!("cay-files-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch {
            dir,
            receipts: Vec::new(),
        }
    }

    fn file(&self, name: &str, body: &str) -> PathBuf {
        let p = self.dir.join(name);
        fs::write(&p, body).unwrap();
        p
    }

    /// Recycles `paths`, keeping the receipt so drop restores it if the test does not.
    fn recycle(
        &mut self,
        paths: &[PathBuf],
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<RecycleReceipt, RecycleError> {
        match WinFiles.recycle(paths, stop) {
            Ok(r) => {
                self.receipts.push(r.clone());
                Ok(r)
            }
            Err(e) => {
                self.receipts.push(e.left_in_bin.clone());
                Err(e)
            }
        }
    }

    /// Restores a receipt this scratch recycled and forgets it.
    fn restore(&mut self, r: &RecycleReceipt) -> Result<(), PlatformError> {
        WinFiles.restore(r)?;
        self.receipts.retain(|k| k != r);
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for r in &self.receipts {
            let _ = WinFiles.restore(r);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// An existing `path` with each component in its long form, or in its 8.3 short form.
fn path_form(path: &Path, long: bool) -> PathBuf {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and `buf` holds `buf.len()` units.
    let n = unsafe {
        let f = if long {
            GetLongPathNameW
        } else {
            GetShortPathNameW
        };
        f(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    } as usize;
    assert!(n > 0 && n < buf.len(), "{}", path.display());
    PathBuf::from(OsString::from_wide(&buf[..n]))
}

fn long(path: &Path) -> PathBuf {
    path_form(path, true)
}

fn short(path: &Path) -> PathBuf {
    path_form(path, false)
}

/// Whether the Recycle Bin lists an item deleted from `path`, read through the shell
/// independently of `WinFiles`. Each listed entry is matched by the `$I` record beside its `$R`
/// file: its shown name drops the extension when Explorer hides extensions, Windows' default.
fn in_bin(path: &Path) -> bool {
    let want = path.to_string_lossy().to_lowercase();
    thread::spawn(move || {
        // SAFETY: a new thread, uninitialised below after every COM object is released.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .unwrap();
        let found = (|| {
            let recorded_by = |item: &IShellItem| {
                // SAFETY: the item is alive; the string is freed after copying.
                let p = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
                // SAFETY: GetDisplayName returned a NUL-terminated string from the task allocator.
                let file = unsafe { p.to_string() }.ok();
                // SAFETY: as above; not used after this.
                unsafe { CoTaskMemFree(Some(p.0 as _)) };
                let file = PathBuf::from(file?);
                let id = file.file_name()?.to_str()?.strip_prefix("$R")?.to_owned();
                recorded(&fs::read(file.with_file_name(format!("$I{id}"))).ok()?)
            };
            // SAFETY: COM is initialised on this thread.
            let bin: IShellItem =
                unsafe { SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) }
                    .unwrap();
            // SAFETY: the Bin item is alive.
            let all: IEnumShellItems = unsafe { bin.BindToHandler(None, &BHID_EnumItems) }.unwrap();
            loop {
                let mut one = [None];
                let mut got = 0;
                // SAFETY: the enumerator is alive.
                let _ = unsafe { all.Next(&mut one, Some(&mut got)) };
                let Some(item) = one[0].take() else {
                    return false;
                };
                if recorded_by(&item).as_deref() == Some(want.as_str()) {
                    return true;
                }
            }
        })();
        // SAFETY: paired with CoInitializeEx above; every COM object is released.
        unsafe { CoUninitialize() };
        found
    })
    .join()
    .unwrap()
}

/// How many `$I` records in the readable Recycle Bin folders of `path`'s volume give `path` as
/// their origin. The shell does not list a record whose `$R` file is gone, so this reads the
/// records themselves.
fn records(path: &Path) -> usize {
    let want = path.to_string_lossy().to_lowercase();
    let root = path.ancestors().last().unwrap().join("$Recycle.Bin");
    let mut n = 0;
    for user in fs::read_dir(root).into_iter().flatten().flatten() {
        for f in fs::read_dir(user.path()).into_iter().flatten().flatten() {
            let named = f.file_name().to_string_lossy().starts_with("$I");
            let Ok(b) = fs::read(f.path()) else { continue };
            if named && recorded(&b).as_deref() == Some(want.as_str()) {
                n += 1;
            }
        }
    }
    n
}

/// The original path a `$I` record keeps, lower case (version 2: the path's length at byte 24,
/// the path from byte 28).
fn recorded(b: &[u8]) -> Option<String> {
    let units: Vec<u16> = b
        .get(28..)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&units).to_lowercase())
}

/// Makes `path` a sparse file of `len` bytes, so it takes no disk space.
fn sparse(path: &Path, len: u64) {
    let f = File::create(path).unwrap();
    let mut returned = 0u32;
    // SAFETY: the handle is open for writing; the control takes no buffers.
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle(),
            FSCTL_SET_SPARSE,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &mut returned,
            ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0, "FSCTL_SET_SPARSE failed");
    f.set_len(len).unwrap();
}

#[test]
fn recycles_a_file_and_restores_it() {
    let mut s = Scratch::new("file");
    let a = s.file("a.txt", "hello");
    let r = s.recycle(std::slice::from_ref(&a), &mut never()).unwrap();
    assert_eq!(r.items.len(), 1);
    assert_eq!(r.items[0].0, a);
    assert_eq!(r.size, 5);
    assert!(!a.exists());
    assert!(in_bin(&a));
    assert_eq!(records(&a), 1);
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(&a).unwrap(), "hello");
    assert!(!in_bin(&a));
    // The undelete verb leaves the record behind; restore removes it.
    assert_eq!(records(&a), 0);
}

#[test]
fn recycles_a_folder_and_restores_it() {
    let mut s = Scratch::new("folder");
    let d = s.dir.join("notes");
    fs::create_dir_all(d.join("sub")).unwrap();
    fs::write(d.join("one.txt"), "1").unwrap();
    fs::write(d.join("sub").join("two.txt"), "22").unwrap();
    let r = s.recycle(std::slice::from_ref(&d), &mut never()).unwrap();
    assert_eq!(r.items[0].0, d);
    assert_eq!(r.size, 3);
    assert!(!d.exists());
    assert!(in_bin(&d));
    s.restore(&r).unwrap();
    assert_eq!(
        fs::read_to_string(d.join("sub").join("two.txt")).unwrap(),
        "22"
    );
}

#[test]
fn refuses_items_over_the_quota_and_deletes_nothing() {
    let s = Scratch::new("quota");
    let quota = WinFiles.bin_quota(&s.dir).unwrap();
    assert!(quota > 0, "this volume deletes outright");
    // One item over the quota.
    let big = s.dir.join("big.bin");
    sparse(&big, quota + (1 << 20));
    assert_eq!(
        WinFiles.recycle(std::slice::from_ref(&big), &mut never()),
        Err(TOO_LARGE.into())
    );
    assert!(big.exists());
    assert!(!in_bin(&big));
    // Items that fit alone but not together are a unit test: here a regression would put an item
    // that fits into the user's Bin, which may then destroy the user's oldest items to make room.
}

#[test]
fn a_restore_the_shell_silently_refuses_fails_and_a_retry_works() {
    let mut s = Scratch::new("silent");
    let sub = s.dir.join("sub");
    fs::create_dir(&sub).unwrap();
    let f = sub.join("a.txt");
    fs::write(&f, "a").unwrap();
    let r = s.recycle(std::slice::from_ref(&f), &mut never()).unwrap();
    // A file where the original folder was: the verb reports success and moves nothing.
    fs::remove_dir(&sub).unwrap();
    fs::write(&sub, "in the way").unwrap();
    assert_eq!(WinFiles.restore(&r), Err(PlatformError::Os(1223)));
    assert!(in_bin(&f));
    fs::remove_file(&sub).unwrap();
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(&f).unwrap(), "a");
}

#[test]
fn a_path_in_the_recycle_bin_is_refused_before_the_shell() {
    // A delete from the Bin is permanent. The path does not exist, so even a regression that let
    // it through would reach no file.
    let p = PathBuf::from(r"C:\$Recycle.Bin\cay-no-such-item.txt");
    assert_eq!(
        WinFiles.recycle(&[p], &mut never()),
        Err(PlatformError::Unsupported.into())
    );
}

#[test]
fn a_file_on_a_share_is_refused_as_having_no_bin() {
    let s = Scratch::new("share");
    let a = s.file("a.txt", "a");
    // The same file through the machine's administrative share, where no Bin exists.
    let local = a.to_string_lossy().into_owned();
    let Some(rest) = local.strip_prefix(r"C:\") else {
        return;
    };
    let shared = PathBuf::from(format!(r"\\localhost\C$\{rest}"));
    if !shared.exists() {
        println!("no administrative share here; skipped");
        return;
    }
    assert_eq!(
        WinFiles.recycle(&[shared], &mut never()),
        Err(PlatformError::Unsupported.into())
    );
    assert_eq!(fs::read_to_string(&a).unwrap(), "a");
}

#[test]
fn restoring_one_item_leaves_another_items_entry_and_record() {
    let mut s = Scratch::new("two");
    let a = s.file("a.txt", "a");
    let b = s.file("b.txt", "b");
    let ra = s.recycle(std::slice::from_ref(&a), &mut never()).unwrap();
    let rb = s.recycle(std::slice::from_ref(&b), &mut never()).unwrap();
    s.restore(&ra).unwrap();
    assert_eq!(fs::read_to_string(&a).unwrap(), "a");
    assert!(in_bin(&b));
    assert_eq!(records(&b), 1);
    s.restore(&rb).unwrap();
    assert_eq!(fs::read_to_string(&b).unwrap(), "b");
    assert_eq!(records(&b), 0);
}

#[test]
fn restores_a_folder_and_a_file_that_share_a_shown_name() {
    // With extensions hidden, Windows' default, the Bin shows both as "report".
    let mut s = Scratch::new("lookalike");
    let d = s.dir.join("report");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("x.txt"), "x").unwrap();
    let f = s.file("report.pdf", "pdf");
    let r = s.recycle(&[d.clone(), f.clone()], &mut never()).unwrap();
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(d.join("x.txt")).unwrap(), "x");
    assert_eq!(fs::read_to_string(&f).unwrap(), "pdf");
}

#[test]
fn restores_names_whose_extension_windows_reads_otherwise() {
    // A dot followed by a space starts no extension, so the Bin's own files for the first two have
    // none; with extensions hidden `a.txt.txt` shows as "a.txt".
    let mut s = Scratch::new("odd-names");
    let d = s.dir.join("v1.2 beta");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("x.txt"), "x").unwrap();
    let f = s.file("Report v1.2 final", "r");
    let a = s.file("a.txt", "a");
    let aa = s.file("a.txt.txt", "aa");
    let r = s
        .recycle(&[d.clone(), f.clone(), a.clone(), aa.clone()], &mut never())
        .unwrap();
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(d.join("x.txt")).unwrap(), "x");
    assert_eq!(fs::read_to_string(&f).unwrap(), "r");
    assert_eq!(fs::read_to_string(&a).unwrap(), "a");
    assert_eq!(fs::read_to_string(&aa).unwrap(), "aa");
}

#[test]
fn a_stop_before_the_first_item_recycles_nothing() {
    let mut s = Scratch::new("stop-first");
    let a = s.file("a.txt", "a");
    let r = s.recycle(std::slice::from_ref(&a), &mut || true).unwrap();
    assert!(r.items.is_empty());
    assert!(a.exists());
}

#[test]
fn restore_of_an_item_not_in_the_bin_is_not_found() {
    let s = Scratch::new("missing");
    let r = RecycleReceipt {
        items: vec![(s.dir.join("never.txt"), SystemTime::now())],
        size: 0,
    };
    assert_eq!(WinFiles.restore(&r), Err(PlatformError::NotFound));
}

/// The undelete-restore measurement: recycle and restore a file 10 times; each must come back
/// with its contents.
#[test]
fn restore_by_undelete_ten_times() {
    let mut s = Scratch::new("undelete");
    let mut passed = 0;
    let mut times = Vec::new();
    for i in 0..10 {
        let body = format!("run {i}");
        let a = s.file("undo.txt", &body);
        let r = s.recycle(std::slice::from_ref(&a), &mut never()).unwrap();
        assert!(!a.exists());
        let t = Instant::now();
        let restored = s.restore(&r);
        times.push(t.elapsed());
        if restored.is_ok() && fs::read_to_string(&a).ok().as_deref() == Some(body.as_str()) {
            passed += 1;
        }
    }
    times.sort();
    println!(
        "undelete restore: {passed}/10, median {:?}, max {:?}",
        times[4], times[9]
    );
    assert_eq!(passed, 10);
}

/// The cancel measurement on one many-file folder: a stop at several points while the shell
/// works on it ends the call within the bar, and the folder is either wholly in place or wholly
/// in the Bin.
#[test]
fn a_stop_mid_folder_returns_within_the_bar() {
    const FILES: usize = 3000;
    let mut s = Scratch::new("cancel-folder");
    for delay_ms in [300, 600, 900, 1200, 1500] {
        let d = s.dir.join(format!("many-{delay_ms}"));
        fs::create_dir_all(&d).unwrap();
        for i in 0..FILES {
            fs::write(d.join(format!("f{i}.txt")), "x").unwrap();
        }
        let start = Instant::now();
        let mut stopped_at = None;
        let r = s
            .recycle(std::slice::from_ref(&d), &mut || {
                if start.elapsed() >= Duration::from_millis(delay_ms) {
                    stopped_at.get_or_insert_with(Instant::now);
                }
                stopped_at.is_some()
            })
            .unwrap();
        let returned = Instant::now();
        let left = (0..FILES)
            .filter(|i| d.join(format!("f{i}.txt")).exists())
            .count();
        let after = stopped_at.map(|stop| returned - stop);
        println!(
            "folder stop at {delay_ms} ms: returned {after:?} after the stop, {} in the Bin, {left}/{FILES} files on disk",
            r.items.len()
        );
        if r.items.is_empty() {
            assert_eq!(left, FILES);
            // Stopped before the folder started moving: the shell gives up at its next step.
            if let Some(after) = after {
                assert!(after <= STOP_BAR);
            }
        } else {
            // Stopped while it moved: the shell gives no step to stop at, so it finishes.
            assert_eq!(left, 0);
            assert!(in_bin(&d));
            s.restore(&r).unwrap();
            assert_eq!(fs::read_dir(&d).unwrap().count(), FILES);
        }
    }
}

/// The cancel measurement on many separate files: a stop once the first file is gone starts no
/// further file, and every file is either in the receipt and gone or untouched.
#[test]
fn a_stop_mid_batch_starts_no_new_item() {
    const FILES: usize = 200;
    let mut s = Scratch::new("cancel-batch");
    let paths: Vec<PathBuf> = (0..FILES)
        .map(|i| s.file(&format!("m{i}.txt"), "x"))
        .collect();
    let first = paths[0].clone();
    let mut stopped_at = None;
    let r = s
        .recycle(&paths, &mut || {
            if stopped_at.is_none() && !first.exists() {
                stopped_at = Some(Instant::now());
            }
            stopped_at.is_some()
        })
        .unwrap();
    let returned = Instant::now();
    let stop = stopped_at.expect("the first file never left");
    println!(
        "batch stop: returned {:?} after the stop, {}/{FILES} files recycled",
        returned - stop,
        r.items.len()
    );
    assert!(returned - stop <= STOP_BAR);
    assert!(!r.items.is_empty() && r.items.len() < FILES);
    for p in &paths {
        let moved = r.items.iter().any(|(q, _)| q == p);
        assert_eq!(p.exists(), !moved, "{}", p.display());
    }
    s.restore(&r).unwrap();
    assert!(paths.iter().all(|p| p.exists()));
}

#[test]
fn recycles_and_restores_a_long_path() {
    let mut s = Scratch::new("long");
    let mut d = s.dir.clone();
    for i in 0..8 {
        d.push(format!("a-folder-name-long-enough-to-pass-max-path-{i}"));
    }
    fs::create_dir_all(&d).unwrap();
    let leaf = d.join("leaf.txt");
    fs::write(&leaf, "deep").unwrap();
    assert!(leaf.as_os_str().len() > 260);
    let r = s
        .recycle(std::slice::from_ref(&leaf), &mut never())
        .unwrap();
    assert_eq!(r.items[0].0, leaf);
    assert!(!leaf.exists());
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(&leaf).unwrap(), "deep");
}

#[test]
fn a_locked_file_fails_and_nothing_moves() {
    let mut s = Scratch::new("locked");
    let free = s.file("free.txt", "free");
    let held = s.file("held.txt", "held");
    // No sharing at all, as an editor holding the file open would.
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&held)
        .unwrap();
    let e = s
        .recycle(&[free.clone(), held.clone()], &mut never())
        .unwrap_err();
    drop(lock);
    println!("locked file: {e:?}");
    // Equal to the bare error: nothing is reported as left in the Bin.
    assert_eq!(e, PlatformError::Busy.into());
    assert_eq!(fs::read_to_string(&free).unwrap(), "free");
    assert_eq!(fs::read_to_string(&held).unwrap(), "held");
    assert!(!in_bin(&free));
}

#[test]
fn a_restore_onto_a_taken_name_refuses_and_keeps_both() {
    let mut s = Scratch::new("clash");
    let a = s.file("a.txt", "old");
    let r = s.recycle(std::slice::from_ref(&a), &mut never()).unwrap();
    fs::write(&a, "new").unwrap();
    assert_eq!(s.restore(&r), Err(EXISTS));
    assert_eq!(fs::read_to_string(&a).unwrap(), "new");
    assert!(in_bin(&a));
    // The test's own file, deleted so the original can come back.
    fs::remove_file(&a).unwrap();
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(&a).unwrap(), "old");
}

/// The 8.3 short form of `path`, or `None` (and a note) when its volume makes no short names.
fn short_or_skip(path: &Path) -> Option<PathBuf> {
    let s = short(path);
    if s == path {
        println!("no 8.3 short names here; skipped");
        return None;
    }
    Some(s)
}

#[test]
fn a_short_path_is_recorded_by_its_long_form() {
    // A runner's `%TEMP%` is such a path; the Bin's records keep the long one.
    let mut s = Scratch::new("short-name");
    let a = s.file("a-long-file-name.txt", "a");
    let Some(given) = short_or_skip(&a) else {
        return;
    };
    let r = s.recycle(&[given], &mut never()).unwrap();
    assert_eq!(r.items[0].0, a);
    s.restore(&r).unwrap();
    assert_eq!(fs::read_to_string(&a).unwrap(), "a");
    assert_eq!(records(&a), 0);
}

#[test]
fn a_locked_file_behind_a_short_path_fails_and_nothing_moves() {
    let mut s = Scratch::new("short-locked");
    let free = s.file("free-long-name.txt", "free");
    let held = s.file("held-long-name.txt", "held");
    let (Some(free_given), Some(held_given)) = (short_or_skip(&free), short_or_skip(&held)) else {
        return;
    };
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&held)
        .unwrap();
    let e = s
        .recycle(&[free_given, held_given], &mut never())
        .unwrap_err();
    drop(lock);
    // Equal to the bare error: nothing is reported as left in the Bin.
    assert_eq!(e, PlatformError::Busy.into());
    assert_eq!(fs::read_to_string(&free).unwrap(), "free");
    assert!(!in_bin(&free));
    assert_eq!(records(&free), 0);
}
