//! Against a real window this test makes, on its own thread. Nothing here takes focus or sends input.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use cay_platform::{A11y, Element, Integrity, PlatformError, WindowId};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::WinA11y;

static CLICKS: AtomicU32 = AtomicU32::new(0);
const BUDGET: Duration = Duration::from_secs(2);
const PASSWORD_TEXT: &str = "hunter2-not-for-logs";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_COMMAND && ((w >> 16) & 0xFFFF) as u32 == BN_CLICKED {
        CLICKS.fetch_add(1, Ordering::SeqCst);
        return 0;
    }
    // SAFETY: forwards this procedure's own arguments.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A plain window with a button, an edit and a password edit, shown without activating it.
struct OwnWindow {
    hwnd: usize,
    thread: u32,
}

impl OwnWindow {
    fn new() -> Self {
        let (tx, rx) = channel();
        thread::spawn(move || {
            let class = wide("cay-a11y-test");
            // SAFETY: the class name and procedure outlive the window; the handles come back from
            // these calls, and the message loop ends with WM_QUIT. Registering twice just fails.
            unsafe {
                let module = GetModuleHandleW(null());
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: module,
                    lpszClassName: class.as_ptr(),
                    style: 0,
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hIcon: null_mut(),
                    hCursor: null_mut(),
                    hbrBackground: null_mut(),
                    lpszMenuName: null(),
                };
                RegisterClassW(&wc);
                let top = CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    class.as_ptr(),
                    wide("cay a11y test").as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    40,
                    40,
                    420,
                    300,
                    null_mut(),
                    null_mut(),
                    module,
                    null(),
                );
                let child = |kind: &str, text: &str, style: u32, y: i32| {
                    CreateWindowExW(
                        0,
                        wide(kind).as_ptr(),
                        wide(text).as_ptr(),
                        WS_CHILD | WS_VISIBLE | style,
                        10,
                        y,
                        220,
                        28,
                        top,
                        null_mut(),
                        module,
                        null(),
                    )
                };
                child("BUTTON", "Press me", BS_PUSHBUTTON as u32, 10);
                child("EDIT", "plain words", 0, 50);
                child("EDIT", PASSWORD_TEXT, ES_PASSWORD as u32, 90);
                ShowWindow(top, SW_SHOWNOACTIVATE);
                tx.send((top as usize, GetCurrentThreadId())).unwrap();
                let mut msg = std::mem::zeroed::<MSG>();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&msg);
                }
                DestroyWindow(top);
            }
        });
        let (hwnd, thread) = rx.recv().unwrap();
        Self { hwnd, thread }
    }

    fn id(&self) -> WindowId {
        WindowId(self.hwnd as u64)
    }
}

impl Drop for OwnWindow {
    fn drop(&mut self) {
        // SAFETY: posting to a thread id takes no pointers.
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
    }
}

fn find<'a>(all: &'a [Element], role: &str, name: &str) -> Option<&'a Element> {
    all.iter().find(|e| e.role == role && e.name == name)
}

#[test]
fn it_reads_a_window_and_never_a_password() {
    let w = OwnWindow::new();
    let r = WinA11y::new();
    let all = r.tree(w.id(), 12, BUDGET).unwrap();
    let b = find(&all, "button", "Press me").expect("the button");
    assert!(b.enabled && b.rect.w > 0 && b.key != 0);
    let secret = all.iter().find(|e| e.password).expect("the password edit");
    assert!(secret.name.is_empty() && secret.value.is_none());
    let printed = format!("{all:?}");
    assert!(!printed.contains(PASSWORD_TEXT) && !printed.contains("plain words"));
    assert!(!printed.contains("Press me"));
    assert!(
        all.iter()
            .any(|e| e.value.as_deref() == Some("plain words")),
        "an edit's value is read"
    );
    assert!(
        all.iter()
            .all(|e| e.value.as_deref() != Some(PASSWORD_TEXT))
    );
}

#[test]
fn it_invokes_and_sets_by_key_and_refreshes_one_element() {
    let w = OwnWindow::new();
    let r = WinA11y::new();
    let all = r.tree(w.id(), 12, BUDGET).unwrap();
    let before = CLICKS.load(Ordering::SeqCst);
    r.invoke(find(&all, "button", "Press me").unwrap()).unwrap();
    let mut clicked = false;
    for _ in 0..50 {
        clicked = CLICKS.load(Ordering::SeqCst) > before;
        if clicked {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(clicked, "the button saw the press");

    let edit = all
        .iter()
        .find(|e| e.value.as_deref() == Some("plain words"))
        .unwrap();
    r.set_value(edit, "new words").unwrap();
    assert_eq!(r.refresh(edit).unwrap().value.as_deref(), Some("new words"));

    let secret = all.iter().find(|e| e.password).unwrap();
    assert_eq!(r.set_value(secret, "x"), Err(PlatformError::Denied));
    let again = r.refresh(secret).unwrap();
    assert!(again.password && again.value.is_none() && again.name.is_empty());
}

#[test]
fn keys_die_on_the_next_read_of_the_window_and_on_release() {
    let w = OwnWindow::new();
    let r = WinA11y::new();
    let first = r.tree(w.id(), 12, BUDGET).unwrap();
    let button = find(&first, "button", "Press me").unwrap().clone();
    let second = r.tree(w.id(), 12, BUDGET).unwrap();
    assert_eq!(r.refresh(&button), Err(PlatformError::NotFound));
    let fresh = find(&second, "button", "Press me").unwrap().clone();
    r.release();
    assert_eq!(format!("{r:?}"), "WinA11y { open: false }");
    assert_eq!(r.refresh(&fresh), Err(PlatformError::NotFound));
    assert_eq!(format!("{r:?}"), "WinA11y { open: true }", "reopened empty");
}

#[test]
fn the_budget_and_the_depth_bound_a_read() {
    let w = OwnWindow::new();
    let r = WinA11y::new();
    let shallow = r.tree(w.id(), 0, BUDGET).unwrap();
    assert_eq!(shallow.len(), 1, "only the window");
    let none = r.tree(w.id(), 12, Duration::ZERO).unwrap();
    assert!(none.is_empty(), "no budget, no walk");
}

#[test]
fn a_dead_window_is_an_error_and_integrity_reads_our_own() {
    let r = WinA11y::new();
    assert!(r.tree(WindowId(0xdead_beef), 3, BUDGET).is_err());
    assert_eq!(
        r.integrity(WindowId(0xdead_beef)),
        Err(PlatformError::NotFound)
    );
    let w = OwnWindow::new();
    let own = r.integrity(w.id()).unwrap();
    assert!(own >= Integrity::Medium, "{own:?}");
}
