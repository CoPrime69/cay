//! `Processes::launch`: a bound child starts suspended, joins a fresh kill-on-close job, then
//! resumes, so it never runs a single instruction outside the job.

use std::ffi::{OsStr, OsString, c_void};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::{iter, mem, ptr};

use cay_platform::{ChildHandle, LaunchSpec, PipeHandle, PlatformError, ProcPriority, Result};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, CREATE_BREAKAWAY_FROM_JOB,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetCurrentProcess, IDLE_PRIORITY_CLASS, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, NORMAL_PRIORITY_CLASS, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW,
    TerminateProcess, UpdateProcThreadAttribute,
};

use crate::error::{INVALID, last_error};

/// What a `ChildHandle` owns. Fields drop in order: closing the job, whose only handle this is,
/// ends every process in it; the process handle, closed after, keeps the pid from being reused
/// while the `ChildHandle` lives.
struct Child {
    _job: Option<OwnedHandle>,
    _process: OwnedHandle,
}

pub(super) fn launch(spec: &LaunchSpec) -> Result<ChildHandle> {
    if is_batch_file(spec.exe.as_os_str()) {
        return Err(PlatformError::Unsupported);
    }
    let app = wide(spec.exe.as_os_str())?;
    let mut cmdline = command_line(spec.exe.as_os_str(), &spec.args)?;
    let env = if spec.env.is_empty() {
        None
    } else {
        Some(env_block(std::env::vars_os(), &spec.env)?)
    };
    let cwd = spec.cwd.as_ref().map(|p| wide(p.as_os_str())).transpose()?;
    // The job exists before the child, so no failure below leaves a child outside it.
    let job = (!spec.unbound).then(kill_on_close_job).transpose()?;
    let stdin = spec.stdin.map(inheritable_copy).transpose()?;
    let stdout = spec.stdout.map(inheritable_copy).transpose()?;

    let mut flags = CREATE_UNICODE_ENVIRONMENT
        | priority_class(spec.priority)
        | if spec.detached {
            DETACHED_PROCESS
        } else {
            CREATE_NO_WINDOW
        };
    if job.is_some() {
        flags |= CREATE_SUSPENDED;
    }
    // SAFETY: all zeros is a valid STARTUPINFOEXW: null pointers and handles, zero sizes.
    let mut si: STARTUPINFOEXW = unsafe { mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOW>() as u32;
    // Inheriting is all or nothing unless a handle list names what passes. With no pipe nothing is
    // inherited; with one, the list names only the pipes, so no other inheritable handle Cay holds
    // reaches the child. Any of its standard handles not given is then a null handle.
    let raw = |h: &Option<OwnedHandle>| h.as_ref().map(|h| h.as_raw_handle());
    let handles: Vec<HANDLE> = [raw(&stdin), raw(&stdout)].into_iter().flatten().collect();
    let _list;
    let inherit = if handles.is_empty() {
        0
    } else {
        let list = HandleList::new(&handles)?;
        si.lpAttributeList = list.ptr;
        _list = list;
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = raw(&stdin).unwrap_or(ptr::null_mut());
        si.StartupInfo.hStdOutput = raw(&stdout).unwrap_or(ptr::null_mut());
        flags |= EXTENDED_STARTUPINFO_PRESENT;
        1
    };

    // SAFETY: `pi` is plain data, so all zeros is valid.
    let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    let mut create = |flags| {
        // SAFETY: `app`, `cwd` and `env` are terminated buffers that outlive the call, and
        // `cmdline` is a mutable terminated buffer as CreateProcessW requires. `si` is a
        // STARTUPINFOW, or a STARTUPINFOEXW when its `cb` and EXTENDED_STARTUPINFO_PRESENT say
        // so, in which case its attribute list is initialised and the handle array it points to
        // (`handles`) is alive.
        unsafe {
            CreateProcessW(
                app.as_ptr(),
                cmdline.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                inherit,
                flags,
                env.as_ref()
                    .map_or(ptr::null(), |e| e.as_ptr().cast::<c_void>()),
                cwd.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                (&raw const si).cast::<STARTUPINFOW>(),
                &mut pi,
            )
        }
    };
    let ok = if spec.unbound {
        // An unbound child must outlive Cay, so it also leaves any job Cay itself runs in. A job
        // that forbids breakaway refuses that with ERROR_ACCESS_DENIED; the child then starts
        // in it, which still outlives Cay, since Cay never holds that job's handle.
        let ok = create(flags | CREATE_BREAKAWAY_FROM_JOB);
        // SAFETY: GetLastError only reads this thread's error, just set by CreateProcessW.
        if ok == 0 && unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
            create(flags)
        } else {
            ok
        }
    } else {
        create(flags)
    };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: on success CreateProcessW returns two new handles that nothing else owns.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    if let Some(job) = &job {
        // SAFETY: both handles are open; the child is suspended and has run no code.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle()) } == 0 {
            let e = last_error();
            // SAFETY: `process` is open. The child never ran, so ending it loses nothing.
            unsafe { TerminateProcess(process.as_raw_handle(), 1) };
            return Err(e);
        }
        // SAFETY: `thread` is the child's open primary thread.
        if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
            // Returning drops the job, which ends the still-suspended child.
            return Err(last_error());
        }
    }
    Ok(ChildHandle::new(
        pi.dwProcessId,
        Child {
            _job: job,
            _process: process,
        },
    ))
}

