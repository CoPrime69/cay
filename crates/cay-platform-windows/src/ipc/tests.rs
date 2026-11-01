//! The pipe on the real OS. A test's token is cut down rather than a second user created: with its
//! user SID disabled or its integrity lowered, the kernel itself runs the DACL and label checks.

use std::fs::File;
use std::sync::atomic::AtomicU32;
use std::time::{Duration, Instant};

use cay_platform::{read_frame, write_frame};
use windows_sys::Win32::Foundation::{ERROR_CANT_OPEN_ANONYMOUS, FALSE};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, DuplicateTokenEx,
    ImpersonateLoggedOnUser, RevertToSelf, SID_AND_ATTRIBUTES, SecurityImpersonation,
    SetTokenInformation, TOKEN_ACCESS_MASK, TOKEN_ALL_ACCESS, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY as QUERY, TokenImpersonation, TokenIntegrityLevel, WinLowLabelSid,
};
use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

use super::*;

/// A name no other test or run uses.
fn name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "cay-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn accept(l: &Listener) -> Conn {
    l.incoming.recv_timeout(Duration::from_secs(5)).unwrap()
}

fn pair(ipc: &WinIpc) -> (Listener, Conn, Conn) {
    let n = name();
    let l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let client = ipc.connect(&n).unwrap();
    let server = accept(&l);
    (l, client, server)
}

#[test]
fn frames_cross_both_ways_and_the_read_ends_when_the_peer_goes() {
    let ipc = WinIpc::default();
    let (_l, mut client, mut server) = pair(&ipc);
    write_frame(&mut client.writer, b"hello").unwrap();
    assert_eq!(
        read_frame(&mut server.reader).unwrap().unwrap(),
        b"hello".to_vec()
    );
    write_frame(&mut server.writer, b"ok").unwrap();
    assert_eq!(
        read_frame(&mut client.reader).unwrap().unwrap(),
        b"ok".to_vec()
    );
    drop(client);
    assert_eq!(read_frame(&mut server.reader), Ok(None));
    assert_eq!(
        write_frame(&mut server.writer, b"x"),
        Err(cay_platform::FrameError::Io(io::ErrorKind::BrokenPipe))
    );
}

/// On a synchronous handle the write would wait for the blocked read: this test would hang.
#[test]
fn a_write_goes_through_while_a_read_on_the_same_connection_is_blocked() {
    let ipc = WinIpc::default();
    let (_l, client, mut server) = pair(&ipc);
    let Conn {
        mut reader,
        mut writer,
        ..
    } = client;
    let blocked = thread::spawn(move || read_frame(&mut reader));
    thread::sleep(Duration::from_millis(50));
    write_frame(&mut writer, b"while reading").unwrap();
    assert_eq!(
        read_frame(&mut server.reader).unwrap().unwrap(),
        b"while reading".to_vec()
    );
    write_frame(&mut server.writer, b"done").unwrap();
    assert_eq!(blocked.join().unwrap().unwrap().unwrap(), b"done".to_vec());
}

#[test]
fn dropping_the_writer_ends_a_blocked_read() {
    let ipc = WinIpc::default();
    let (_l, client, _server) = pair(&ipc);
    let Conn {
        mut reader, writer, ..
    } = client;
    let blocked = thread::spawn(move || read_frame(&mut reader));
    thread::sleep(Duration::from_millis(50));
    drop(writer);
    assert_eq!(blocked.join().unwrap(), Ok(None));
}

