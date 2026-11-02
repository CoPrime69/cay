//! `WinProcesses` and `WinMemory` on the real OS. Every child is this test binary run again with
//! `CAY_TEST_HELPER` naming what it does (see `helper`); in a normal run `helper` does nothing.

#![cfg(windows)]

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, HandleOrNull, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, ptr, thread};

use cay_platform::{
    LaunchSpec, MemPriority, Memory, PipeHandle, PlatformError, ProcPriority, Processes,
};
use cay_platform_windows::{WinMemory, WinProcesses};
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Console::GetConsoleProcessList;
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_BREAKAWAY_FROM_JOB, CreateEventW, GetCurrentProcess,
    GetExitCodeProcess, GetPriorityClass, GetProcessHandleCount, GetProcessInformation,
    MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
    MEMORY_PRIORITY_VERY_LOW, NORMAL_PRIORITY_CLASS, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, ProcessMemoryPriority, SetEvent,
    TerminateProcess, WaitForSingleObject,
};

/// The helper's mode.
const MODE: &str = "CAY_TEST_HELPER";
/// Where a helper writes the pid of a process it started.
const PIDFILE: &str = "CAY_TEST_PIDFILE";
/// Arguments that make libtest run only `helper`.
const HELPER_ARGS: [&str; 3] = ["--exact", "helper", "--nocapture"];
/// Marks where the arguments for the `args` mode start; libtest reads them as filters that match nothing.
const ARGS_MARK: &str = "CAYARGS";
/// How long a sleeping helper lives, so a stray one ends on its own.
const SLEEP: Duration = Duration::from_secs(30);
/// A dropped child must be gone within this.
const GONE: Duration = Duration::from_secs(1);
/// The bound on a helper's own work before the test checks it.
const STARTUP: Duration = Duration::from_secs(10);
/// Long enough for a helper that fails at start to have exited.
const SETTLE: Duration = Duration::from_millis(100);
/// A pid no process has (pids are multiples of 4, far below this).
const NO_PID: u32 = 0xFFFF_FFFC;
/// What the `alloc` helper allocates and touches.
const ALLOC: u64 = 64 << 20;

/// The helper entry point. Does nothing unless `CAY_TEST_HELPER` is set.
#[test]
fn helper() {
    let Some(mode) = env::var_os(MODE) else {
        return;
    };
    let code = match mode.to_str() {
        Some("sleep") => {
            thread::sleep(SLEEP);
            0
        }
        Some("alloc") => {
            let block = std::hint::black_box(vec![1u8; ALLOC as usize]);
            thread::sleep(SLEEP);
            drop(block);
            0
        }
        Some("grandchild") => spawn_grandchild(),
        Some("launcher") => launch_and_wait(),
        Some("context") => check_context(),
        Some("args") => check_args(),
        Some("handle") => use_handle(),
        Some("handle_count") => count_handles(),
        Some("console") => console_processes(),
        Some("stdout") => {
            print!("x");
            0
        }
        _ => 99,
    };
    std::process::exit(code);
}

/// Exits 0 when launches that fail, with and without a stdin pipe, and a launch whose child is
/// then dropped leave this process's handle count where it was.
fn count_handles() -> i32 {
    let (reader, _writer) = std::io::pipe().unwrap();
    let missing = LaunchSpec {
        exe: env::temp_dir().join("cay-no-such-program.exe"),
        ..LaunchSpec::default()
    };
    let missing_with_stdin = LaunchSpec {
        stdin: Some(PipeHandle(reader.as_raw_handle() as u64)),
        ..missing.clone()
    };
    let round = |n: usize| {
        for _ in 0..n {
            assert!(WinProcesses.launch(&missing).is_err());
            assert!(WinProcesses.launch(&missing_with_stdin).is_err());
        }
        drop(WinProcesses.launch(&helper_spec("sleep")).unwrap());
    };
    // The first round loads what launching needs once per process.
    round(1);
    let before = handle_count();
    for _ in 0..10 {
        round(10);
    }
    let after = handle_count();
    // A leak on any path adds at least 10; the slack absorbs the OS thread pool's own handles.
    if after <= before + 5 { 0 } else { 10 }
}

