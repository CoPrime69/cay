//! Cay's own pointer: an arrow that glides to what Cay is about to click or is pointing out, so the user
//! can follow along. It is only a picture. The click is made by the input engine, which never waits for it.

use std::time::{Duration, Instant};

use cay_platform::{PlatformError, Point, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
    ULW_ALPHA, UpdateLayeredWindow, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::outline::scale_at;
use crate::error::from_hresult;

/// How long the way takes, however far it is (est.).
const GLIDE: Duration = Duration::from_millis(280);
/// How long it stays once there, unless an outline keeps it (est.).
const STAY: Duration = Duration::from_millis(900);
/// How long it stays after the press, which often changes what is under it (est.).
const PRESSED: Duration = Duration::from_millis(250);
const FADE: Duration = Duration::from_millis(180);
/// How far the way bends, as a part of its length.
const BEND: f32 = 0.08;

/// The arrow in a 32 by 32 box, its tip first.
const BOX: f32 = 32.0;
const TIP: (f32, f32) = (3.0, 3.0);
const ARROW: [(f32, f32); 5] = [TIP, (10.2, 27.0), (14.6, 17.6), (24.0, 13.2), TIP];
/// The navy edge around the Lagoon fill, so it is seen on light and on dark.
const EDGE: f32 = 1.8;
const FILL: [f32; 3] = [0.0, 218.0, 206.0];
const LINE: [f32; 3] = [31.0, 40.0, 71.0];

/// Where it is along the way, from 0 to 1 of the time: quick off, soft in, on a slight curve.
fn along(from: (f32, f32), to: (f32, f32), t: f32) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t).powi(3);
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let bend = BEND * 4.0 * eased * (1.0 - eased);
    (
        from.0 + dx * eased + dy * bend,
        from.1 + dy * eased - dx * bend,
    )
}

/// The distance from a point to the arrow's edge, below 0 inside it.
fn distance((x, y): (f32, f32)) -> f32 {
    let mut near = f32::MAX;
    let mut inside = false;
    for p in ARROW.windows(2) {
        let ((ax, ay), (bx, by)) = (p[0], p[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        near = near.min((x - ax - t * dx).hypot(y - ay - t * dy));
        if (ay > y) != (by > y) && x < ax + (y - ay) / dy * dx {
            inside = !inside;
        }
    }
    if inside { -near } else { near }
}

/// The arrow in premultiplied BGRA, `size` pixels a side.
fn pixels(size: usize) -> Vec<u8> {
    let unit = BOX / size as f32;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let d = distance(((x as f32 + 0.5) * unit, (y as f32 + 0.5) * unit));
            // Each border is one pixel soft.
            let within = |edge: f32| ((edge - d) / unit + 0.5).clamp(0.0, 1.0);
            let (alpha, fill) = (within(EDGE), within(0.0));
            for c in [2, 1, 0] {
                let mixed = LINE[c] + (FILL[c] - LINE[c]) * fill;
                out.push((mixed * alpha).round() as u8);
            }
            out.push((alpha * 255.0).round() as u8);
        }
    }
    out
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: passes the message's own arguments on.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The arrow's window and its picture, for one screen scale.
struct Arrow {
    hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: i32,
}

impl Arrow {
    fn new(scale: f32) -> Result<Arrow> {
        let size = (BOX * scale).round() as i32;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                // Top row first.
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let picture = pixels(size as usize);
        // SAFETY: a null name asks for this module; the names are static; a class already registered is
        // a harmless failure. The section holds `size` squared pixels of 4 bytes, which is `picture`'s
        // length. Everything made here is freed by `drop` or on the way out.
        unsafe {
            let instance = GetModuleHandleW(None).map_err(from_hresult)?;
            static CLASS: std::sync::Once = std::sync::Once::new();
            CLASS.call_once(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: instance.into(),
                    lpszClassName: w!("CayPointer"),
                    ..Default::default()
                });
            });
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE,
                w!("CayPointer"),
                w!(""),
                WS_POPUP,
                0,
                0,
                size,
                size,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(from_hresult)?;
            let mut bits = std::ptr::null_mut();
            let dc = CreateCompatibleDC(None);
            let made = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            let Ok(bitmap) = made else {
                let _ = DeleteDC(dc);
                let _ = DestroyWindow(hwnd);
                return Err(PlatformError::Unsupported);
            };
            std::ptr::copy_nonoverlapping(picture.as_ptr(), bits.cast(), picture.len());
            let old = SelectObject(dc, bitmap.into());
            Ok(Arrow {
                hwnd,
                dc,
                bitmap,
                old,
                size,
            })
        }
    }

    /// Puts the tip at a point.
    fn put(&self, (x, y): (f32, f32), alpha: f32) {
        let unit = self.size as f32 / BOX;
        let at = POINT {
            x: (x - TIP.0 * unit).round() as i32,
            y: (y - TIP.1 * unit).round() as i32,
        };
        let size = SIZE {
            cx: self.size,
            cy: self.size,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
            ..Default::default()
        };
        // SAFETY: the window and the picture are this type's own, and every pointer lives for the call.
        // A frame that fails is made up for by the next.
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&at),
                Some(&size),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

