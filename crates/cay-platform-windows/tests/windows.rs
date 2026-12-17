//! `WinWindows` on the real OS. Nothing here moves, closes or takes focus from another window: the
//! tests that run by default use a hidden window they create and only read. The ignored one takes
//! the foreground for its own window, so it runs by hand:
//! `cargo test -p cay-platform-windows --test windows -- --ignored`.

#![cfg(windows)]

use std::ptr;
use std::time::{Duration, Instant};

use cay_platform::{PlatformError, Receiver, Rect, WindowEvent, WindowId, Windows};
use cay_platform_windows::WinWindows;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GWL_STYLE, HWND_TOP, PM_REMOVE, PeekMessageW,
    SW_MINIMIZE, SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SetWindowLongW,
    SetWindowPos, ShowWindow, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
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
fn a_window_asked_to_close_goes_once_its_thread_reads_the_message() {
    let w = WinWindows::new().unwrap();
    let own = Own::new("Cay close test");
    w.close(own.id()).unwrap();
    assert!(w.title(own.id()).is_ok());
    // SAFETY: `msg` is a local written before use; only this thread's own window gets messages here.
    unsafe {
        let mut msg = std::mem::zeroed();
        while PeekMessageW(&mut msg, own.0, 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&msg);
        }
    }
    assert_eq!(w.close(own.id()), Err(PlatformError::NotFound));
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

/// A window a person could resize, on a thread that answers its messages until `stop` is sent.
fn resizable() -> (WindowId, std::sync::mpsc::Sender<()>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (stop, stopped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let own = Own::new("Cay place test");
        // SAFETY: `own` is a live window of this thread, and `msg` is a local written before use.
        unsafe {
            let style = WS_OVERLAPPEDWINDOW as i32;
            SetWindowLongW(own.0, GWL_STYLE, style);
            ShowWindow(own.0, SW_SHOWNOACTIVATE);
            tx.send(own.id()).unwrap();
            while stopped.try_recv() != Ok(()) {
                let mut msg = std::mem::zeroed();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    (rx.recv().unwrap(), stop)
}

#[test]
#[ignore = "shows its own window on every screen in turn"]
fn its_own_window_goes_to_either_half_of_every_screen_and_back() {
    cay_platform_windows::set_dpi_aware();
    let w = WinWindows::new().unwrap();
    let front = w.foreground();
    let (id, stop) = resizable();
    let before = w.placement(id).unwrap();
    let monitors = w.monitors().unwrap();
    assert_eq!(monitors.iter().filter(|m| m.primary).count(), 1);
    for m in &monitors {
        let half = m.work.w / 2;
        for x in [m.work.x, m.work.x + half] {
            let to = Rect {
                x,
                w: half,
                ..m.work
            };
            w.place(id, to).unwrap();
            let list = w.list().unwrap();
            let at = list.iter().find(|i| i.window == id).expect("listed").rect;
            let off = [at.x - to.x, at.y - to.y, at.w - to.w, at.h - to.h];
            assert!(off.iter().all(|d| d.abs() <= 2), "{at:?}, not {to:?}");
        }
    }
    w.put_back(id, &before).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while w.placement(id).unwrap() != before {
        assert!(Instant::now() < end, "it did not go back");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(w.foreground(), front);
    stop.send(()).unwrap();
}
