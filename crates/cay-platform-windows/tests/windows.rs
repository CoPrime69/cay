//! `WinWindows` on the real OS. Nothing here moves, closes or takes focus from another window: the
//! tests that run by default use a hidden window they create and only read. The ignored one takes
//! the foreground for its own window, so it runs by hand:
//! `cargo test -p cay-platform-windows --test windows -- --ignored`.

#![cfg(windows)]

use std::ptr;
use std::time::{Duration, Instant};

use cay_platform::{PlatformError, Receiver, WindowEvent, WindowId, Windows};
use cay_platform_windows::WinWindows;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_TOP, SW_MINIMIZE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SetWindowPos, ShowWindow, WS_EX_TOOLWINDOW, WS_POPUP,
};

/// An unshown window of this test; "STATIC" is a system class, so nothing is registered.
struct Own(HWND);

impl Own {
    fn new(title: &str) -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        // SAFETY: both strings outlive the call; the optional pointers may be null.
        let w = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                50,
                50,
                200,
                100,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        assert!(!w.is_null());
        Self(w)
    }

    fn id(&self) -> WindowId {
        WindowId(self.0 as usize as u64)
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        // SAFETY: this thread created the window and destroys it once.
        unsafe { DestroyWindow(self.0) };
    }
}

#[test]
fn title_reads_this_tests_window_including_non_ascii_and_empty() {
    let w = WinWindows::new().unwrap();
    assert_eq!(
        w.title(Own::new("Cay test é 😀").id()).unwrap(),
        "Cay test é 😀"
    );
    assert_eq!(w.title(Own::new("").id()).unwrap(), "");
}

#[test]
fn a_destroyed_window_is_not_found() {
    let w = WinWindows::new().unwrap();
    let gone = Own::new("gone").id();
    assert_eq!(w.title(gone), Err(PlatformError::NotFound));
    assert_eq!(w.bring_forward(gone), Err(PlatformError::NotFound));
}

#[test]
fn allow_set_foreground_refuses_the_any_process_value() {
    let w = WinWindows::new().unwrap();
    assert!(matches!(
        w.allow_set_foreground(u32::MAX),
        Err(PlatformError::Os(_))
    ));
}

#[test]
fn dropping_ends_the_thread_and_disconnects_the_receivers() {
    let w = WinWindows::new().unwrap();
    let events = w.events();
    let start = Instant::now();
    drop(w);
    assert!(start.elapsed() < Duration::from_secs(1));
    // Events from a focus change just before the drop may still be queued.
    while events.recv().is_ok() {}
}

fn wait_for(events: &Receiver<WindowEvent>, want: WindowEvent) {
    let end = Instant::now() + Duration::from_secs(3);
    while let Ok(e) = events.recv_deadline(end) {
        if e == want {
            return;
        }
    }
    panic!("no {want:?}");
}

#[test]
fn no_window_sits_far_off_every_screen() {
    let w = WinWindows::new().unwrap();
    let far = cay_platform::Point {
        x: -30_000,
        y: -30_000,
    };
    assert_eq!(w.window_at(far), None);
}

#[test]
#[ignore = "takes the foreground for its own window, so it moves focus off whatever the user is in"]
fn its_own_window_gives_focus_and_resize_events() {
    let w = WinWindows::new().unwrap();
    let events = w.events();
    let own = Own::new("Cay focus test");
    // SAFETY: `own` is a live window of this thread.
    unsafe { ShowWindow(own.0, SW_SHOW) };
    w.bring_forward(own.id()).unwrap();
    assert_eq!(w.foreground(), Some(own.id()));
    wait_for(&events, WindowEvent::FocusChanged(own.id()));
    // SAFETY: as above; a resize of this test's own window only.
    unsafe { SetWindowPos(own.0, HWND_TOP, 0, 0, 300, 150, SWP_NOMOVE | SWP_NOACTIVATE) };
    wait_for(&events, WindowEvent::Resized(own.id()));
}

#[test]
#[ignore = "takes the foreground for its own window, so it moves focus off whatever the user is in"]
fn a_minimized_window_of_a_hung_thread_does_not_stall_bring_forward() {
    let w = WinWindows::new().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // This thread makes the window and then never pumps it, as a hung app does.
    std::thread::spawn(move || {
        let own = Own::new("Cay hung test");
        // SAFETY: `own` is a live window of this thread.
        unsafe { ShowWindow(own.0, SW_MINIMIZE) };
        tx.send(own.id()).unwrap();
        std::thread::sleep(Duration::from_secs(5));
    });
    let id = rx.recv().unwrap();
    let start = Instant::now();
    let _ = w.bring_forward(id);
    assert!(start.elapsed() < Duration::from_secs(2));
}
