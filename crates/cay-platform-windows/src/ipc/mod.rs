//! `Ipc` on named pipes (docs/architecture.md, "Windows backend"). Handles are overlapped so one
//! thread can read while another writes: synchronous I/O on one handle would wait in turn.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::{mem, ptr, slice};

use cay_platform::{Acl, Conn, Ipc, Listener, MAX_FRAME, PlatformError, Result};
use crossbeam_channel::{Sender, bounded};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED,
    GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorOwner, GetTokenInformation, LABEL_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES,
    PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent, WaitForMultipleObjects,
    WaitForSingleObject,
};

use crate::error::{INVALID, from_win32, last_error};
use crate::process_info;

/// Each direction's buffer: one largest frame and its header.
const BUFFER_BYTES: u32 = MAX_FRAME as u32 + 4;
/// How long a write waits for a peer that has stopped reading, so a hung peer cannot stall the
/// writer (est.).
const WRITE_TIMEOUT_MS: u32 = 2000;
/// Connections waiting to be taken; past this a new client is dropped.
const ACCEPT_QUEUE: usize = 16;
/// The wait before trying again when Windows refuses a new pipe instance.
const RETRY_MS: u32 = 1000;
const LONGEST_NAME: usize = 64;

/// `Ipc` on named pipes.
///
/// - The pipe is `\\.\pipe\<name>-<user SID>`. `name` is letters, digits, `.`, `_` and `-`.
/// - `listen` creates it with a security descriptor owned by the current user whose protected DACL
///   allows only that user, labelled so a lower-integrity process of that user cannot open it even
///   to read; `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a pipe already there is `Busy` rather than
///   joined; and `PIPE_REJECT_REMOTE_CLIENTS`.
/// - `connect` refuses (`Denied`) a pipe the current user does not own or that lacks `listen`'s label,
///   which a lower-integrity process cannot set, and tells the server it may not impersonate this
///   client.
/// - Dropping a `Conn`'s writer ends a read blocked on its reader; the handle closes with both.
#[derive(Default)]
pub struct WinIpc {
    peers: Arc<Peers>,
}

/// Each live connection's peer image, read when the connection was made. `None` when Windows would
/// not say.
#[derive(Default)]
struct Peers {
    images: Mutex<HashMap<u64, Option<PathBuf>>>,
    next: AtomicU64,
}

impl Peers {
    fn images(&self) -> MutexGuard<'_, HashMap<u64, Option<PathBuf>>> {
        self.images.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wraps a connected handle. `peer_pid` names the process at the other end.
    fn conn(self: &Arc<Self>, handle: OwnedHandle, peer_pid: Result<u32>) -> Result<Conn> {
        let mut buf = vec![0u16; 32 * 1024];
        let image = peer_pid
            .ok()
            .and_then(|pid| process_info::image_path(pid, &mut buf));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let pipe = Arc::new(Pipe {
            handle,
            closed: Event::new()?,
        });
        let reader = Reader {
            pipe: Arc::clone(&pipe),
            event: Event::new()?,
        };
        let writer = Writer {
            pipe,
            event: Event::new()?,
            id,
            peers: Arc::clone(self),
        };
        self.images().insert(id, image);
        Ok(Conn {
            id,
            reader: Box::new(reader),
            writer: Box::new(writer),
        })
    }
}

impl Ipc for WinIpc {
    fn listen(&self, name: &str, acl: Acl) -> Result<Listener> {
        let Acl::CurrentUser = acl;
        let path = pipe_path(name)?;
        let sddl = wide(&security_descriptor(&user_sid()?));
        let first = create_instance(&path, &sddl, true)?;
        let (tx, rx) = bounded(ACCEPT_QUEUE);
        let stop = Arc::new(Event::new()?);
        let accept = Accept {
            path,
            sddl,
            tx,
            stop: Arc::clone(&stop),
            peers: Arc::clone(&self.peers),
        };
        let thread = thread::Builder::new()
            .name("pipe-accept".into())
            .spawn(move || accept.run(first))
            .map_err(|e| crate::error::from_io(&e))?;
        Ok(Listener::new(
            rx,
            Server {
                stop,
                thread: Some(thread),
            },
        ))
    }