#[test]
fn a_peer_that_stops_reading_cannot_stall_a_writer_for_long() {
    let ipc = WinIpc::default();
    let (_l, mut client, _server) = pair(&ipc);
    let big = vec![1u8; MAX_FRAME];
    let start = Instant::now();
    let err = (0..64).find_map(|_| write_frame(&mut client.writer, &big).err());
    assert_eq!(
        err,
        Some(cay_platform::FrameError::Io(io::ErrorKind::TimedOut))
    );
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_name_is_busy_until_its_listener_and_connections_go_and_several_clients_connect() {
    let ipc = WinIpc::default();
    let n = name();
    let l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    assert_eq!(
        ipc.listen(&n, Acl::CurrentUser).map(|_| ()).unwrap_err(),
        PlatformError::Busy
    );
    let a = ipc.connect(&n).unwrap();
    let a_server = accept(&l);
    let b = ipc.connect(&n).unwrap();
    let b_server = accept(&l);
    assert_ne!(a_server.id, b_server.id);
    drop((a, b, a_server, b_server));
    drop(l);
    assert_eq!(
        ipc.connect(&n).map(|_| ()).unwrap_err(),
        PlatformError::NotFound
    );
    ipc.listen(&n, Acl::CurrentUser).unwrap();
}

#[test]
fn client_image_is_the_process_at_the_other_end_until_the_connection_goes() {
    let ipc = WinIpc::default();
    let (_l, client, server) = pair(&ipc);
    let me = std::env::current_exe().unwrap();
    assert_eq!(ipc.client_image(&server), Ok(me.clone()));
    assert_eq!(ipc.client_image(&client), Ok(me));
    let stale = Conn {
        id: server.id,
        reader: Box::new(io::empty()),
        writer: Box::new(io::sink()),
    };
    drop(server);
    assert_eq!(ipc.client_image(&stale), Err(PlatformError::NotFound));
}

#[test]
fn only_plain_names_are_accepted() {
    let ipc = WinIpc::default();
    let long = "x".repeat(LONGEST_NAME + 1);
    for bad in ["", "a\\b", "a/b", "a b", "..\\x", "a\0b", "é", &long] {
        assert_eq!(pipe_path(bad).unwrap_err(), INVALID, "{bad:?}");
        assert_eq!(ipc.connect(bad).map(|_| ()).unwrap_err(), INVALID);
        assert_eq!(
            ipc.listen(bad, Acl::CurrentUser).map(|_| ()).unwrap_err(),
            INVALID
        );
    }
}

#[test]
fn the_descriptor_is_owned_by_and_allows_only_the_user_and_is_labelled() {
    let sd = security_descriptor("S-1-5-21-1");
    assert_eq!(sd, "O:S-1-5-21-1D:P(A;;GA;;;S-1-5-21-1)S:(ML;;NWNRNX;;;ME)");
    assert_ne!(PIPE_MODE & PIPE_REJECT_REMOTE_CLIENTS, 0);
    assert_ne!(PIPE_MODE & PIPE_TYPE_MESSAGE, 0);
}

#[test]
fn a_created_pipe_shows_the_owner_and_label_connect_expects() {
    let ipc = WinIpc::default();
    let n = name();
    let _l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let h = open_client(&pipe_path(&n).unwrap(), GENERIC_READ).unwrap();
    let sddl = owner_and_label(h.as_raw_handle()).unwrap();
    assert!(is_listeners(&sddl, &user_sid().unwrap()), "{sddl}");
    for other in [
        "O:S-1-5-18S:(ML;;NWNRNX;;;ME)",
        "O:S-1-1S:(ML;;NW;;;LW)",
        "O:S-1-1",
        "O:S-1-1S:(ML;;NW;;;LW)(ML;;NWNRNX;;;ME)",
    ] {
        assert!(!is_listeners(other, "S-1-1"), "{other}");
    }
    assert!(is_listeners("O:S-1-1S:AI(ML;;NWNRNX;;;ME)", "S-1-1"));
}

/// SDDL writes the built-in Administrator as `LA`; a user on that account must still match their pipe.
#[test]
fn the_owner_reads_as_its_sid_even_where_sddl_has_an_alias() {
    let sid = user_sid().unwrap();
    let admin = format!("{}-500", sid.rsplit_once('-').unwrap().0);
    let text = wide(&format!("O:{admin}S:{LABEL}"));
    let mut sd = ptr::null_mut();
    // SAFETY: `text` is NUL-terminated, `sd` is a valid out-pointer and the size is optional.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0);
    let got = describe(sd).unwrap();
    // SAFETY: frees the block the conversion allocated, once, after its last use.
    unsafe { LocalFree(sd) };
    assert!(is_listeners(&got, &admin), "{got}");
}

/// What `connect` compares: an object someone else owns does not read as the user's.
#[test]
fn a_system_file_does_not_read_as_owned_by_the_user() {
    let f = File::open(r"C:\Windows\System32\kernel32.dll").unwrap();
    assert!(
        !owner_and_label(f.as_raw_handle())
            .unwrap()
            .starts_with(&format!("O:{}", user_sid().unwrap()))
    );
}

/// Runs `f` on a thread impersonating the current user's token after `change`, reverting after.
fn as_token(change: impl FnOnce(HANDLE) -> HANDLE + Send, f: impl FnOnce() + Send) {
    thread::scope(|s| {
        s.spawn(move || {
            let mut own = ptr::null_mut();
            // SAFETY: the pseudo-handle is valid and `own` is a valid out-pointer.
            let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) };
            assert_ne!(ok, 0);
            // SAFETY: a new handle that nothing else owns.
            let own = unsafe { OwnedHandle::from_raw_handle(own) };
            // SAFETY: the change returns a new token handle we now own.
            let token = unsafe { OwnedHandle::from_raw_handle(change(own.as_raw_handle())) };
            // SAFETY: the token is valid; the impersonation ends with RevertToSelf below.
            assert_ne!(unsafe { ImpersonateLoggedOnUser(token.as_raw_handle()) }, 0);
            f();
            // SAFETY: ends this thread's impersonation.
            assert_ne!(unsafe { RevertToSelf() }, 0);
        });
    });
}

