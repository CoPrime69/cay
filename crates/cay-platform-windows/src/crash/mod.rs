//! `Crash` on Win32 (docs/architecture.md, "Windows backend").
//!
//! A crashing thread may hold the heap lock, sit on an overflowed stack or be inside the loader,
//! so it does almost nothing itself: it stores a pointer and its thread id, sets an event and
//! waits, at most [`BOUND_MS`], for the crash thread that `install` parked earlier. That thread
//! has its own stack and does the work: the dump, the relaunch, pruning, then the state history.
//! That work allocates (the dump's file name, dbghelp's own buffers, the launch's command line),
//! so a crash that leaves the heap lock held gets no dump. If anything there blocks, on that lock
//! or another the crashed thread holds, the wait runs out and the process ends anyway, without
//! what was left, so the crash path never hangs.

mod guard;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, panic, process, ptr, thread};

use cay_platform::{
    Crash, CrashHistory, LaunchSpec, PlatformError, Processes, RelaunchPolicy, Result,
};
use windows::core::HRESULT;
use windows_sys::Win32::Foundation::{STATUS_STACK_BUFFER_OVERRUN, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_EXECUTE_HANDLER, EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal,
    MiniDumpWithThreadInfo, MiniDumpWriteDump, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::ErrorReporting::WerAddExcludedApplication;
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, INFINITE, SetEvent,
    TerminateProcess, WaitForSingleObject,
};

use crate::error::{INVALID, from_hresult, from_io, last_error};
use crate::process::WinProcesses;
use crate::process::launch::wide;

/// How long a crashed thread waits for the crash thread before the process ends regardless
/// (est.: a stacks-only dump takes well under a second).
const BOUND_MS: u32 = 10_000;
/// The crash thread's stack, reserved rather than committed; dbghelp needs some depth.
const CRASH_STACK: usize = 1 << 20;
/// The state history's file beside a dump, after the dump's UTC stem.
const HISTORY: &str = ".history.txt";
/// The empty file a crash leaves in the dump folder when the loop guard keeps Cay down.
const LOOP: &str = "LOOP";

/// [`Crash`] on Win32.
///
/// `install` excludes this executable from Windows Error Reporting for the current user
/// (`WerAddExcludedApplication`: one registry value, idempotent, so calling it at every start is
/// harmless), then installs a panic hook and an unhandled-exception filter, so no crash of Cay's
/// reaches a Windows report. A panic would end in `abort`, which is `__fastfail`: it skips the
/// filter and goes to the system's reporting service regardless of that exclusion. So the hook
/// writes the dump itself and then ends the process with `TerminateProcess` and the exit code
/// `abort` gives. The filter covers native faults in `unsafe` code and ends the process with the
/// exception code, which no report sees either. Either way the dump is
/// `MiniDumpNormal | MiniDumpWithThreadInfo` (stacks, threads and modules, no heap; a stack can
/// still hold fragments of what its thread was working on), written to
/// `<dump_dir>\<utc>.dmp` with `<utc>` as `YYYYMMDDTHHMMSS.mmmZ`; only the newest `keep` dumps
/// and their history files stay.
///
/// With `RelaunchPolicy::Guarded`, a crash starts `exe args… <pid>` unbound and outside any job
/// that allows it (`Processes::launch` with `unbound`), at most three times in ten minutes. The
/// times are kept in `record`, a file of its own that the crash path owns and replaces whole
/// through a staging file (docs/architecture.md, "Write rule"); a crash past the limit starts
/// nothing and leaves an empty `LOOP` file in the dump folder. When the record cannot be written
/// nothing starts either, so an unrecorded relaunch can never loop.
///
/// What can fail without a report: the dump (disk full, dbghelp refusing), the relaunch, pruning
/// and the history hook. Each is skipped and the next step still runs; an error is never
/// retried, and the process always ends.
#[derive(Debug)]
pub struct WinCrash {
    exe: PathBuf,
    args: Vec<OsString>,
    record: PathBuf,
    now: fn() -> SystemTime,
}

impl WinCrash {
    /// The crash path whose relaunch helper is `exe args… <pid>`; `cay.exe` passes itself and
    /// `--relaunch`. `record` holds the relaunch times (`%LOCALAPPDATA%\Cay\relaunch.json`); no
    /// other code may write it, since every relaunch replaces it whole.
    pub fn new(exe: PathBuf, args: Vec<OsString>, record: PathBuf) -> Self {
        Self {
            exe,
            args,
            record,
            now: SystemTime::now,
        }
    }

    /// Reads the time for dump names and the loop guard from `now` instead of the system clock.
    pub fn with_clock(mut self, now: fn() -> SystemTime) -> Self {
        self.now = now;
        self
    }
}