/// A new unnamed job that ends its processes when its last handle closes. Breakaway is not
/// allowed, so a child's own children stay in it.
fn kill_on_close_job() -> Result<OwnedHandle> {
    // SAFETY: null attributes and name ask for an unnamed, non-inheritable job.
    let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if raw.is_null() {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: plain data, so all zeros is valid (no limits).
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `info` is the struct this information class reads, and the length says so.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    Ok(job)
}

/// An inheritable copy of a pipe end the caller gave, closed after the launch; the original keeps
/// whatever inheritance it had. Another launch never picks the copy up (it inherits only its own
/// list), but a `std::process::Command` spawned elsewhere in Cay at that moment would, since it
/// inherits every inheritable handle; Cay starts children only through `launch`.
fn inheritable_copy(h: PipeHandle) -> Result<OwnedHandle> {
    let mut dup = ptr::null_mut();
    // SAFETY: DuplicateHandle only reads the handle value (one that is not open in Cay fails the
    // call; which handle it names is the caller's contract), and `dup` receives the new handle.
    // GetCurrentProcess is a pseudo-handle that needs no closing.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            h.0 as usize as HANDLE,
            GetCurrentProcess(),
            &mut dup,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if ok == 0 {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(dup) })
}

/// A PROC_THREAD_ATTRIBUTE_LIST with one attribute: the handles a child may inherit. The list
/// points at `handles` rather than copying them, so the lifetime keeps them alive as long.
struct HandleList<'a> {
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    // Pointer-aligned storage behind `ptr`; never touched after `new`.
    _buf: Vec<usize>,
    _handles: PhantomData<&'a [HANDLE]>,
}

impl<'a> HandleList<'a> {
    fn new(handles: &'a [HANDLE]) -> Result<Self> {
        let mut size = 0;
        // SAFETY: a null list only asks for the size one attribute needs; that call reports
        // ERROR_INSUFFICIENT_BUFFER, which is expected.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
        let mut buf = vec![0usize; size.div_ceil(size_of::<usize>())];
        let ptr: LPPROC_THREAD_ATTRIBUTE_LIST = buf.as_mut_ptr().cast();
        // SAFETY: `buf` holds at least `size` pointer-aligned bytes.
        if unsafe { InitializeProcThreadAttributeList(ptr, 1, 0, &mut size) } == 0 {
            return Err(last_error());
        }
        // From here on, dropping `list` deletes the initialised list.
        let list = Self {
            ptr,
            _buf: buf,
            _handles: PhantomData,
        };
        // SAFETY: the list is initialised with room for one attribute, and `handles` outlives it.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(handles),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(list)
    }
}

impl Drop for HandleList<'_> {
    fn drop(&mut self) {
        // SAFETY: `ptr` was initialised in `new` and is deleted only here.
        unsafe { DeleteProcThreadAttributeList(self.ptr) };
    }
}

pub(super) fn priority_class(p: ProcPriority) -> u32 {
    match p {
        ProcPriority::Idle => IDLE_PRIORITY_CLASS,
        ProcPriority::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
        ProcPriority::Normal => NORMAL_PRIORITY_CLASS,
        ProcPriority::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
    }
}

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const EQUALS: u16 = b'=' as u16;

/// Whether `exe` names a `.bat` or `.cmd` file, which CreateProcessW hands to cmd.exe; cmd.exe
/// reparses the command line by its own rules, so `command_line`'s quoting would not hold.
/// Windows drops trailing dots and spaces from a file name, so they are ignored here too.
fn is_batch_file(exe: &OsStr) -> bool {
    let name = exe.to_string_lossy();
    let name = name.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    name.ends_with(".bat") || name.ends_with(".cmd")
}

/// `s` as a NUL-terminated wide string; refuses an interior NUL.
pub(crate) fn wide(s: &OsStr) -> Result<Vec<u16>> {
    let mut w: Vec<u16> = s.encode_wide().collect();
    if w.contains(&0) {
        return Err(INVALID);
    }
    w.push(0);
    Ok(w)
}

/// The NUL-terminated command line for `exe` and `args`, quoted so that the C runtime's and
/// `CommandLineToArgvW`'s parsing gives the child exactly `args`.
fn command_line(exe: &OsStr, args: &[OsString]) -> Result<Vec<u16>> {
    // argv[0] is read up to the closing quote with no escapes; a path cannot contain `"`.
    let exe: Vec<u16> = exe.encode_wide().collect();
    if exe.contains(&QUOTE) || exe.contains(&0) {
        return Err(INVALID);
    }
    let mut cmd = vec![QUOTE];
    cmd.extend(exe);
    cmd.push(QUOTE);
    for arg in args {
        cmd.push(u16::from(b' '));
        append_arg(&mut cmd, arg)?;
    }
    cmd.push(0);
    Ok(cmd)
}

