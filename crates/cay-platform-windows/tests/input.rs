//! `WinInput` on the real OS. The tests that run by default send no input. The ignored one sends
//! real keys and a click, only into a window it creates, and only while it has checked that window
//! holds the foreground; if Windows refuses it the foreground, it fails having sent nothing:
//! `cargo test -p cay-platform-windows --test input -- --ignored --nocapture`.

#![cfg(windows)]

use std::cell::RefCell;
use std::ptr;
use std::time::{Duration, Instant};

use cay_platform::{Button, HeldLocks, Input, Key, Lock, Mods, PlatformError, Point};
use cay_platform_windows::WinInput;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW, SetForegroundWindow, ShowWindow,
    TranslateMessage, WM_CHAR, WM_KEYDOWN, WM_LBUTTONUP, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP,
    WindowFromPoint,
};

fn no_input_lock() -> HeldLocks {
    HeldLocks::scheduler_grant(vec![Lock::Console])
}

#[test]
fn without_the_input_lock_the_real_backend_refuses_before_sending() {
    let input = WinInput::new();
    let locks = no_input_lock();
    assert_eq!(
        input.type_text(&locks, "x", &mut || Ok(())),
        Err(PlatformError::NoLock)
    );
    assert_eq!(
        input.key(&locks, Key::Enter, Mods::default()),
        Err(PlatformError::NoLock)
    );
    assert_eq!(
        input.click(&locks, Point { x: 0, y: 0 }, Button::Left),
        Err(PlatformError::NoLock)
    );
}

#[test]
fn the_real_clock_gives_a_sane_age() {
    let input = WinInput::new();
    let first = input.last_input_age();
    assert!(first < Duration::from_secs(49 * 24 * 3600), "{first:?}");
}

#[test]
fn release_all_with_nothing_held_returns_at_once() {
    let start = Instant::now();
    WinInput::new().release_all();
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn debug_output_shows_nothing_typed() {
    assert!(!format!("{:?}", WinInput::new()).contains("Unit("));
}

// --- real input into this test's own window ---

thread_local! {
    static SEEN: RefCell<Seen> = const { RefCell::new(Seen { chars: Vec::new(), keys: Vec::new(), clicks: 0 }) };
}

struct Seen {
    chars: Vec<u16>,
    keys: Vec<u16>,
    clicks: u32,
}

unsafe extern "system" fn record(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    SEEN.with_borrow_mut(|s| match msg {
        WM_CHAR => s.chars.push(wp as u16),
        WM_KEYDOWN => s.keys.push(wp as u16),
        WM_LBUTTONUP => s.clicks += 1,
        _ => {}
    });
    // SAFETY: passes on this window procedure's own arguments.
    unsafe { DefWindowProcW(w, msg, wp, lp) }
}

fn pump(for_: Duration) {
    let end = Instant::now() + for_;
    while Instant::now() < end {
        // SAFETY: `msg` outlives each call, and PeekMessageW fills it before it is read.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "takes the foreground and sends real keys and a click into its own window"]
fn real_input_reaches_this_tests_own_window() {
    let class: Vec<u16> = "CayInputTest\0".encode_utf16().collect();
    // SAFETY: the class name outlives both calls, and the window is destroyed on this thread.
    let window = unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(record);
        wc.hInstance = instance;
        wc.lpszClassName = class.as_ptr();
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOPMOST,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            100,
            100,
            200,
            200,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    assert!(!window.is_null());
    // SAFETY: `window` is the live window just created.
    unsafe {
        ShowWindow(window, SW_SHOW);
        SetForegroundWindow(window);
    }
    pump(Duration::from_millis(200));
    // SAFETY: GetForegroundWindow only reads.
    let ours = || unsafe { GetForegroundWindow() } == window;
    assert!(ours(), "Windows refused the foreground; nothing was sent");

    let input = WinInput::new();
    let locks = HeldLocks::scheduler_grant(vec![Lock::Input]);
    let text = "Cay typed 40 characters é 😀 and then some";
    let (mut slowest, mut start) = (Duration::ZERO, Instant::now());
    let r = input.type_text(&locks, text, &mut || {
        slowest = slowest.max(start.elapsed());
        pump(Duration::from_millis(5));
        let still = ours();
        start = Instant::now();
        if still {
            Ok(())
        } else {
            Err(PlatformError::Cancelled)
        }
    });
    assert_eq!(r, Ok(()), "lost the foreground, so typing stopped");
    pump(Duration::from_millis(100));
    println!("slowest batch of typing: {slowest:?}");
    assert!(slowest <= Duration::from_millis(40), "{slowest:?}");
    let want: Vec<u16> = text.encode_utf16().collect();
    SEEN.with_borrow(|s| assert_eq!(s.chars, want));

    assert!(ours());
    input
        .key(
            &locks,
            Key::F(24),
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        )
        .unwrap();
    pump(Duration::from_millis(100));
    // VK_CONTROL then VK_F24.
    SEEN.with_borrow(|s| assert!(s.keys.ends_with(&[0x11, 0x87]), "{:?}", s.keys));

    let p = POINT { x: 200, y: 200 };
    // SAFETY: WindowFromPoint only reads.
    let hit = unsafe { WindowFromPoint(p) };
    assert!(ours() && hit == window, "the click would miss this window");
    input
        .click(&locks, Point { x: p.x, y: p.y }, Button::Left)
        .unwrap();
    pump(Duration::from_millis(100));
    SEEN.with_borrow(|s| assert_eq!(s.clicks, 1));

    // SAFETY: `window` belongs to this thread.
    unsafe { DestroyWindow(window) };
}
