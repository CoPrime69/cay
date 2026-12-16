//! Outlines around things on the screen: one window per outline, cut to its frame, that takes no
//! clicks and no focus, so what is inside works as if nothing were there.

use cay_platform::{PlatformError, Rect, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateSolidBrush, DeleteObject, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LWA_ALPHA, RegisterClassW, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, ShowWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::error::from_hresult;

/// The frame's thickness and its distance from what it is around, in pixels.
const THICK: i32 = 4;
const GAP: i32 = 4;
/// Orange: seen on light and on dark windows. Windows writes a colour blue first.
const COLOR: COLORREF = COLORREF(0x0000_8CFF);

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: passes the message's own arguments on; the class brush paints the frame.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The outlines on screen. Made, changed and dropped on the UI thread, which owns their windows.
#[derive(Default)]
pub(super) struct Outlines {
    windows: Vec<HWND>,
}

impl Outlines {
    /// Replaces what shows; an empty slice clears it.
    pub(super) fn show(&mut self, around: &[Rect]) {
        for w in self.windows.drain(..) {
            // SAFETY: the window belongs to this thread.
            let _ = unsafe { DestroyWindow(w) };
        }
        // One that cannot be made is left out; the island says the same thing in words.
        self.windows = around.iter().filter_map(|r| frame(*r).ok()).collect();
    }
}

impl Drop for Outlines {
    fn drop(&mut self) {
        self.show(&[]);
    }
}

fn frame(r: Rect) -> Result<HWND> {
    let edge = THICK + GAP;
    let (w, h) = (r.w + 2 * edge, r.h + 2 * edge);
    if r.w <= 0 || r.h <= 0 {
        return Err(PlatformError::NotFound);
    }
    // SAFETY: a null name asks for this module; the names are static; a class already registered is a
    // harmless failure, and its brush lives as long as the process.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).map_err(from_hresult)?;
        static CLASS: std::sync::Once = std::sync::Once::new();
        CLASS.call_once(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                hbrBackground: CreateSolidBrush(COLOR),
                lpszClassName: w!("CayOutline"),
                ..Default::default()
            });
        });
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("CayOutline"),
            w!(""),
            WS_POPUP,
            r.x - edge,
            r.y - edge,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(from_hresult)?;
    // SAFETY: the regions are made here; Windows owns `ring` once `SetWindowRgn` takes it, and the
    // window belongs to this thread.
    unsafe {
        let ring = CreateRectRgn(0, 0, w, h);
        let hole = CreateRectRgn(THICK, THICK, w - THICK, h - THICK);
        CombineRgn(Some(ring), Some(ring), Some(hole), RGN_DIFF);
        let _ = DeleteObject(hole.into());
        if SetWindowRgn(hwnd, Some(ring), false) == 0 {
            // Without its hole the window would cover what it points at.
            let _ = DeleteObject(ring.into());
            let _ = DestroyWindow(hwnd);
            return Err(PlatformError::Unsupported);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::{GetWindowRgn, PtInRegion};
    use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, IsWindow};

    use super::*;

    /// Off every monitor, so nothing flashes on the screen that runs the tests.
    const AWAY: Rect = Rect {
        x: -20000,
        y: -20000,
        w: 100,
        h: 40,
    };

    #[test]
    fn an_outline_has_a_hole_takes_no_clicks_and_goes_away() {
        let mut o = Outlines::default();
        o.show(&[AWAY, Rect { w: 0, ..AWAY }]);
        assert_eq!(o.windows.len(), 1, "nothing to draw around an empty box");
        let hwnd = o.windows[0];
        // SAFETY: the window and the region are this thread's.
        unsafe {
            let rgn = CreateRectRgn(0, 0, 0, 0);
            GetWindowRgn(hwnd, rgn);
            assert!(PtInRegion(rgn, 1, 1).as_bool(), "the frame");
            assert!(!PtInRegion(rgn, 58, 28).as_bool(), "the middle");
            let _ = DeleteObject(rgn.into());
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(style & WS_EX_TRANSPARENT.0, 0);
            assert_ne!(style & WS_EX_NOACTIVATE.0, 0);
        }
        o.show(&[]);
        // SAFETY: only asks whether the handle is a window.
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    }
}
