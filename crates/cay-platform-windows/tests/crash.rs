//! `WinCrash` on the real OS. Every crash happens in this test binary run again with
//! `CAY_TEST_HELPER` naming what it does (see `helper`); in a normal run `helper` does nothing.
//! The relaunch helper a crash starts is this binary again, told apart by the `relaunched`
//! argument, so no real `cay.exe` is needed.

#![cfg(windows)]

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, mem, ptr, thread};

use cay_platform::{Crash, CrashHistory, PlatformError, RelaunchPolicy};
use cay_platform_windows::crash::WinCrash;
use windows_sys::Win32::Foundation::{STILL_ACTIVE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::{
    ExceptionStream, MINIDUMP_DIRECTORY, Memory64ListStream, MemoryListStream, MiniDumpNormal,
    MiniDumpReadDumpStream, MiniDumpWithAvxXStateContext, MiniDumpWithThreadInfo,
    ThreadInfoListStream, ThreadListStream,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

/// The helper's mode: `panic`, `fault`, `overflow` or `misuse`.
const MODE: &str = "CAY_TEST_HELPER";
/// Where a relaunched helper writes its pid and the crashed pid it was given.
const PIDFILE: &str = "CAY_TEST_PIDFILE";
/// Arguments that make libtest run only `helper`; extra words are filters that match nothing.
const HELPER_ARGS: [&str; 3] = ["--exact", "helper", "--nocapture"];
/// The argument that marks a relaunched helper; the crashed pid follows it.
const RELAUNCHED: &str = "relaunched";
/// How long a relaunched helper lives, so a stray one ends on its own.
const SLEEP: Duration = Duration::from_secs(30);
/// The bound on a helper's own work before the test checks it.
const STARTUP: Duration = Duration::from_secs(20);
/// Long enough for a helper that would be relaunched to have started.
const SETTLE: Duration = Duration::from_millis(500);
/// How a panic ends: the exit code of an abort (STATUS_STACK_BUFFER_OVERRUN).
const ABORTED: u32 = 0xC000_0409;
const ACCESS_VIOLATION: u32 = 0xC000_0005;
const STACK_OVERFLOW: u32 = 0xC000_00FD;
/// 2026-01-02T03:04:05.678Z in Unix milliseconds.
const START: u64 = 1_767_323_045_678;
const MINUTE: u64 = 60_000;

/// The helper entry point. Does nothing unless `CAY_TEST_HELPER` is set.
#[test]
fn helper() {
    if let Some(crashed) = env::args().skip_while(|a| a != RELAUNCHED).nth(1) {
        write_pidfile(&format!("{} {crashed}", std::process::id()));
        thread::sleep(SLEEP);
        std::process::exit(0);
    }
    let Some(mode) = env::var_os(MODE) else {
        return;
    };
    let code = match mode.to_str() {
        Some("panic") => {
            let _heap = std::hint::black_box(heap_marker());
            install_from_env();
            panic!("forced panic");
        }
        Some("fault") => {
            let _heap = std::hint::black_box(heap_marker());
            install_from_env();
            // SAFETY: not sound, on purpose: address 16 is in the never-mapped first page, so the
            // read faults and the process ends in the exception filter.
            let v = unsafe { ptr::read_volatile(ptr::without_provenance::<u8>(16)) };
            i32::from(v)
        }
        Some("overflow") => {
            install_from_env();
            i32::from(recurse(0))
        }
        Some("misuse") => misuse(),
        _ => 99,
    };
    std::process::exit(code);
}

/// Recurses until the stack overflows.
#[expect(unconditional_recursion, reason = "the overflow is the point")]
fn recurse(n: u64) -> u8 {
    let frame = std::hint::black_box([n as u8; 512]);
    recurse(n + 1).wrapping_add(frame[0])
}

/// The test clock: `CAY_TEST_NOW` in Unix milliseconds.
fn test_now() -> SystemTime {
    let ms: u64 = env::var("CAY_TEST_NOW").unwrap().parse().unwrap();
    UNIX_EPOCH + Duration::from_millis(ms)
}

fn history() -> CrashHistory {
    Box::new(|w| w.write_all(b"state rows\n"))
}

/// What the helpers keep on the heap when they crash, built at run time so the executable's own
/// bytes never hold it: "heapmark" over and over.
fn heap_marker() -> Vec<u8> {
    b"HEAPMARK".map(|c| c.to_ascii_lowercase()).repeat(4096)
}

/// Installs from the environment, then waits for a byte on stdin when `CAY_TEST_GO` is set.
fn install_from_env() {
    let dir = PathBuf::from(env::var_os("CAY_TEST_DIR").unwrap());
    let keep = env::var("CAY_TEST_KEEP").unwrap().parse().unwrap();
    let record = env::var_os("CAY_TEST_RECORD");
    let policy = if record.is_some() {
        RelaunchPolicy::Guarded
    } else {
        RelaunchPolicy::Never
    };
    let args = HELPER_ARGS
        .iter()
        .chain([&RELAUNCHED])
        .map(OsString::from)
        .collect();
    let crash = WinCrash::new(
        env::current_exe().unwrap(),
        args,
        record.map_or_else(|| dir.join("relaunch.json"), PathBuf::from),
    )
    .with_clock(test_now);
    crash.install(&dir, keep, policy, history()).unwrap();
    if env::var_os("CAY_TEST_GO").is_some() {
        let _ = std::io::stdin().read(&mut [0]);
    }
}

/// Exits 0 when a zero `keep` is refused without installing, and a second install is `Busy`.
fn misuse() -> i32 {
    let dir = PathBuf::from(env::var_os("CAY_TEST_DIR").unwrap());
    let crash = WinCrash::new(
        env::current_exe().unwrap(),
        vec![],
        dir.join("relaunch.json"),
    );
    let zero = crash.install(&dir, 0, RelaunchPolicy::Never, history());
    let first = crash.install(&dir, 1, RelaunchPolicy::Never, history());
    let second = crash.install(&dir, 1, RelaunchPolicy::Never, history());
    let refused = matches!(zero, Err(PlatformError::Os(_)));
    if refused && first.is_ok() && second == Err(PlatformError::Busy) {
        0
    } else {
        5
    }
}

/// A fresh, empty folder for one test.
fn temp_dir() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = env::temp_dir().join(format!(
        "cay-crash-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_pidfile(s: &str) {
    let path = PathBuf::from(env::var_os(PIDFILE).unwrap());
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, s).unwrap();
    fs::rename(&tmp, &path).unwrap();
}

/// The relaunched helper's pid and the crashed pid it was given.
fn wait_relaunched(path: &Path) -> (u32, u32) {
    let start = Instant::now();
    loop {
        if let Ok(s) = fs::read_to_string(path) {
            let _ = fs::remove_file(path);
            let (own, crashed) = s.split_once(' ').unwrap();
            return (own.parse().unwrap(), crashed.parse().unwrap());
        }
        assert!(start.elapsed() < STARTUP, "no relaunch after {STARTUP:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A crashing helper's command: `mode` in `dir`, keeping `keep`, at `now`.
fn crasher(mode: &str, dir: &Path, keep: usize, now: u64) -> Command {
    let mut c = Command::new(env::current_exe().unwrap());
    c.args(HELPER_ARGS)
        .env(MODE, mode)
        .env("CAY_TEST_DIR", dir)
        .env("CAY_TEST_KEEP", keep.to_string())
        .env("CAY_TEST_NOW", now.to_string())
        .env(PIDFILE, dir.join("relaunched.pid"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

fn wait_exit(mut child: Child) -> u32 {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap() as u32;
        }
        assert!(start.elapsed() < STARTUP, "the helper did not exit");
        thread::sleep(Duration::from_millis(10));
    }
}

fn run(mut c: Command) -> u32 {
    wait_exit(c.spawn().unwrap())
}

/// The file names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    v.sort();
    v
}

fn dumps(dir: &Path) -> Vec<String> {
    names(dir)
        .into_iter()
        .filter(|n| n.ends_with(".dmp"))
        .collect()
}

/// A dump file read whole, 8-byte aligned as dbghelp's readers expect of a mapped file.
struct Dump(Vec<u64>);

impl Dump {
    fn read(path: &Path) -> Self {
        let bytes = fs::read(path).unwrap();
        let mut buf = vec![0u64; bytes.len().div_ceil(8)];
        // SAFETY: `buf` holds at least `bytes.len()` bytes and the two do not overlap.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buf.as_mut_ptr().cast(), bytes.len()) };
        Dump(buf)
    }

    /// The MINIDUMP_TYPE the dump was written with (the header's `Flags`).
    fn flags(&self) -> u64 {
        self.0[3]
    }

    fn stream(&self, kind: i32) -> Option<&[u8]> {
        let mut dir: *mut MINIDUMP_DIRECTORY = ptr::null_mut();
        let mut data = ptr::null_mut();
        let mut size = 0;
        // SAFETY: the buffer holds the whole dump file, which is what the call reads; on success
        // `data` points `size` bytes into it.
        let ok = unsafe {
            MiniDumpReadDumpStream(
                self.0.as_ptr().cast(),
                kind as u32,
                &mut dir,
                &mut data,
                &mut size,
            )
        };
        // SAFETY: as above, the stream lies inside the buffer, which `self` borrows.
        (ok != 0).then(|| unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) })
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// Asserts the dump holds no heap: the type asked for, the thread data and stacks present, no
/// full-memory stream, and none of the helper's heap marker anywhere in the file. dbghelp adds
/// the AVX register flag by itself; it saves thread contexts, not memory.
fn assert_no_heap(path: &Path) {
    let dump = Dump::read(path);
    let want = (MiniDumpNormal | MiniDumpWithThreadInfo) as u64;
    let added = MiniDumpWithAvxXStateContext as u64;
    assert_eq!(dump.flags() & !added, want, "dump type");
    for kind in [ThreadListStream, ThreadInfoListStream, MemoryListStream] {
        assert!(dump.stream(kind).is_some(), "stream {kind} missing");
    }
    assert!(
        dump.stream(Memory64ListStream).is_none(),
        "a full-memory stream"
    );
    let bytes = fs::read(path).unwrap();
    let needle = &heap_marker()[..64];
    assert!(
        !bytes.windows(needle.len()).any(|w| w == needle),
        "heap bytes in the dump"
    );
}

/// The Windows Error Reporting reports of this test binary made since `since`, in the user's
/// and the machine's queue and archive.
fn wer_reports(since: SystemTime) -> Vec<PathBuf> {
    let exe = env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_string_lossy().into_owned();
    // Report folders are named `AppCrash_<truncated exe name>_…`.
    let tag = format!("AppCrash_{}", &name[..12]);
    let roots = [
        env::var_os("ProgramData").map(PathBuf::from),
        env::var_os("LOCALAPPDATA").map(PathBuf::from),
    ];
    let mut found = Vec::new();
    for root in roots.into_iter().flatten() {
        for sub in ["ReportQueue", "ReportArchive"] {
            let dir = root.join(r"Microsoft\Windows\WER").join(sub);
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let new = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= since);
                if new && e.file_name().to_string_lossy().starts_with(&tag) {
                    found.push(e.path());
                }
            }
        }
    }
    found
}

fn open(pid: u32, access: u32) -> OwnedHandle {
    // SAFETY: OpenProcess has no preconditions; HandleOrNull takes ownership of what it returns.
    let h = unsafe { HandleOrNull::from_raw_handle(OpenProcess(access, 0, pid)) };
    OwnedHandle::try_from(h).expect("OpenProcess failed")
}

fn alive(pid: u32) -> bool {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    let mut code = 0;
    // SAFETY: `h` is an open process handle and `code` is a valid out pointer.
    assert_ne!(
        unsafe { GetExitCodeProcess(h.as_raw_handle(), &mut code) },
        0
    );
    code == STILL_ACTIVE as u32
}

fn terminate(pid: u32) {
    let h = open(pid, PROCESS_TERMINATE | PROCESS_SYNCHRONIZE);
    // SAFETY: `h` is an open process handle with terminate rights.
    unsafe { TerminateProcess(h.as_raw_handle(), 1) };
    // SAFETY: as above; waiting makes sure the process is gone before its folder is removed.
    assert_eq!(
        unsafe { WaitForSingleObject(h.as_raw_handle(), 5_000) },
        WAIT_OBJECT_0
    );
}

/// A kill-on-close job with `extra` limits.
fn job(extra: u32) -> OwnedHandle {
    // SAFETY: null attributes and name ask for an unnamed job; HandleOrNull takes ownership.
    let h = unsafe { HandleOrNull::from_raw_handle(CreateJobObjectW(ptr::null(), ptr::null())) };
    let job = OwnedHandle::try_from(h).expect("CreateJobObjectW failed");
    // SAFETY: plain data, so all zeros is valid.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | extra;
    // SAFETY: `info` is the struct this information class reads, and the length says so.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    assert_ne!(ok, 0);
    job
}

fn in_job(pid: u32, job: &OwnedHandle) -> bool {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    let mut result = 0;
    // SAFETY: both handles are open and `result` is a valid out pointer.
    assert_ne!(
        unsafe { IsProcessInJob(h.as_raw_handle(), job.as_raw_handle(), &mut result) },
        0
    );
    result != 0
}

/// Starts a guarded panic helper inside `job`, lets it crash, and returns the relaunched
/// helper's pid after checking it was given the crashed pid.
fn crash_in_job(dir: &Path, job: &OwnedHandle) -> u32 {
    let mut c = crasher("panic", dir, 10, START);
    c.env("CAY_TEST_RECORD", dir.join("relaunch.json"))
        .env("CAY_TEST_GO", "1")
        .stdin(Stdio::piped());
    let mut child = c.spawn().unwrap();
    // SAFETY: both handles are open; the helper waits on stdin, so it has not crashed yet.
    let ok = unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
    assert_ne!(ok, 0);
    let crashed = child.id();
    child.stdin.take().unwrap().write_all(b"x").unwrap();
    assert_eq!(wait_exit(child), ABORTED);
    let (relaunched, given) = wait_relaunched(&dir.join("relaunched.pid"));
    assert_eq!(given, crashed);
    relaunched
}

#[test]
fn a_panic_writes_a_dump_without_heap_named_by_utc_time_then_aborts() {
    let dir = temp_dir();
    assert_eq!(run(crasher("panic", &dir, 10, START)), ABORTED);
    assert_eq!(dumps(&dir), ["20260102T030405.678Z.dmp"]);
    let path = dir.join("20260102T030405.678Z.dmp");
    assert_no_heap(&path);
    assert!(Dump::read(&path).stream(ExceptionStream).is_none());
    assert_eq!(
        fs::read_to_string(dir.join("20260102T030405.678Z.history.txt")).unwrap(),
        "state rows\n"
    );
    // Never relaunches, so it never touches the relaunch record.
    assert!(!dir.join("relaunch.json").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_native_fault_writes_a_dump_with_the_exception() {
    let dir = temp_dir();
    assert_eq!(run(crasher("fault", &dir, 10, START)), ACCESS_VIOLATION);
    let path = dir.join("20260102T030405.678Z.dmp");
    assert_no_heap(&path);
    let dump = Dump::read(&path);
    // MINIDUMP_EXCEPTION_STREAM: thread id, alignment, then the record's ExceptionCode.
    let exception = dump.stream(ExceptionStream).unwrap();
    assert_eq!(u32_at(exception, 8), ACCESS_VIOLATION);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_stack_overflow_still_writes_a_dump() {
    let dir = temp_dir();
    assert_eq!(run(crasher("overflow", &dir, 10, START)), STACK_OVERFLOW);
    let dump = Dump::read(&dir.join("20260102T030405.678Z.dmp"));
    assert_eq!(
        u32_at(dump.stream(ExceptionStream).unwrap(), 8),
        STACK_OVERFLOW
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn pruning_keeps_the_newest_dumps_and_their_history() {
    let dir = temp_dir();
    for stem in [
        "20250101T000000.000Z",
        "20250102T000000.000Z",
        "20250103T000000.000Z",
    ] {
        fs::write(dir.join(format!("{stem}.dmp")), "old").unwrap();
        fs::write(dir.join(format!("{stem}.history.txt")), "old").unwrap();
    }
    fs::write(dir.join("notes.txt"), "not a dump").unwrap();
    assert_eq!(run(crasher("panic", &dir, 2, START)), ABORTED);
    assert_eq!(
        names(&dir),
        [
            "20250103T000000.000Z.dmp",
            "20250103T000000.000Z.history.txt",
            "20260102T030405.678Z.dmp",
            "20260102T030405.678Z.history.txt",
            "notes.txt",
        ]
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_guard_stops_the_fourth_relaunch_within_ten_minutes() {
    let dir = temp_dir();
    let record_file = dir.join("relaunch.json");
    let pidfile = dir.join("relaunched.pid");
    let crash = |now: u64| {
        let mut c = crasher("panic", &dir, 10, now);
        c.env("CAY_TEST_RECORD", &record_file);
        let crashed = c.spawn().unwrap();
        let pid = crashed.id();
        assert_eq!(wait_exit(crashed), ABORTED);
        pid
    };
    for i in 0..3 {
        let crashed = crash(START + i * MINUTE);
        let (relaunched, given) = wait_relaunched(&pidfile);
        assert_eq!(given, crashed);
        terminate(relaunched);
    }
    assert!(
        !dir.join("LOOP").exists(),
        "a loop marker before the guard tripped"
    );
    let record = fs::read_to_string(&record_file).unwrap();
    assert_eq!(
        record,
        format!(
            "{{\"relaunches\":[{},{},{}]}}\n",
            START,
            START + MINUTE,
            START + 2 * MINUTE
        )
    );
    crash(START + 3 * MINUTE);
    thread::sleep(SETTLE);
    assert!(!pidfile.exists(), "a fourth relaunch within ten minutes");
    assert_eq!(fs::read_to_string(&record_file).unwrap(), record);
    // The record was replaced through a staging file, which is gone.
    assert!(!dir.join(".relaunch.json.cay-partial").exists());
    // Staying down leaves the marker the next start reports.
    assert_eq!(fs::read(dir.join("LOOP")).unwrap(), b"");
    assert_eq!(dumps(&dir).len(), 4);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nothing_starts_when_the_record_cannot_be_written() {
    let dir = temp_dir();
    // A folder where the record belongs: reading it fails, and so does renaming over it.
    let record = dir.join("relaunch.json");
    fs::create_dir(&record).unwrap();
    let mut c = crasher("panic", &dir, 10, START);
    c.env("CAY_TEST_RECORD", &record);
    assert_eq!(run(c), ABORTED);
    thread::sleep(SETTLE);
    assert!(
        !dir.join("relaunched.pid").exists(),
        "an unrecorded relaunch"
    );
    assert!(!dir.join(".relaunch.json.cay-partial").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_dump_that_cannot_be_written_gets_no_history() {
    let dir = temp_dir();
    // The name this crash's dump would take is already used, so the dump is skipped.
    fs::create_dir(dir.join("20260102T030405.678Z.dmp")).unwrap();
    assert_eq!(run(crasher("panic", &dir, 10, START)), ABORTED);
    assert!(!dir.join("20260102T030405.678Z.history.txt").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_a_debug_build_prints_the_panic() {
    let dir = temp_dir();
    let mut c = crasher("panic", &dir, 10, START);
    c.stderr(Stdio::piped());
    let out = c.output().unwrap();
    assert_eq!(out.status.code().map(|c| c as u32), Some(ABORTED));
    let printed = String::from_utf8_lossy(&out.stderr).contains("forced panic");
    assert_eq!(printed, cfg!(debug_assertions));
    // The dump is written either way.
    assert_eq!(dumps(&dir), ["20260102T030405.678Z.dmp"]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_relaunch_helper_leaves_the_crashed_processs_job() {
    let dir = temp_dir();
    let job = job(JOB_OBJECT_LIMIT_BREAKAWAY_OK);
    let relaunched = crash_in_job(&dir, &job);
    assert!(!in_job(relaunched, &job));
    // Closing the job ends what is in it; the helper is not.
    drop(job);
    thread::sleep(SETTLE);
    assert!(alive(relaunched));
    terminate(relaunched);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_job_that_forbids_breakaway_keeps_the_helper_but_it_still_starts() {
    let dir = temp_dir();
    let job = job(0);
    let relaunched = crash_in_job(&dir, &job);
    assert!(in_job(relaunched, &job));
    assert!(alive(relaunched));
    terminate(relaunched);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_zero_keep_is_refused_and_a_second_install_is_busy() {
    let dir = temp_dir();
    let mut c = crasher("misuse", &dir, 1, START);
    c.env_remove("CAY_TEST_NOW");
    assert_eq!(run(c), 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_crash_reaches_windows_error_reporting() {
    let dir = temp_dir();
    // File times can lag the clock slightly; a margin keeps an earlier run's reports out.
    let since = SystemTime::now() - Duration::from_millis(100);
    assert_eq!(run(crasher("panic", &dir, 10, START)), ABORTED);
    assert_eq!(run(crasher("fault", &dir, 10, START + 1)), ACCESS_VIOLATION);
    assert_eq!(wer_reports(since), Vec::<PathBuf>::new());
    // The exclusion is the current user's registry value for this file name.
    let exe = env::current_exe().unwrap();
    let excluded = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\Windows Error Reporting\ExcludedApplications",
            "/v",
        ])
        .arg(exe.file_name().unwrap())
        .output()
        .unwrap();
    assert!(excluded.status.success());
    fs::remove_dir_all(&dir).unwrap();
}