impl Drop for Arrow {
    fn drop(&mut self) {
        // SAFETY: this type made all three and nothing else holds them; the picture leaves its context
        // before it goes.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// When the pointer needs the loop next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Need {
    Frame,
    At(Instant),
    Nothing,
}

/// The way it is on, as times and places only.
#[derive(Clone, Copy)]
struct Way {
    from: (f32, f32),
    to: (f32, f32),
    begun: Instant,
    /// When it starts to fade; `None` while an outline holds it.
    leaves: Option<Instant>,
    reduced: bool,
}

impl Way {
    /// Its tip and how solid it is; `None` once it has gone.
    fn at(&self, now: Instant) -> Option<((f32, f32), f32)> {
        let t = now.saturating_duration_since(self.begun);
        let t = if self.reduced {
            1.0
        } else {
            t.as_secs_f32() / GLIDE.as_secs_f32()
        };
        let gone = self
            .leaves
            .and_then(|l| now.checked_duration_since(l))
            .map_or(0.0, |d| d.as_secs_f32() / FADE.as_secs_f32());
        (gone < 1.0).then(|| (along(self.from, self.to, t), 1.0 - gone))
    }

    fn need(&self, now: Instant) -> Need {
        let gliding = !self.reduced && now < self.begun + GLIDE;
        match self.leaves {
            _ if gliding => Need::Frame,
            Some(l) if now >= l => Need::Frame,
            Some(l) => Need::At(l),
            None => Need::Nothing,
        }
    }
}

/// The pointer on screen, if there is one. Used on the UI thread, which owns its window.
#[derive(Default)]
pub(super) struct Pointer {
    arrow: Option<(Arrow, f32)>,
    way: Option<Way>,
}

impl Pointer {
    /// Sends it to a point: from where it is, or from `start` when it isn't showing. Sent to the point it is
    /// on its way to, or on, it has been told of the press there.
    pub(super) fn go(&mut self, to: Point, start: Point, hold: bool, reduced: bool) {
        let now = Instant::now();
        let place = |p: Point| (p.x as f32, p.y as f32);
        let shown = self.way.and_then(|w| w.at(now)).map(|(at, _)| at);
        if let Some(way) = &mut self.way
            && shown.is_some()
            && way.to == place(to)
        {
            way.leaves = (!hold).then(|| now.max(way.begun + GLIDE) + PRESSED);
            return;
        }
        self.way = Some(Way {
            from: shown.unwrap_or(place(start)),
            to: place(to),
            begun: now,
            leaves: (!hold).then(|| now + GLIDE + STAY),
            reduced,
        });
        let scale = scale_at(to);
        if self.arrow.as_ref().is_none_or(|(_, s)| *s != scale) {
            // Without it the action still happens; only the picture is missing.
            self.arrow = Arrow::new(scale).ok().map(|a| (a, scale));
        }
    }

    /// What held it has gone.
    pub(super) fn let_go(&mut self) {
        if let Some(w) = &mut self.way {
            w.leaves.get_or_insert_with(Instant::now);
        }
    }