impl Crash for WinCrash {
    fn install(
        &self,
        dump_dir: &Path,
        keep: usize,
        relaunch: RelaunchPolicy,
        history: CrashHistory,
    ) -> Result<()> {
        static INSTALLED: AtomicBool = AtomicBool::new(false);
        if keep == 0 {
            return Err(INVALID);
        }
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return Err(PlatformError::Busy);
        }
        fs::create_dir_all(dump_dir).map_err(|e| from_io(&e))?;
        exclude_from_wer()?;
        let relaunch = match relaunch {
            RelaunchPolicy::Never => None,
            RelaunchPolicy::Guarded => Some(self.relaunch()?),
        };
        let writer = Writer {
            dir: dump_dir.to_path_buf(),
            keep,
            relaunch,
            history,
            now: self.now,
        };
        let signal = Signal::new()?;
        let signal: &'static Signal = SIGNAL.get_or_init(|| signal);
        thread::Builder::new()
            .name("cay-crash".into())
            .stack_size(CRASH_STACK)
            .spawn(move || serve(signal, writer))
            .map_err(|e| from_io(&e))?;
        // SAFETY: `filter` is a valid filter for the life of the process. The previous filter is
        // not chained: Cay's is the only one meant to run.
        unsafe { SetUnhandledExceptionFilter(Some(filter)) };
        // A release build does not chain the previous hook: printing could wait forever on a
        // stderr lock another thread holds, and the message may hold user text. The dump's stack
        // shows the panic site. A debug build prints it as before, once the dump is written.
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            on_crash(ptr::null());
            if cfg!(debug_assertions) {
                previous(info);
            }
            abort();
        }));
        Ok(())
    }
}

impl WinCrash {
    fn relaunch(&self) -> Result<Relaunch> {
        let name = self.record.file_name().ok_or(INVALID)?;
        let mut staging = OsString::from(".");
        staging.push(name);
        staging.push(".cay-partial");
        let mut args = self.args.clone();
        args.push(process::id().to_string().into());
        Ok(Relaunch {
            spec: LaunchSpec {
                exe: self.exe.clone(),
                args,
                unbound: true,
                detached: true,
                ..LaunchSpec::default()
            },
            record: self.record.clone(),
            staging: self.record.with_file_name(staging),
        })
    }
}

/// What a crashed thread hands to the crash thread.
struct Signal {
    /// Auto-reset: set once by the first crashed thread.
    request: OwnedHandle,
    /// Manual-reset: set when the crash thread is done, which releases every waiter.
    done: OwnedHandle,
    exception: AtomicPtr<EXCEPTION_POINTERS>,
    thread: AtomicU32,
    crashing: AtomicBool,
}

/// Set once, by the first `install` that gets this far; the hooks are installed only after it.
static SIGNAL: OnceLock<Signal> = OnceLock::new();

impl Signal {
    fn new() -> Result<Self> {
        Ok(Self {
            request: event(false)?,
            done: event(true)?,
            exception: AtomicPtr::new(ptr::null_mut()),
            thread: AtomicU32::new(0),
            crashing: AtomicBool::new(false),
        })
    }
}