    fn connect(&self, name: &str) -> Result<Conn> {
        let path = pipe_path(name)?;
        let handle = open_client(&path, GENERIC_READ | GENERIC_WRITE)?;
        if !is_listeners(&owner_and_label(handle.as_raw_handle())?, &user_sid()?) {
            return Err(PlatformError::Denied);
        }
        let mut pid = 0;
        // SAFETY: the handle is a client end of a pipe and `pid` is a valid out-pointer.
        let ok = unsafe { GetNamedPipeServerProcessId(handle.as_raw_handle(), &mut pid) };
        let peer = if ok != 0 { Ok(pid) } else { Err(last_error()) };
        self.peers.conn(handle, peer)
    }

    fn client_image(&self, c: &Conn) -> Result<PathBuf> {
        match self.peers.images().get(&c.id) {
            Some(Some(image)) => Ok(image.clone()),
            Some(None) => Err(PlatformError::Denied),
            None => Err(PlatformError::NotFound),
        }
    }
}

/// Opens a pipe's client end, with no right for the server to act as this client.
fn open_client(path: &[u16], access: u32) -> Result<OwnedHandle> {
    // SAFETY: `path` is NUL-terminated and outlives the call; null attributes and template are
    // allowed; failure returns INVALID_HANDLE_VALUE, checked next.
    let raw = unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            0,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            ptr::null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        // SAFETY: only reads this thread's error, just set by CreateFileW.
        return Err(match unsafe { GetLastError() } {
            ERROR_PIPE_BUSY => PlatformError::Busy,
            ERROR_FILE_NOT_FOUND => PlatformError::NotFound,
            ERROR_ACCESS_DENIED => PlatformError::Denied,
            code => from_win32(code),
        });
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// The pipe's path, NUL-terminated. The SID keeps users' pipes apart without the core knowing it.
fn pipe_path(name: &str) -> Result<Vec<u16>> {
    let ok = !name.is_empty()
        && name.len() <= LONGEST_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !ok {
        return Err(INVALID);
    }
    Ok(wide(&format!(r"\\.\pipe\{name}-{}", user_sid()?)))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A medium mandatory label refusing lower-integrity processes. A process can only give an object a
/// label up to its own integrity.
const LABEL: &str = "(ML;;NWNRNX;;;ME)";

/// Owner the user; a protected DACL with one allow-all entry for the user; a medium mandatory label
/// that refuses lower-integrity processes reading, writing and executing.
fn security_descriptor(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})S:{LABEL}")
}

/// Message pipe written as whole frames, read as a byte stream; `Read` then needs no handling of a
/// short read of a long message. Remote clients are refused.
const PIPE_MODE: u32 =
    PIPE_TYPE_MESSAGE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;

fn create_instance(path: &[u16], sddl: &[u16], first: bool) -> Result<OwnedHandle> {
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; `sd` receives a block freed below; the size is optional.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let open_mode = PIPE_ACCESS_DUPLEX
        | FILE_FLAG_OVERLAPPED
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: `path` is NUL-terminated, `sa` and its descriptor outlive the call.
    let raw = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            open_mode,
            PIPE_MODE,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER_BYTES,
            BUFFER_BYTES,
            0,
            &sa,
        )
    };
    // Read before LocalFree can touch this thread's last error.
    // SAFETY: only reads this thread's error.
    let code = unsafe { GetLastError() };
    // SAFETY: frees the block the conversion allocated, once, after its last use.
    unsafe { LocalFree(sd) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(match code {
            // The name is taken, by this process or another.
            ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY => PlatformError::Busy,
            code => from_win32(code),
        });
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// The current user's SID as a string.
fn user_sid() -> Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: the pseudo-handle is always valid and `token` is a valid out-pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // u64s, for TOKEN_USER's alignment; 256 bytes hold the largest SID with its header.
    let mut buf = [0u64; 32];
    let mut used = 0;
    // SAFETY: the buffer holds the size given and `used` is a valid out-pointer.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut used,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: on success the buffer starts with a TOKEN_USER, aligned as u64 is.
    let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    sid_string(sid)
}

fn sid_string(sid: PSID) -> Result<String> {
    let mut text = ptr::null_mut();
    // SAFETY: `sid` is a valid SID for the call; `text` receives a block freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(last_error());
    }
    Ok(take_wide(text))
}

/// Copies a NUL-terminated string Windows allocated, and frees it.
fn take_wide(text: *mut u16) -> String {
    let mut len = 0;
    // SAFETY: the caller's API returned a NUL-terminated string.
    let s = unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(slice::from_raw_parts(text, len))
    };
    // SAFETY: frees that block, once, after its last read.
    unsafe { LocalFree(text.cast()) };
    s
}