/// Appends one argument: quoted when empty or holding a space or tab; backslashes doubled only
/// where they precede a quote, and each quote escaped.
fn append_arg(cmd: &mut Vec<u16>, arg: &OsStr) -> Result<()> {
    let arg: Vec<u16> = arg.encode_wide().collect();
    if arg.contains(&0) {
        return Err(INVALID);
    }
    let quote = arg.is_empty()
        || arg
            .iter()
            .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t'));
    if quote {
        cmd.push(QUOTE);
    }
    let mut backslashes = 0;
    for c in arg {
        if c == BACKSLASH {
            backslashes += 1;
        } else {
            if c == QUOTE {
                cmd.extend(iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        cmd.push(c);
    }
    if quote {
        cmd.extend(iter::repeat_n(BACKSLASH, backslashes));
        cmd.push(QUOTE);
    }
    Ok(())
}

/// The child's environment block: `inherited` with `overrides` applied, names compared without
/// ASCII case as Windows does, sorted by name and double-NUL-terminated. Refuses an empty name, a
/// name holding `=`, and a NUL anywhere.
fn env_block(
    inherited: impl Iterator<Item = (OsString, OsString)>,
    overrides: &[(OsString, OsString)],
) -> Result<Vec<u16>> {
    let mut vars: Vec<(Vec<u16>, Vec<u16>)> = inherited
        .map(|(k, v)| (k.encode_wide().collect(), v.encode_wide().collect()))
        .collect();
    for (k, v) in overrides {
        let k: Vec<u16> = k.encode_wide().collect();
        let v: Vec<u16> = v.encode_wide().collect();
        if k.is_empty() || k.contains(&EQUALS) || k.contains(&0) || v.contains(&0) {
            return Err(INVALID);
        }
        vars.retain(|(old, _)| upper(old) != upper(&k));
        vars.push((k, v));
    }
    vars.sort_by_cached_key(|(k, _)| upper(k));
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k);
        block.push(EQUALS);
        block.extend(v);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn upper(s: &[u16]) -> Vec<u16> {
    s.iter()
        .map(|&c| match u8::try_from(c) {
            Ok(b) => u16::from(b.to_ascii_uppercase()),
            Err(_) => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(args: &[&str]) -> String {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let w = command_line(OsStr::new(r"C:\a b\x.exe"), &args).unwrap();
        String::from_utf16(&w[..w.len() - 1]).unwrap()
    }

    #[test]
    fn the_exe_is_quoted_and_plain_args_are_not() {
        assert_eq!(line(&["-m", "x.gguf"]), r#""C:\a b\x.exe" -m x.gguf"#);
    }

    #[test]
    fn spaces_tabs_and_empty_args_are_quoted() {
        assert_eq!(
            line(&["a b", "", "t\tu"]),
            "\"C:\\a b\\x.exe\" \"a b\" \"\" \"t\tu\""
        );
    }

    #[test]
    fn backslashes_double_only_before_a_quote() {
        assert_eq!(line(&[r"C:\dir\"]), r#""C:\a b\x.exe" C:\dir\"#);
        assert_eq!(line(&[r"C:\my dir\"]), r#""C:\a b\x.exe" "C:\my dir\\""#);
        assert_eq!(line(&[r#"a\"b"#]), r#""C:\a b\x.exe" a\\\"b"#);
        assert_eq!(line(&[r#"say "hi""#]), r#""C:\a b\x.exe" "say \"hi\"""#);
    }

    #[test]
    fn nuls_and_quotes_in_the_exe_are_refused() {
        assert_eq!(command_line(OsStr::new("a\"b.exe"), &[]), Err(INVALID));
        assert_eq!(
            command_line(OsStr::new("x.exe"), &["a\0".into()]),
            Err(INVALID)
        );
    }

    fn block(inherited: &[(&str, &str)], overrides: &[(&str, &str)]) -> Result<String> {
        let pairs = |p: &[(&str, &str)]| -> Vec<(OsString, OsString)> {
            p.iter().map(|(k, v)| (k.into(), v.into())).collect()
        };
        let b = env_block(pairs(inherited).into_iter(), &pairs(overrides))?;
        Ok(String::from_utf16(&b).unwrap())
    }

    #[test]
    fn overrides_replace_inherited_names_without_case_and_sort() {
        assert_eq!(
            block(
                &[("Path", "p"), ("TEMP", "t")],
                &[("temp", "x"), ("A", "1")]
            )
            .unwrap(),
            "A=1\0Path=p\0temp=x\0\0"
        );
    }

    #[test]
    fn an_empty_environment_is_two_nuls() {
        assert_eq!(env_block(iter::empty(), &[]).unwrap(), [0, 0]);
    }

    #[test]
    fn bad_names_and_values_are_refused() {
        for bad in [("", "v"), ("A=B", "v"), ("A\0", "v"), ("A", "v\0")] {
            assert_eq!(block(&[], &[bad]), Err(INVALID), "{bad:?}");
        }
    }
}