fn event(manual_reset: bool) -> Result<OwnedHandle> {
    // SAFETY: null attributes and name ask for an unnamed, non-inheritable, unset event.
    let raw = unsafe { CreateEventW(ptr::null(), manual_reset.into(), 0, ptr::null()) };
    if raw.is_null() {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Runs on a crashed thread: an atomic swap and store, `SetEvent` and a bounded wait, nothing that
/// allocates or locks. A thread that crashes while another crash is handled, the crash thread's
/// own included, only waits.
fn on_crash(exception: *const EXCEPTION_POINTERS) {
    let Some(s) = SIGNAL.get() else {
        return;
    };
    if !s.crashing.swap(true, Ordering::SeqCst) {
        s.exception.store(exception.cast_mut(), Ordering::SeqCst);
        // SAFETY: no preconditions.
        s.thread
            .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
        // SAFETY: `request` is an open event for the life of the process.
        unsafe { SetEvent(s.request.as_raw_handle()) };
    }
    // SAFETY: `done` is an open event for the life of the process.
    unsafe { WaitForSingleObject(s.done.as_raw_handle(), BOUND_MS) };
}

/// Ends the process at once, as `abort` does and with its exit code, but without `__fastfail`:
/// Windows hands a fast fail to the system's error-reporting service, which queues a report of
/// its own whatever the per-user exclusion says.
fn abort() -> ! {
    // SAFETY: the pseudo handle names this process; terminating it has no other precondition.
    unsafe { TerminateProcess(GetCurrentProcess(), STATUS_STACK_BUFFER_OVERRUN as u32) };
    process::abort()
}

/// The unhandled-exception filter. Returning EXCEPTION_EXECUTE_HANDLER ends the process with the
/// exception code and keeps Windows Error Reporting out of it.
unsafe extern "system" fn filter(exception: *const EXCEPTION_POINTERS) -> i32 {
    on_crash(exception);
    EXCEPTION_EXECUTE_HANDLER
}

/// The crash thread: parked on `request`, so it costs no wakeups until a crash.
fn serve(s: &Signal, writer: Writer) {
    // SAFETY: `request` is an open event for the life of the process.
    if unsafe { WaitForSingleObject(s.request.as_raw_handle(), INFINITE) } == WAIT_OBJECT_0 {
        writer.handle(
            s.exception.load(Ordering::SeqCst),
            s.thread.load(Ordering::SeqCst),
        );
    }
    // SAFETY: `done` is an open event for the life of the process.
    unsafe { SetEvent(s.done.as_raw_handle()) };
}

struct Writer {
    dir: PathBuf,
    keep: usize,
    relaunch: Option<Relaunch>,
    history: CrashHistory,
    now: fn() -> SystemTime,
}

impl Writer {
    fn handle(self, exception: *const EXCEPTION_POINTERS, thread: u32) {
        let now = unix_ms((self.now)());
        let stem = guard::stamp(now);
        let dumped = self.write_dump(&stem, exception, thread).is_ok();
        if let Some(r) = &self.relaunch
            && let Ok(false) = r.run(now)
        {
            let _ = File::create(self.dir.join(LOOP));
        }
        let _ = self.prune();
        if dumped {
            let path = self.dir.join(format!("{stem}{HISTORY}"));
            if let Ok(mut file) = File::create_new(path) {
                let _ = (self.history)(&mut file);
            }
        }
    }

    fn write_dump(
        &self,
        stem: &str,
        exception: *const EXCEPTION_POINTERS,
        thread: u32,
    ) -> io::Result<()> {
        let path = self.dir.join(format!("{stem}.dmp"));
        let file = File::create_new(&path)?;
        let info = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread,
            ExceptionPointers: exception.cast_mut(),
            ClientPointers: 0,
        };
        // A panic has no exception record; the dump then shows the panicking thread waiting in
        // `on_crash`, under the frames that panicked.
        let param = if exception.is_null() {
            ptr::null()
        } else {
            &raw const info
        };
        // SAFETY: the pseudo handle names this process with full access; `file` is open for
        // writing; `param` is null or points at `info`, whose exception pointers the crashed
        // thread keeps alive while it waits in `on_crash`. ClientPointers is false because the
        // pointers are this process's own.
        let ok = unsafe {
            MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                file.as_raw_handle(),
                MiniDumpNormal | MiniDumpWithThreadInfo,
                param,
                ptr::null(),
                ptr::null(),
            )
        };
        if ok == 0 {
            let e = io::Error::last_os_error();
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(())
    }

    /// Deletes all but the newest `keep` dumps, each with its history file. Names are fixed-width
    /// UTC times, so name order is time order.
    fn prune(&self) -> io::Result<()> {
        let mut stems: Vec<String> = fs::read_dir(&self.dir)?
            .filter_map(|e| {
                let name = e.ok()?.file_name().into_string().ok()?;
                name.strip_suffix(".dmp").map(str::to_owned)
            })
            .collect();
        stems.sort_unstable();
        let excess = stems.len().saturating_sub(self.keep);
        for stem in &stems[..excess] {
            let _ = fs::remove_file(self.dir.join(format!("{stem}.dmp")));
            let _ = fs::remove_file(self.dir.join(format!("{stem}{HISTORY}")));
        }
        Ok(())
    }
}

struct Relaunch {
    spec: LaunchSpec,
    record: PathBuf,
    staging: PathBuf,
}

impl Relaunch {
    /// Records a relaunch at `now` and starts the helper; `Ok(false)` when the guard says stay
    /// down.
    fn run(&self, now: u64) -> io::Result<bool> {
        let prev =
            fs::read_to_string(&self.record).map_or_else(|_| Vec::new(), |t| guard::parse(&t));
        let Some(times) = guard::admit(&prev, now) else {
            return Ok(false);
        };
        replace(
            &self.record,
            &self.staging,
            guard::format(&times).as_bytes(),
        )?;
        WinProcesses
            .launch(&self.spec)
            .map(|_| true)
            .map_err(io::Error::other)
    }
}

/// Writes `bytes` to `staging`, flushes it, then renames it over `target`.
fn replace(target: &Path, staging: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create(staging)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let from = wide(staging.as_os_str()).map_err(io::Error::other)?;
    let to = wide(target.as_os_str()).map_err(io::Error::other)?;
    // SAFETY: both are NUL-terminated wide strings that outlive the call.
    let ok = unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let e = io::Error::last_os_error();
        let _ = fs::remove_file(staging);
        return Err(e);
    }
    Ok(())
}

/// Excludes this executable, by file name, from Windows Error Reporting for the current user.
fn exclude_from_wer() -> Result<()> {
    let exe = env::current_exe().map_err(|e| from_io(&e))?;
    let name = wide(exe.file_name().ok_or(INVALID)?)?;
    // SAFETY: `name` is a NUL-terminated wide string that outlives the call.
    let hr = unsafe { WerAddExcludedApplication(name.as_ptr(), 0) };
    if hr < 0 {
        Err(from_hresult(HRESULT(hr)))
    } else {
        Ok(())
    }
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