fn handle_count() -> u32 {
    let mut n = 0;
    // SAFETY: the pseudo-handle needs no closing and `n` is a valid out pointer.
    assert_ne!(
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut n) },
        0
    );
    n
}

/// Exits with the number of processes attached to this process's console (0 without one).
fn console_processes() -> i32 {
    let mut pids = [0u32; 16];
    // SAFETY: `pids` holds the 16 entries the call is told about.
    let n = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 16) };
    n as i32
}

/// Refuses to break away from the job, then starts a sleeping grandchild and exits.
fn spawn_grandchild() -> i32 {
    let breakaway = helper_command("sleep")
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    if let Ok(mut escaped) = breakaway {
        let _ = escaped.kill();
        return 6;
    }
    match helper_command("sleep").spawn() {
        Ok(grandchild) => {
            write_pid(grandchild.id());
            0
        }
        Err(_) => 7,
    }
}

/// Launches a sleeping child through `WinProcesses` and waits to be killed.
fn launch_and_wait() -> i32 {
    let Ok(child) = WinProcesses.launch(&helper_spec("sleep")) else {
        return 8;
    };
    write_pid(child.pid);
    thread::sleep(SLEEP);
    drop(child);
    0
}

/// Exits 0 when the environment, the working folder and the command line are as `context` set them.
fn check_context() -> i32 {
    let value = env::var_os("CAY_TEST_VALUE");
    let temps: Vec<_> = env::vars_os()
        .filter(|(k, _)| k.eq_ignore_ascii_case("TEMP"))
        .collect();
    let on_command_line = env::args_os().any(|a| a.to_string_lossy().contains("secret value"));
    let cwd = env::current_dir().ok().map(fs::canonicalize);
    let want_cwd = env::var_os("CAY_TEST_CWD").map(fs::canonicalize);
    let ok = value.as_deref() == Some("secret value".as_ref())
        && temps.len() == 1
        && temps[0].1 == "cay-override"
        && !on_command_line
        && matches!((cwd, want_cwd), (Some(Ok(a)), Some(Ok(b))) if a == b);
    if ok { 0 } else { 3 }
}

/// Exits 0 when the arguments after `ARGS_MARK` equal `CAY_TEST_EXPECT` split on U+001F.
fn check_args() -> i32 {
    let got: Vec<OsString> = env::args_os()
        .skip_while(|a| a != ARGS_MARK)
        .skip(1)
        .collect();
    let want: Vec<OsString> = env::var("CAY_TEST_EXPECT")
        .unwrap_or_default()
        .split('\u{1f}')
        .map(OsString::from)
        .collect();
    if got == want { 0 } else { 4 }
}

/// Reads one byte from stdin when asked, then signals the event whose handle value the test
/// passed, which reaches the test's event only if the handle was inherited.
fn use_handle() -> i32 {
    if env::var_os("CAY_TEST_STDIN").is_some() {
        let mut byte = [0u8];
        if std::io::stdin().read_exact(&mut byte).is_err() || byte != *b"x" {
            return 5;
        }
    }
    let Some(raw) = env::var("CAY_TEST_EVENT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    else {
        return 9;
    };
    // SAFETY: SetEvent only reads the handle value; one that is not open here fails harmlessly.
    unsafe { SetEvent(raw as _) };
    0
}

fn helper_args() -> Vec<OsString> {
    HELPER_ARGS.iter().map(OsString::from).collect()
}

fn helper_spec(mode: &str) -> LaunchSpec {
    LaunchSpec {
        exe: env::current_exe().unwrap(),
        args: helper_args(),
        env: vec![(MODE.into(), mode.into())],
        ..LaunchSpec::default()
    }
}

