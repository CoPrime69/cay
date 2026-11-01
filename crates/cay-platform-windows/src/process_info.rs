//! Who a process is: its image path and who started it. Shared by the process backend, the pipe's
//! client check and `cay-bridge`'s parent check.

use std::ffi::OsString;
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;

use cay_platform::{PlatformError, Result};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, GetLastError, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

use crate::error::{from_win32, last_error};

/// Opens process `pid`; `NotFound` when no process has that pid.
pub(crate) fn open(pid: u32, access: u32) -> Result<OwnedHandle> {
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
pub(crate) fn image_path(pid: u32, buf: &mut [u16]) -> Option<PathBuf> {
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

/// When a process was created, comparable as a number.
fn created(process: *mut std::ffi::c_void) -> Result<u64> {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut at, mut a, mut b, mut c) = (zero, zero, zero, zero);
    // SAFETY: the handle is valid for the call and all four out-pointers are.
    if unsafe { GetProcessTimes(process, &mut at, &mut a, &mut b, &mut c) } == 0 {
        return Err(last_error());
    }
    Ok(u64::from(at.dwHighDateTime) << 32 | u64::from(at.dwLowDateTime))
}

/// The pid of the process that started this one, by the process list.
fn parent_pid() -> Result<u32> {
    // SAFETY: no preconditions; failure returns INVALID_HANDLE_VALUE, checked next.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: plain data, so all zeros is valid; `dwSize` is set next.
    let mut entry: PROCESSENTRY32W = unsafe { mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    // SAFETY: the snapshot is valid and `entry.dwSize` is set.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        if entry.th32ProcessID == me {
            return Ok(entry.th32ParentProcessID);
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    Err(PlatformError::NotFound)
}

/// The image of the process that started this one. Windows records only the parent's pid, which a
/// later process can reuse once the parent exits, so a holder of that pid younger than this
/// process is not the parent and is `NotFound`.
pub fn parent_image() -> Result<PathBuf> {
    let pid = parent_pid()?;
    let parent = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    // SAFETY: the pseudo-handle needs no closing and is always valid.
    let me = unsafe { GetCurrentProcess() };
    if created(parent.as_raw_handle())? > created(me)? {
        return Err(PlatformError::NotFound);
    }
    // The handle above keeps the pid from being reused while the image is read.
    let mut buf = vec![0u16; 32 * 1024];
    image_path(pid, &mut buf).ok_or(PlatformError::Denied)
}