fn current_sid_bytes() -> Vec<u64> {
    let mut token = ptr::null_mut();
    // SAFETY: as in `user_sid`.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), QUERY, &mut token) };
    assert_ne!(ok, 0);
    // SAFETY: a new handle that nothing else owns.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut buf = vec![0u64; 32];
    let mut used = 0;
    // SAFETY: as in `user_sid`.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            256,
            &mut used,
        )
    };
    assert_ne!(ok, 0);
    buf
}

#[test]
fn the_same_token_connects_so_the_refusals_below_mean_something() {
    let ipc = WinIpc::default();
    let n = name();
    let _l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let path = pipe_path(&n).unwrap();
    as_token(
        |own| {
            let mut dup = ptr::null_mut();
            // SAFETY: valid token, out-pointer; flags ask for nothing removed.
            let ok = unsafe {
                CreateRestrictedToken(
                    own,
                    0,
                    0,
                    ptr::null(),
                    0,
                    ptr::null(),
                    0,
                    ptr::null(),
                    &mut dup,
                )
            };
            assert_ne!(ok, 0);
            dup
        },
        || {
            open_client(&path, GENERIC_READ | GENERIC_WRITE).unwrap();
        },
    );
}

/// With the user SID usable only to deny, no entry of the DACL grants anything: this token stands
/// in for another user.
#[test]
fn a_token_without_the_users_sid_is_denied() {
    let ipc = WinIpc::default();
    let n = name();
    let _l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let path = pipe_path(&n).unwrap();
    let buf = current_sid_bytes();
    let buf = &buf;
    as_token(
        move |own| {
            // SAFETY: the buffer starts with a TOKEN_USER, aligned as u64 is.
            let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
            let disable = SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0,
            };
            let mut dup = ptr::null_mut();
            // SAFETY: valid token, one SID that outlives the call, valid out-pointer.
            let ok = unsafe {
                CreateRestrictedToken(
                    own,
                    DISABLE_MAX_PRIVILEGE,
                    1,
                    &disable,
                    0,
                    ptr::null(),
                    0,
                    ptr::null(),
                    &mut dup,
                )
            };
            assert_ne!(ok, 0);
            dup
        },
        || {
            for access in [GENERIC_READ, GENERIC_WRITE, GENERIC_READ | GENERIC_WRITE] {
                assert_eq!(
                    open_client(&path, access).map(|_| ()).unwrap_err(),
                    PlatformError::Denied
                );
            }
        },
    );
}

/// A copy of `own` at low integrity.
fn low_integrity(own: HANDLE) -> HANDLE {
    let mut dup = ptr::null_mut();
    // SAFETY: valid token and out-pointer.
    let ok = unsafe {
        DuplicateTokenEx(
            own,
            TOKEN_ALL_ACCESS as TOKEN_ACCESS_MASK,
            ptr::null(),
            SecurityImpersonation,
            TokenImpersonation,
            &mut dup,
        )
    };
    assert_ne!(ok, 0);
    let mut sid = [0u64; 12];
    let mut size = size_of_val(&sid) as u32;
    // SAFETY: the buffer holds `size` bytes; no domain SID is needed for this one.
    let ok = unsafe {
        CreateWellKnownSid(
            WinLowLabelSid,
            ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        )
    };
    assert_ne!(ok, 0);
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES {
            Sid: sid.as_mut_ptr().cast(),
            Attributes: SE_GROUP_INTEGRITY as u32,
        },
    };
    // SAFETY: the token is ours; `label` and its SID outlive the call.
    let ok = unsafe {
        SetTokenInformation(
            dup,
            TokenIntegrityLevel,
            (&raw const label).cast(),
            size_of::<TOKEN_MANDATORY_LABEL>() as u32,
        )
    };
    assert_ne!(ok, 0);
    dup
}

