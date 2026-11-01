//! `Processes` and `Memory` on Win32 (docs/architecture.md, "Windows backend").

pub(crate) mod launch;

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::thread;

use cay_platform::{
    ChildHandle, LaunchSpec, MemInfo, MemPriority, Memory, PlatformError, ProcInfo, ProcPriority,
    Processes, Receiver, Result,
};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, GetLastError, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32EmptyWorkingSet, K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
};
use windows_sys::Win32::System::Threading::{
    INFINITE, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW, MEMORY_PRIORITY_NORMAL,
    MEMORY_PRIORITY_VERY_LOW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, ProcessMemoryPriority,
    QueryFullProcessImageNameW, SetPriorityClass, SetProcessInformation, WaitForSingleObject,
};

use crate::error::{from_win32, last_error};
use crate::pdh;

/// Stack of an exit-watch thread, which only waits.
const WATCH_STACK: usize = 64 * 1024;
/// The longest Win32 path, in UTF-16 units.
const MAX_PATH_UNITS: usize = 32_768;

/// [`Processes`] on Win32.
///
/// - `launch` binds a child to a job of its own that ends it, and every process it starts, when
///   the `ChildHandle` drops or Cay exits for any reason. An `unbound` child outlives its handle
///   and leaves any job Cay runs in that allows breakaway.
///   Children get no window (`CREATE_NO_WINDOW`, or `DETACHED_PROCESS` when `detached`), inherit
///   only their stdin pipe, and get `env` on top of Cay's environment, never on the command line.
///   `exe` is used as given and never searched for on `PATH`, so callers pass a full path; a
///   `.bat` or `.cmd` file is `Unsupported`.
/// - `watch_exit` waits on one parked thread per call. Its receiver fires once at exit, at once
///   for a pid no process has, and disconnects without firing when the process cannot be
///   watched (`Denied`).
/// - `enumerate` gives each process's full path where Windows lets Cay read it, otherwise only its
///   file name (protected processes and other users' processes).
/// - `memory` adds the process's GPU memory from the `GPU Process Memory` counters, 0 when they
///   are missing or cannot be read (`Capabilities::pdh` says whether the machine has them). The
///   first call in a process is slow while Windows loads the counter names, so it belongs off any
///   gated path (docs/architecture.md, "Windows backend", has the measured time).
#[derive(Debug, Default)]
pub struct WinProcesses;

impl Processes for WinProcesses {
    fn enumerate(&self) -> Result<Vec<ProcInfo>> {
        // SAFETY: no preconditions; failure returns INVALID_HANDLE_VALUE, checked next.
        let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut path = vec![0u16; MAX_PATH_UNITS];
        let mut procs = Vec::new();
        // SAFETY: the snapshot is open and `entry.dwSize` is set, as the call requires.
        let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
        while more {
            let pid = entry.th32ProcessID;
            let exe = image_path(pid, &mut path).unwrap_or_else(|| {
                let name = &entry.szExeFile;
                let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                PathBuf::from(OsString::from_wide(&name[..len]))
            });
            procs.push(ProcInfo { pid, exe });
            // SAFETY: as for Process32FirstW.
            more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
        }
        // SAFETY: GetLastError only reads this thread's error, last set by Process32NextW.
        match unsafe { GetLastError() } {
            ERROR_NO_MORE_FILES => Ok(procs),
            code => Err(from_win32(code)),
        }
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<ChildHandle> {
        launch::launch(spec)
    }

    fn watch_exit(&self, pid: u32) -> Receiver<()> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        match open(pid, PROCESS_SYNCHRONIZE) {
            Ok(process) => {
                // A thread that fails to start drops `tx`, so the receiver disconnects.
                let _ = thread::Builder::new()
                    .name("cay-exit-watch".into())
                    .stack_size(WATCH_STACK)
                    .spawn(move || {
                        // SAFETY: `process` is open with SYNCHRONIZE and owned by this thread.
                        let r = unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
                        if r == WAIT_OBJECT_0 {
                            let _ = tx.send(());
                        }
                    });
            }
            Err(PlatformError::NotFound) => {
                let _ = tx.send(());
            }
            Err(_) => {}
        }
        rx
    }

    fn set_priority(&self, pid: u32, p: ProcPriority) -> Result<()> {
        let process = open(pid, PROCESS_SET_INFORMATION)?;
        // SAFETY: `process` is open with PROCESS_SET_INFORMATION.
        let ok = unsafe { SetPriorityClass(process.as_raw_handle(), launch::priority_class(p)) };
        if ok == 0 { Err(last_error()) } else { Ok(()) }
    }

    fn memory(&self, pid: u32) -> Result<MemInfo> {
        let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let mut c = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: `process` is open with query rights; `c` is the extended counters struct,
        // which the call accepts in place of the basic one when `cb` says so.
        let ok =
            unsafe { K32GetProcessMemoryInfo(process.as_raw_handle(), (&raw mut c).cast(), c.cb) };
        if ok == 0 {
            return Err(last_error());
        }
        let (gpu_dedicated, gpu_shared) = pdh::gpu_memory(pid);
        Ok(MemInfo {
            private_commit: c.PrivateUsage as u64,
            working_set: c.WorkingSetSize as u64,
            gpu_dedicated,
            gpu_shared,
        })
    }
}

/// [`Memory`] on Win32: `EmptyWorkingSet` and the process's memory priority.
#[derive(Debug, Default)]
pub struct WinMemory;

impl Memory for WinMemory {
    fn trim(&self, pid: u32) -> Result<()> {
        let process = open(pid, PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION)?;
        // SAFETY: `process` is open with the rights EmptyWorkingSet needs.
        if unsafe { K32EmptyWorkingSet(process.as_raw_handle()) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    fn set_priority(&self, pid: u32, p: MemPriority) -> Result<()> {
        let process = open(pid, PROCESS_SET_INFORMATION)?;
        let info = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: match p {
                MemPriority::VeryLow => MEMORY_PRIORITY_VERY_LOW,
                MemPriority::Low => MEMORY_PRIORITY_LOW,
                MemPriority::Normal => MEMORY_PRIORITY_NORMAL,
            },
        };
        // SAFETY: `process` is open with PROCESS_SET_INFORMATION; `info` is the struct this
        // information class reads, and the size says so.
        let ok = unsafe {
            SetProcessInformation(
                process.as_raw_handle(),
                ProcessMemoryPriority,
                (&raw const info).cast(),
                size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            )
        };
        if ok == 0 { Err(last_error()) } else { Ok(()) }
    }
}

/// Opens process `pid`; `NotFound` when no process has that pid.
fn open(pid: u32, access: u32) -> Result<OwnedHandle> {
    // SAFETY: no preconditions; failure returns null, checked next.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        // SAFETY: GetLastError only reads this thread's error, just set by OpenProcess.
        return Err(match unsafe { GetLastError() } {
            ERROR_INVALID_PARAMETER => PlatformError::NotFound,
            code => from_win32(code),
        });
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// The full Win32 path of process `pid`'s image, if Windows lets Cay read it.
fn image_path(pid: u32, buf: &mut [u16]) -> Option<PathBuf> {
    let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` units; on success `len` is the count written, without the NUL.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    (ok != 0).then(|| PathBuf::from(OsString::from_wide(&buf[..len as usize])))
}