/// Whether an object's owner and label, as `owner_and_label` reads them, are those `listen` sets.
/// Windows may add flags between `S:` and the entry, such as `AI`.
fn is_listeners(sddl: &str, sid: &str) -> bool {
    sddl.strip_prefix(&format!("O:{sid}S:"))
        .and_then(|rest| rest.strip_suffix(LABEL))
        .is_some_and(|flags| !flags.contains('('))
}

/// A kernel object's owner and mandatory label, in SDDL. The handle needs `READ_CONTROL`.
fn owner_and_label(handle: HANDLE) -> Result<String> {
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: the handle is valid, the out-pointer is valid and unwanted ones are null.
    let code = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut sd,
        )
    };
    if code != 0 {
        return Err(from_win32(code));
    }
    let result = describe(sd);
    // SAFETY: frees the block GetSecurityInfo allocated, once, after its last use.
    unsafe { LocalFree(sd) };
    result
}

/// A descriptor's owner and label, in SDDL. Only the label goes through the SDDL conversion, which
/// writes some owners as aliases, such as `LA` for the built-in Administrator, unlike `user_sid`.
fn describe(sd: PSECURITY_DESCRIPTOR) -> Result<String> {
    let (mut owner, mut defaulted): (PSID, i32) = (ptr::null_mut(), 0);
    // SAFETY: `sd` is valid and both out-pointers are; `owner` points into `sd`, which outlives it.
    if unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) } == 0 {
        return Err(last_error());
    }
    let mut text = ptr::null_mut();
    // SAFETY: `sd` is valid; `text` receives a block freed in `take_wide`; the length is optional.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            LABEL_SECURITY_INFORMATION,
            &mut text,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    let label = take_wide(text);
    Ok(format!("O:{}{label}", sid_string(owner)?))
}

/// A manual-reset event. Overlapped calls reset the one they are given.
struct Event(OwnedHandle);

impl Event {
    fn new() -> Result<Self> {
        // SAFETY: null attributes and name; failure returns null, checked next.
        let raw = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if raw.is_null() {
            return Err(last_error());
        }
        // SAFETY: a new handle that nothing else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    fn set(&self) {
        // SAFETY: the event is alive.
        unsafe { SetEvent(self.raw()) };
    }
}

fn overlapped(event: &Event) -> OVERLAPPED {
    // SAFETY: plain data, so all zeros is valid.
    let mut ov: OVERLAPPED = unsafe { mem::zeroed() };
    ov.hEvent = event.raw();
    ov
}

/// The first object of two that is signalled; `true` for `first`.
fn wait_first(first: &Event, second: &Event, timeout: u32) -> bool {
    let both = [first.raw(), second.raw()];
    // SAFETY: both handles are alive for the call.
    unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, timeout) == WAIT_OBJECT_0 }
}

/// One side's handle, with a signal that the writer has gone.
struct Pipe {
    handle: OwnedHandle,
    closed: Event,
}

impl Pipe {
    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    /// The result of an operation after any wait, cancelled or not: waits for it to finish, which
    /// is what makes it safe to let `ov` and the buffer go.
    fn finish(&self, ov: &OVERLAPPED) -> std::result::Result<u32, u32> {
        let mut n = 0;
        // SAFETY: `ov` is the operation's, alive; wait = true blocks until the kernel is done.
        if unsafe { GetOverlappedResult(self.raw(), ov, &mut n, 1) } == 0 {
            // SAFETY: only reads this thread's error, just set.
            return Err(unsafe { GetLastError() });
        }
        Ok(n)
    }

    fn cancel(&self, ov: &OVERLAPPED) {
        // SAFETY: names one operation of this handle; a finished one is a harmless failure.
        unsafe { CancelIoEx(self.raw(), ov) };
    }
}

struct Reader {
    pipe: Arc<Pipe>,
    event: Event,
}

impl Read for Reader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let len = out.len().min(u32::MAX as usize) as u32;
        let mut ov = overlapped(&self.event);
        // SAFETY: `out` and `ov` stay alive until `finish` below, on every path that started I/O.
        let ok = unsafe {
            ReadFile(
                self.pipe.raw(),
                out.as_mut_ptr(),
                len,
                ptr::null_mut(),
                &mut ov,
            )
        };
        if ok == 0 {
            // SAFETY: only reads this thread's error, just set.
            let code = unsafe { GetLastError() };
            if code != ERROR_IO_PENDING {
                return read_end(code);
            }
        }
        if !wait_first(&self.event, &self.pipe.closed, INFINITE) {
            self.pipe.cancel(&ov);
        }
        match self.pipe.finish(&ov) {
            Ok(n) => Ok(n as usize),
            Err(code) => read_end(code),
        }
    }
}