    pub(super) fn step(&mut self, now: Instant) -> Need {
        match (self.way, &self.arrow) {
            (Some(way), Some((arrow, _))) if let Some((at, alpha)) = way.at(now) => {
                arrow.put(at, alpha);
                way.need(now)
            }
            _ => {
                self.way = None;
                self.arrow = None;
                Need::Nothing
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, IsWindow, WindowFromPoint,
    };

    use super::*;

    #[test]
    fn the_way_starts_and_ends_where_it_should_and_never_turns_back() {
        let (from, to) = ((100.0, 50.0), (900.0, 650.0));
        assert_eq!(along(from, to, 0.0), from);
        assert_eq!(along(from, to, 1.0), to);
        let left = |t: f32| {
            let at = along(from, to, t);
            (to.0 - at.0).hypot(to.1 - at.1)
        };
        for n in 0..20 {
            assert!(left(n as f32 / 20.0) > left((n + 1) as f32 / 20.0));
        }
    }

    #[test]
    fn it_glides_waits_and_fades_and_asks_for_frames_only_while_it_changes() {
        let t = Instant::now();
        let mut way = Way {
            from: (0.0, 0.0),
            to: (10.0, 0.0),
            begun: t,
            leaves: Some(t + GLIDE + STAY),
            reduced: false,
        };
        assert_eq!(way.need(t), Need::Frame);
        let there = t + GLIDE;
        assert_eq!(way.at(there), Some(((10.0, 0.0), 1.0)));
        assert_eq!(way.need(there), Need::At(there + STAY));
        assert_eq!(way.need(there + STAY), Need::Frame);
        assert_eq!(way.at(there + STAY + FADE), None);
        way.leaves = None;
        assert_eq!(way.need(there + STAY), Need::Nothing, "an outline holds it");
        way.reduced = true;
        assert_eq!(way.at(t), Some(((10.0, 0.0), 1.0)));
        assert_eq!(way.need(t), Need::Nothing);
    }

    #[test]
    fn a_press_where_it_already_is_does_not_send_it_again_and_lets_it_leave_soon() {
        let at = |x| Point { x, y: -20000 };
        let mut p = Pointer::default();
        p.go(at(-20000), at(-30000), false, false);
        let begun = p.way.unwrap().begun;
        p.go(at(-20000), at(-30000), false, false);
        let way = p.way.unwrap();
        assert_eq!(way.begun, begun);
        assert_eq!(way.leaves, Some(begun + GLIDE + PRESSED));
        p.go(at(-20000), at(-30000), true, false);
        assert_eq!(p.way.unwrap().leaves, None, "an outline holds it");
        p.go(at(-21000), at(-30000), false, false);
        assert_eq!(p.way.unwrap().to.0, -21000.0);
    }

    #[test]
    fn the_arrow_is_solid_inside_and_clear_outside() {
        let size = 32;
        let p = pixels(size);
        let at = |x: usize, y: usize| &p[(y * size + x) * 4..][..4];
        assert_eq!(at(9, 13), [206, 218, 0, 255], "Lagoon, blue first");
        assert_eq!(at(28, 28), [0; 4]);
        for px in p.as_chunks::<4>().0 {
            assert!(px[..3].iter().all(|c| *c <= px[3]), "premultiplied");
        }
    }

    #[test]
    fn its_tip_is_on_the_point_and_a_click_there_goes_past_it() {
        // Off every monitor, so nothing flashes on the screen that runs the tests.
        let to = Point {
            x: -20000,
            y: -20000,
        };
        let mut p = Pointer::default();
        p.go(to, to, false, true);
        let hwnd = p.arrow.as_ref().unwrap().0.hwnd;
        assert!(matches!(p.step(Instant::now()), Need::At(_)));
        let mut r = Default::default();
        // SAFETY: the window is this thread's, and `r` is valid for writing.
        unsafe {
            GetWindowRect(hwnd, &mut r).unwrap();
            assert!(r.left <= to.x && to.x < r.right && r.top <= to.y && to.y < r.bottom);
            let at = POINT { x: to.x, y: to.y };
            assert_ne!(WindowFromPoint(at), hwnd);
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            assert_ne!(style & WS_EX_TRANSPARENT.0, 0);
            assert_ne!(style & WS_EX_NOACTIVATE.0, 0);
        }
        assert_eq!(p.step(Instant::now() + GLIDE + STAY + FADE), Need::Nothing);
        // SAFETY: only asks whether the handle is a window.
        assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    }
}
