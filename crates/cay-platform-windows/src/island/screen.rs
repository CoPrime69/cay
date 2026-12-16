//! Hearing from Explorer that a program took the whole screen or gave it back. Windows tells only its
//! app bars, so the island's window is registered as one, with no edge and no room of its own.

use windows::Win32::Foundation::{HWND, WPARAM};
use windows::Win32::UI::Shell::{
    ABM_NEW, ABM_REMOVE, ABN_FULLSCREENAPP, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// What Explorer sends the window.
pub(super) const WM_BAR: u32 = WM_APP + 3;

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        uCallbackMessage: WM_BAR,
        ..Default::default()
    }
}

/// Whether Explorer took it. It forgets every bar when it restarts.
pub(super) fn listen(hwnd: HWND) -> bool {
    // SAFETY: the struct is complete and lives for the call.
    unsafe { SHAppBarMessage(ABM_NEW, &mut data(hwnd)) != 0 }
}

pub(super) fn stop(hwnd: HWND) {
    // SAFETY: as above.
    unsafe { SHAppBarMessage(ABM_REMOVE, &mut data(hwnd)) };
}

/// Whether a `WM_BAR` is about a full screen; the rest is about the taskbar.
pub(super) fn is_fullscreen(wp: WPARAM) -> bool {
    wp.0 as u32 == ABN_FULLSCREENAPP
}