#[test]
fn a_low_integrity_process_of_the_same_user_cannot_even_read() {
    let ipc = WinIpc::default();
    let n = name();
    let _l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let path = pipe_path(&n).unwrap();
    as_token(low_integrity, || {
        for access in [GENERIC_READ, GENERIC_WRITE] {
            assert_eq!(
                open_client(&path, access).map(|_| ()).unwrap_err(),
                PlatformError::Denied
            );
        }
    });
}

/// A process of the same user at low integrity takes the name first: its pipe has the right owner,
/// but it cannot give it `listen`'s label.
#[test]
fn a_pipe_taken_first_at_low_integrity_is_refused_by_a_client() {
    let ipc = WinIpc::default();
    let n = name();
    let path = pipe_path(&n).unwrap();
    let plain = wide(&format!("O:{0}D:(A;;GA;;;{0})", user_sid().unwrap()));
    let squatter = std::sync::Mutex::new(None);
    as_token(low_integrity, || {
        *squatter.lock().unwrap() = Some(create_instance(&path, &plain, true).unwrap());
    });
    assert_eq!(
        ipc.connect(&n).map(|_| ()).unwrap_err(),
        PlatformError::Denied
    );
    assert_eq!(
        ipc.listen(&n, Acl::CurrentUser).map(|_| ()).unwrap_err(),
        PlatformError::Busy
    );
}

/// Through the SMB redirector the pipe is remote. Where no file server runs this fails anyway.
#[test]
fn the_pipe_refuses_a_path_through_the_network() {
    let ipc = WinIpc::default();
    let n = name();
    let _l = ipc.listen(&n, Acl::CurrentUser).unwrap();
    let path = format!(r"\\127.0.0.1\pipe\{n}-{}", user_sid().unwrap());
    assert!(open_client(&wide(&path), GENERIC_READ | GENERIC_WRITE).is_err());
}

/// A client's connection gives the server nothing to act with: the bridge's `SECURITY_ANONYMOUS`.
#[test]
fn a_server_cannot_impersonate_a_connected_client() {
    let ipc = WinIpc::default();
    let n = name();
    let path = pipe_path(&n).unwrap();
    let sddl = wide(&security_descriptor(&user_sid().unwrap()));
    let server = create_instance(&path, &sddl, true).unwrap();
    let event = Event::new().unwrap();
    let mut ov = overlapped(&event);
    // SAFETY: `ov` outlives the connect, which `pipe.finish` below waits for.
    unsafe { ConnectNamedPipe(server.as_raw_handle(), &mut ov) };
    let mut client = ipc.connect(&n).unwrap();
    let pipe = Pipe {
        handle: server,
        closed: Event::new().unwrap(),
    };
    pipe.finish(&ov).ok();
    write_frame(&mut client.writer, b"x").unwrap();
    let mut reader = Reader {
        pipe: Arc::new(pipe),
        event,
    };
    read_frame(&mut reader).unwrap().unwrap();
    let raw = reader.pipe.raw();
    thread::scope(|s| {
        let raw = raw as usize;
        s.spawn(move || {
            // SAFETY: a server end that has read from its client.
            let impersonated = unsafe { ImpersonateNamedPipeClient(raw as HANDLE) };
            assert_ne!(impersonated, 0);
            let mut token = ptr::null_mut();
            // SAFETY: the pseudo-handle is valid and `token` is a valid out-pointer.
            let opened = unsafe { OpenThreadToken(GetCurrentThread(), QUERY, FALSE, &mut token) };
            // SAFETY: only reads this thread's error, just set.
            let code = unsafe { GetLastError() };
            // SAFETY: ends this thread's impersonation.
            unsafe { RevertToSelf() };
            assert_eq!(opened, 0);
            assert_eq!(code, ERROR_CANT_OPEN_ANONYMOUS);
        });
    });
}

#[test]
fn the_parent_of_this_process_can_be_read() {
    let images = process_info::ancestors(1);
    assert_eq!(images.len(), 1);
    assert!(images[0].is_absolute(), "{:?}", images[0]);
    assert_ne!(images[0], std::env::current_exe().unwrap());
    assert!(process_info::ancestors(0).is_empty());
}