/// A closed pipe, or a read cancelled because the writer went, is the end of the stream.
fn read_end(code: u32) -> io::Result<usize> {
    match code {
        ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA | ERROR_OPERATION_ABORTED => {
            Ok(0)
        }
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

struct Writer {
    pipe: Arc<Pipe>,
    event: Event,
    id: u64,
    peers: Arc<Peers>,
}

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let len = data.len().min(u32::MAX as usize) as u32;
        let mut ov = overlapped(&self.event);
        // SAFETY: `data` and `ov` stay alive until `finish` below, on every path that started I/O.
        let ok = unsafe {
            WriteFile(
                self.pipe.raw(),
                data.as_ptr(),
                len,
                ptr::null_mut(),
                &mut ov,
            )
        };
        if ok == 0 {
            // SAFETY: only reads this thread's error, just set.
            let code = unsafe { GetLastError() };
            if code != ERROR_IO_PENDING {
                return Err(write_error(code));
            }
        }
        // SAFETY: the event is alive.
        let waited = unsafe { WaitForSingleObject(self.event.raw(), WRITE_TIMEOUT_MS) };
        if waited == WAIT_TIMEOUT {
            self.pipe.cancel(&ov);
        }
        match self.pipe.finish(&ov) {
            Ok(n) => Ok(n as usize),
            Err(ERROR_OPERATION_ABORTED) => Err(io::ErrorKind::TimedOut.into()),
            Err(code) => Err(write_error(code)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_error(code: u32) -> io::Error {
    match code {
        ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED | ERROR_NO_DATA => {
            io::ErrorKind::BrokenPipe.into()
        }
        code => io::Error::from_raw_os_error(code as i32),
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.pipe.closed.set();
        self.peers.images().remove(&self.id);
    }
}

/// Stops the accept thread when the `Listener` drops, which frees the name once no connection
/// holds an instance.
struct Server {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Accept {
    path: Vec<u16>,
    sddl: Vec<u16>,
    tx: Sender<Conn>,
    stop: Arc<Event>,
    peers: Arc<Peers>,
}

impl Accept {
    fn run(self, mut instance: OwnedHandle) {
        let Ok(event) = Event::new() else { return };
        while self.wait_for_client(&instance, &event) {
            // The next instance exists before this one is handed on, so the name is never free
            // for another process to take.
            let Some(next) = self.next_instance() else {
                return;
            };
            let connected = mem::replace(&mut instance, next);
            let mut pid = 0;
            // SAFETY: a server end with a client connected, and a valid out-pointer.
            let ok = unsafe { GetNamedPipeClientProcessId(connected.as_raw_handle(), &mut pid) };
            let peer = if ok != 0 { Ok(pid) } else { Err(last_error()) };
            // With the queue full, or nobody listening, the client is dropped.
            if let Ok(conn) = self.peers.conn(connected, peer) {
                let _ = self.tx.try_send(conn);
            }
        }
    }

    /// Waits for a client on this instance; `false` when asked to stop.
    fn wait_for_client(&self, instance: &OwnedHandle, event: &Event) -> bool {
        let raw = instance.as_raw_handle();
        let mut ov = overlapped(event);
        // SAFETY: `ov` stays alive until the operation has finished, on every path below.
        if unsafe { ConnectNamedPipe(raw, &mut ov) } == 0 {
            // SAFETY: only reads this thread's error, just set.
            match unsafe { GetLastError() } {
                ERROR_PIPE_CONNECTED | ERROR_NO_DATA => return true,
                ERROR_IO_PENDING => {}
                _ => return false,
            }
        }
        let client = wait_first(event, &self.stop, INFINITE);
        if !client {
            // SAFETY: names this operation of this handle; a finished one is a harmless failure.
            unsafe { CancelIoEx(raw, &ov) };
        }
        let mut n = 0;
        // SAFETY: wait = true returns only when the kernel is done with `ov`.
        let done = unsafe { GetOverlappedResult(raw, &ov, &mut n, 1) };
        client && done != 0
    }

    /// A new instance, retrying while Windows refuses; `None` when asked to stop.
    fn next_instance(&self) -> Option<OwnedHandle> {
        loop {
            if let Ok(next) = create_instance(&self.path, &self.sddl, false) {
                return Some(next);
            }
            // SAFETY: the event is alive.
            if unsafe { WaitForSingleObject(self.stop.raw(), RETRY_MS) } == WAIT_OBJECT_0 {
                return None;
            }
        }
    }
}