fn helper_command(mode: &str) -> Command {
    let mut c = Command::new(env::current_exe().unwrap());
    c.args(HELPER_ARGS)
        .env(MODE, mode)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

/// A fresh pid file path for one test.
fn pidfile() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    env::temp_dir().join(format!(
        "cay-test-{}-{}.pid",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Writes the pid file whole, so a reader never sees half of it.
fn write_pid(pid: u32) {
    let path = PathBuf::from(env::var_os(PIDFILE).unwrap());
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, pid.to_string()).unwrap();
    fs::rename(&tmp, &path).unwrap();
}

fn wait_pid(path: &Path) -> u32 {
    let start = Instant::now();
    loop {
        if let Ok(s) = fs::read_to_string(path) {
            let _ = fs::remove_file(path);
            return s.parse().unwrap();
        }
        assert!(start.elapsed() < STARTUP, "no pid file after {STARTUP:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn open(pid: u32, access: u32) -> OwnedHandle {
    // SAFETY: OpenProcess has no preconditions; HandleOrNull takes ownership of what it returns.
    let h = unsafe { HandleOrNull::from_raw_handle(OpenProcess(access, 0, pid)) };
    OwnedHandle::try_from(h).expect("OpenProcess failed")
}

fn exit_code(pid: u32) -> u32 {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    let mut code = 0;
    // SAFETY: `h` is an open process handle and `code` is a valid out pointer.
    assert_ne!(
        unsafe { GetExitCodeProcess(h.as_raw_handle(), &mut code) },
        0
    );
    code
}

fn priority_class(pid: u32) -> u32 {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    // SAFETY: `h` is an open process handle with query rights.
    unsafe { GetPriorityClass(h.as_raw_handle()) }
}

fn memory_priority(pid: u32) -> u32 {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION);
    let mut info = MEMORY_PRIORITY_INFORMATION { MemoryPriority: 0 };
    // SAFETY: `info` is the struct this information class writes, and the size says so.
    let ok = unsafe {
        GetProcessInformation(
            h.as_raw_handle(),
            ProcessMemoryPriority,
            (&raw mut info).cast(),
            size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
        )
    };
    assert_ne!(ok, 0);
    info.MemoryPriority
}

fn terminate(pid: u32) {
    let h = open(pid, PROCESS_TERMINATE);
    // SAFETY: `h` is an open process handle with terminate rights.
    unsafe { TerminateProcess(h.as_raw_handle(), 1) };
}

/// An unnamed manual-reset event whose handle any child that inherits everything would get.
fn inheritable_event() -> OwnedHandle {
    let sa = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        nLength: size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: `sa` outlives the call; HandleOrNull takes ownership of the returned handle.
    let h = unsafe { HandleOrNull::from_raw_handle(CreateEventW(&sa, 1, 0, ptr::null())) };
    OwnedHandle::try_from(h).expect("CreateEventW failed")
}

fn signaled(event: &OwnedHandle) -> bool {
    // SAFETY: `event` is an open event handle.
    match unsafe { WaitForSingleObject(event.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => true,
        WAIT_TIMEOUT => false,
        other => panic!("wait failed: {other}"),
    }
}

/// Launches `spec`, waits for the helper to exit and returns its exit code.
fn run(spec: &LaunchSpec) -> u32 {
    let p = WinProcesses;
    let child = p.launch(spec).unwrap();
    p.watch_exit(child.pid)
        .recv_timeout(STARTUP)
        .expect("helper did not exit");
    // The handle keeps the process object, so its pid still names it here.
    exit_code(child.pid)
}

#[test]
fn a_child_dies_within_a_second_of_its_handle_dropping() {
    let p = WinProcesses;
    let child = p.launch(&helper_spec("sleep")).unwrap();
    let exited = p.watch_exit(child.pid);
    assert!(exited.recv_timeout(SETTLE).is_err(), "the child should run");
    drop(child);
    exited
        .recv_timeout(GONE)
        .expect("the child outlived its handle");
}

#[test]
fn a_detached_child_runs_and_dies_with_its_handle() {
    let p = WinProcesses;
    let child = p
        .launch(&LaunchSpec {
            detached: true,
            ..helper_spec("sleep")
        })
        .unwrap();
    let exited = p.watch_exit(child.pid);
    assert!(exited.recv_timeout(SETTLE).is_err(), "the child should run");
    drop(child);
    exited
        .recv_timeout(GONE)
        .expect("the child outlived its handle");
}

#[test]
fn a_grandchild_cannot_break_away_and_dies_with_the_job() {
    let p = WinProcesses;
    let file = pidfile();
    let mut spec = helper_spec("grandchild");
    spec.env.push((PIDFILE.into(), file.clone().into()));
    let child = p.launch(&spec).unwrap();
    p.watch_exit(child.pid)
        .recv_timeout(STARTUP)
        .expect("helper did not exit");
    assert_eq!(exit_code(child.pid), 0, "6: breakaway was allowed");
    let grandchild = wait_pid(&file);
    let gone = p.watch_exit(grandchild);
    assert!(
        gone.recv_timeout(SETTLE).is_err(),
        "the grandchild should outlive its parent while the job is open"
    );
    drop(child);
    gone.recv_timeout(GONE)
        .expect("the grandchild outlived the job");
}

#[test]
fn children_die_when_their_launcher_is_killed() {
    let p = WinProcesses;
    let file = pidfile();
    let mut launcher = helper_command("launcher")
        .env(PIDFILE, &file)
        .spawn()
        .unwrap();
    let child = wait_pid(&file);
    let gone = p.watch_exit(child);
    assert!(gone.recv_timeout(SETTLE).is_err(), "the child should run");
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    gone.recv_timeout(GONE)
        .expect("the child outlived its launcher");
}

#[test]
fn an_unbound_child_outlives_its_handle() {
    let p = WinProcesses;
    let child = p
        .launch(&LaunchSpec {
            unbound: true,
            ..helper_spec("sleep")
        })
        .unwrap();
    let pid = child.pid;
    let exited = p.watch_exit(pid);
    drop(child);
    let survived = exited.recv_timeout(SETTLE).is_err();
    terminate(pid);
    assert!(
        survived,
        "a child without a job should not die with its handle"
    );
}

#[test]
fn env_and_working_folder_reach_the_child_and_not_its_command_line() {
    let cwd = env::temp_dir();
    let mut spec = helper_spec("context");
    spec.cwd = Some(cwd.clone());
    spec.env.extend([
        ("CAY_TEST_VALUE".into(), "secret value".into()),
        // Windows names are case-insensitive: this replaces the inherited TEMP.
        ("temp".into(), "cay-override".into()),
        ("CAY_TEST_CWD".into(), cwd.into()),
    ]);
    assert_eq!(run(&spec), 0);
}

#[test]
fn args_reach_the_child_unchanged() {
    let args = [
        "plain",
        "two words",
        "",
        "quote\"inside",
        r"trailing\",
        r"C:\Program Files\x\",
        r#"back\\"slash"#,
        "tab\there",
        "unicod\u{e9} \u{2713}",
        r"\\server\share",
    ];
    let mut spec = helper_spec("args");
    spec.args.push(ARGS_MARK.into());
    spec.args.extend(args.iter().map(OsString::from));
    spec.env
        .push(("CAY_TEST_EXPECT".into(), args.join("\u{1f}").into()));
    assert_eq!(run(&spec), 0);
}

#[test]
fn only_the_stdin_pipe_is_inherited() {
    let event = inheritable_event();
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut spec = helper_spec("handle");
    spec.env.extend([
        (
            "CAY_TEST_EVENT".into(),
            (event.as_raw_handle() as usize).to_string().into(),
        ),
        ("CAY_TEST_STDIN".into(), "1".into()),
    ]);
    spec.stdin = Some(PipeHandle(reader.as_raw_handle() as u64));
    let p = WinProcesses;
    let child = p.launch(&spec).unwrap();
    drop(reader);
    writer.write_all(b"x").unwrap();
    drop(writer);
    p.watch_exit(child.pid)
        .recv_timeout(STARTUP)
        .expect("helper did not exit");
    assert_eq!(exit_code(child.pid), 0, "5: stdin did not arrive");
    assert!(!signaled(&event), "an unrelated inheritable handle leaked");
}

#[test]
fn a_child_writes_to_the_stdout_it_was_given() {
    let (mut from_child, child_out) = std::io::pipe().unwrap();
    let mut spec = helper_spec("stdout");
    spec.stdout = Some(PipeHandle(child_out.as_raw_handle() as u64));
    let child = WinProcesses.launch(&spec).unwrap();
    drop(child_out);
    let mut got = String::new();
    std::io::Read::read_to_string(&mut from_child, &mut got).unwrap();
    // The helper is a test binary, whose harness prints too.
    assert!(got.contains('x'), "{got}");
    drop(child);
}

#[test]
fn nothing_is_inherited_without_stdin() {
    let event = inheritable_event();
    let mut spec = helper_spec("handle");
    spec.env.push((
        "CAY_TEST_EVENT".into(),
        (event.as_raw_handle() as usize).to_string().into(),
    ));
    assert_eq!(run(&spec), 0);
    assert!(!signaled(&event), "an unrelated inheritable handle leaked");
}

#[test]
fn a_child_that_inherits_everything_gets_the_event() {
    // The control for the two tests above: the helper does reach an inherited event.
    let event = inheritable_event();
    let status = helper_command("handle")
        .env(
            "CAY_TEST_EVENT",
            (event.as_raw_handle() as usize).to_string(),
        )
        .status()
        .unwrap();
    assert!(status.success());
    assert!(signaled(&event));
}

#[test]
fn launch_priority_and_set_priority_set_the_priority_class() {
    let p = WinProcesses;
    let child = p
        .launch(&LaunchSpec {
            priority: ProcPriority::BelowNormal,
            ..helper_spec("sleep")
        })
        .unwrap();
    assert_eq!(priority_class(child.pid), BELOW_NORMAL_PRIORITY_CLASS);
    p.set_priority(child.pid, ProcPriority::Normal).unwrap();
    assert_eq!(priority_class(child.pid), NORMAL_PRIORITY_CLASS);
}

/// Waits until the `alloc` helper has its block, returning its memory then.
fn allocated(pid: u32) -> cay_platform::MemInfo {
    let start = Instant::now();
    loop {
        let m = WinProcesses.memory(pid).unwrap();
        if m.private_commit >= ALLOC && m.working_set >= ALLOC {
            return m;
        }
        assert!(
            start.elapsed() < STARTUP,
            "the helper's allocation never showed: {m:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn memory_reports_a_childs_allocation_and_no_gpu_use() {
    let child = WinProcesses.launch(&helper_spec("alloc")).unwrap();
    let m = allocated(child.pid);
    assert!(m.private_commit < 1 << 30, "implausible commit: {m:?}");
    assert_eq!((m.gpu_dedicated, m.gpu_shared), (0, 0), "{m:?}");
}

#[test]
fn trim_empties_the_working_set() {
    let child = WinProcesses.launch(&helper_spec("alloc")).unwrap();
    let before = allocated(child.pid);
    WinMemory.trim(child.pid).unwrap();
    let after = WinProcesses.memory(child.pid).unwrap();
    assert!(
        after.working_set < before.working_set / 2,
        "{before:?} -> {after:?}"
    );
    assert!(after.private_commit >= ALLOC, "trimming keeps commit");
}

#[test]
fn memory_priority_reads_back() {
    let child = WinProcesses.launch(&helper_spec("sleep")).unwrap();
    for (p, want) in [
        (MemPriority::VeryLow, MEMORY_PRIORITY_VERY_LOW),
        (MemPriority::Low, MEMORY_PRIORITY_LOW),
        (MemPriority::Normal, MEMORY_PRIORITY_NORMAL),
    ] {
        WinMemory.set_priority(child.pid, p).unwrap();
        assert_eq!(memory_priority(child.pid), want, "{p:?}");
    }
}

#[test]
fn enumerate_lists_this_process_and_a_child_with_their_paths() {
    let child = WinProcesses.launch(&helper_spec("sleep")).unwrap();
    let procs = WinProcesses.enumerate().unwrap();
    let exe = env::current_exe().unwrap();
    for pid in [std::process::id(), child.pid] {
        let p = procs
            .iter()
            .find(|p| p.pid == pid)
            .unwrap_or_else(|| panic!("pid {pid} not listed"));
        assert!(
            p.exe.as_os_str().eq_ignore_ascii_case(exe.as_os_str()),
            "{p:?}"
        );
    }
}

#[test]
fn a_missing_process_is_not_found() {
    let p = WinProcesses;
    assert_eq!(p.memory(NO_PID), Err(PlatformError::NotFound));
    assert_eq!(
        p.set_priority(NO_PID, ProcPriority::Normal),
        Err(PlatformError::NotFound)
    );
    assert_eq!(WinMemory.trim(NO_PID), Err(PlatformError::NotFound));
    assert_eq!(
        WinMemory.set_priority(NO_PID, MemPriority::Low),
        Err(PlatformError::NotFound)
    );
    // A process that is not there has exited, so its watch fires at once.
    assert!(p.watch_exit(NO_PID).recv_timeout(GONE).is_ok());
}

#[test]
fn launching_a_missing_exe_is_not_found() {
    let spec = LaunchSpec {
        exe: env::temp_dir().join("cay-no-such-program.exe"),
        ..LaunchSpec::default()
    };
    assert_eq!(
        WinProcesses.launch(&spec).unwrap_err(),
        PlatformError::NotFound
    );
}

#[test]
fn a_batch_file_is_refused() {
    // cmd.exe would parse the command line by rules the argument quoting does not follow.
    let dir = env::temp_dir().join(format!("cay-test-bat-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    for name in ["x.bat", "x.CMD", "x.bat. "] {
        let bat = dir.join(name.trim_end_matches(['.', ' ']));
        fs::write(&bat, "@exit 0\r\n").unwrap();
        let spec = LaunchSpec {
            exe: dir.join(name),
            args: vec!["a&b".into()],
            ..LaunchSpec::default()
        };
        assert_eq!(
            WinProcesses.launch(&spec).map(|c| c.pid),
            Err(PlatformError::Unsupported),
            "{name}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn launches_leak_no_handle_on_success_or_failure() {
    // Counted in a helper process, where no other test opens handles meanwhile.
    assert_eq!(run(&helper_spec("handle_count")), 0);
}

#[test]
fn a_child_gets_a_console_of_its_own_or_none_when_detached() {
    // The helper exits with the number of processes on its console: 1 for a new windowless
    // console, more had it shared the test's, 0 for none.
    assert_eq!(run(&helper_spec("console")), 1);
    assert_eq!(
        run(&LaunchSpec {
            detached: true,
            ..helper_spec("console")
        }),
        0
    );
}

#[test]
fn a_nul_in_an_argument_or_variable_is_refused() {
    let bad_arg = LaunchSpec {
        args: vec!["a\0b".into()],
        ..helper_spec("sleep")
    };
    let mut bad_env = helper_spec("sleep");
    bad_env.env.push(("A=B".into(), "x".into()));
    for spec in [bad_arg, bad_env] {
        // ERROR_INVALID_PARAMETER
        assert_eq!(
            WinProcesses.launch(&spec).unwrap_err(),
            PlatformError::Os(87)
        );
    }
}

/// Needs a desktop session with a GPU, which CI runners lack, so it runs by hand:
/// `cargo test -p cay-platform-windows -- --ignored`.
#[test]
#[ignore = "needs a desktop session with a GPU"]
fn some_process_of_this_user_has_gpu_memory() {
    let p = WinProcesses;
    let gpu_users = p
        .enumerate()
        .unwrap()
        .iter()
        .filter_map(|proc| p.memory(proc.pid).ok())
        .filter(|m| m.gpu_dedicated + m.gpu_shared > 0)
        .count();
    assert!(gpu_users > 0);
}
