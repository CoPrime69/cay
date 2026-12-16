//! Outlines around things on the screen: one window per outline, cut to its frame, that takes no
//! clicks and no focus, so what is inside works as if nothing were there.

use std::time::{Duration, Instant};

use cay_platform::{PlatformError, Point, Rect, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, EndPaint, FillRgn,
    HRGN, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, PAINTSTRUCT, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, LWA_ALPHA, RegisterClassW,
    SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, ShowWindow, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::error::from_hresult;

/// The frame's thickness, its distance from what it is around and its corners' roundness, in 96ths of
/// an inch.
const THICK: f32 = 5.0;
const GAP: f32 = 4.0;
const ROUND: f32 = 10.0;
/// Lagoon between two thin navy lines, so it is seen on light and on dark windows. Windows writes a
/// colour blue first.
const COLOR: COLORREF = COLORREF(0x00CE_DA00);
const LINE: COLORREF = COLORREF(0x0047_281F);
/// How long it takes to appear (est.).
const FADE: Duration = Duration::from_millis(160);

/// The scale of the monitor a point is on.
pub(super) fn scale_at(p: Point) -> f32 {
    let (mut x, mut y) = (0, 0);
    // SAFETY: the nearest monitor always exists, and both out-pointers are valid for the call.
    let got = unsafe {
        let monitor = MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y)
    };
    if got.is_ok() { x as f32 / 96.0 } else { 1.0 }
}

/// A ring with round corners, `from` to `to` in from the edge of a window this size.
///
/// # Safety
/// The caller owns the region.
unsafe fn ring((w, h): (i32, i32), from: i32, to: i32, round: i32) -> HRGN {
    let at = |i: i32| {
        let r = 2 * (round - i).max(0);
        // SAFETY: takes no pointers; the right and bottom edges are left out, hence the 1.
        unsafe { CreateRoundRectRgn(i, i, w - i + 1, h - i + 1, r, r) }
    };
    let (ring, hole) = (at(from), at(to));
    // SAFETY: both regions were just made, and the hole is done with.
    unsafe {
        CombineRgn(Some(ring), Some(ring), Some(hole), RGN_DIFF);
        let _ = DeleteObject(hole.into());
    }
    ring
}

/// The window's sizes in its monitor's pixels: the frame, its navy lines and its corners.
fn sizes(scale: f32) -> (i32, i32, i32) {
    let px = |v: f32| (v * scale).round().max(1.0) as i32;
    (px(THICK), px(1.0), px(ROUND))
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        let (mut ps, mut r) = (PAINTSTRUCT::default(), RECT::default());
        // SAFETY: both structs are valid for writing, the class brush has painted the navy, and what is
        // made here is freed here.
        unsafe {
            let dc = BeginPaint(hwnd, &mut ps);
            let _ = GetClientRect(hwnd, &mut r);
            let (thick, line, round) = sizes(GetDpiForWindow(hwnd) as f32 / 96.0);
            let band = ring((r.right, r.bottom), line, thick - line, round);
            let brush = CreateSolidBrush(COLOR);
            let _ = FillRgn(dc, band, brush);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(band.into());
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    // SAFETY: passes the message's own arguments on.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The outlines on screen. Made, changed and dropped on the UI thread, which owns their windows.
#[derive(Default)]
pub(super) struct Outlines {
    windows: Vec<HWND>,
    /// While they are still appearing.
    begun: Option<Instant>,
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
        self.begun = (!self.windows.is_empty()).then(Instant::now);
    }

    /// Whether the next frame changes them.
    pub(super) fn moving(&self) -> bool {
        self.begun.is_some()
    }

    pub(super) fn step(&mut self, now: Instant) {
        let Some(begun) = self.begun else { return };
        let t = now.saturating_duration_since(begun).as_secs_f32() / FADE.as_secs_f32();
        for w in &self.windows {
            let alpha = (t.min(1.0) * 255.0) as u8;
            // SAFETY: the window belongs to this thread.
            let _ = unsafe { SetLayeredWindowAttributes(*w, COLORREF(0), alpha, LWA_ALPHA) };
        }
        if t >= 1.0 {
            self.begun = None;
        }
    }
}

impl Drop for Outlines {
    fn drop(&mut self) {
        self.show(&[]);
    }
}

fn frame(r: Rect) -> Result<HWND> {
    let scale = scale_at(Point {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    });
    let (thick, _, round) = sizes(scale);
    let edge = thick + (GAP * scale).round() as i32;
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
                hbrBackground: CreateSolidBrush(LINE),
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
    // SAFETY: the region is made here; Windows owns it once `SetWindowRgn` takes it, and the window
    // belongs to this thread.
    unsafe {
        let ring = ring((w, h), 0, thick, round);
        if SetWindowRgn(hwnd, Some(ring), false) == 0 {
            // Without its hole the window would cover what it points at.
            let _ = DeleteObject(ring.into());
            let _ = DestroyWindow(hwnd);
            return Err(PlatformError::Unsupported);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetWindowRgn, PtInRegion};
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
            assert!(PtInRegion(rgn, 50, 1).as_bool(), "the frame");
            assert!(!PtInRegion(rgn, 0, 0).as_bool(), "a round corner");
            assert!(!PtInRegion(rgn, 58, 28).as_bool(), "the middle");
            let _ = DeleteObject(rgn.into());
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(style & WS_EX_TRANSPARENT.0, 0);
            assert_ne!(style & WS_EX_NOACTIVATE.0, 0);
        }
        assert!(o.moving());
        o.step(Instant::now() + FADE);
        assert!(!o.moving(), "nothing is drawn once it is there");
        o.show(&[]);
        // SAFETY: only asks whether the handle is a window.
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    }
}
