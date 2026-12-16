//! Moving windows. The calls that change a window run on the window thread and only post to the
//! window's own, so an app that hangs cannot hold either; the waiting is done by the caller.

use std::mem::{size_of, zeroed};
use std::ptr;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Monitor, Placement, PlatformError, Rect, Result};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetWindowLongW, GetWindowPlacement, GetWindowRect, HWND_NOTOPMOST,
    HWND_TOPMOST, IsHungAppWindow, IsIconic, IsWindow, IsZoomed, MONITORINFOF_PRIMARY,
    SET_WINDOW_POS_FLAGS, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SW_SHOWMINNOACTIVE,
    SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowPlacement, SetWindowPos, ShowWindowAsync, WINDOWPLACEMENT, WPF_ASYNCWINDOWPLACEMENT,
    WS_EX_TOPMOST, WS_THICKFRAME,
};

use super::{list, rect};
use crate::display::panel_corners;
use crate::error::{INVALID, last_error};

/// How long an app gets to leave its minimised or maximised state, and then to take its new size.
const SETTLE: Duration = Duration::from_millis(600);
const LOOK_EVERY: Duration = Duration::from_millis(15);

/// What the window thread is asked to do to a window.
#[derive(Clone, Copy, Debug)]
pub(super) enum Change {
    /// Out of minimised or maximised.
    Restore,
    /// To an outer rectangle, in front of the others.
    Move(Rect),
    /// Back to where `Saved` found it.
    PutBack(Saved),
}

/// What a [`Placement`] holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Saved {
    show: i32,
    /// Its rectangle when neither minimised nor maximised, in the units `SetWindowPlacement` takes.
    normal: Rect,
    /// Its outer rectangle on the screen. A snapped window's differs from `normal`.
    outer: Rect,
}

impl Saved {
    fn to_bytes(self) -> Vec<u8> {
        let (n, o) = (self.normal, self.outer);
        [self.show, n.x, n.y, n.w, n.h, o.x, o.y, o.w, o.h]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }

    fn from_bytes(b: &[u8]) -> Option<Self> {
        let (parts, rest) = b.as_chunks::<4>();
        let v: Vec<i32> = parts.iter().map(|p| i32::from_le_bytes(*p)).collect();
        let &[show, nx, ny, nw, nh, ox, oy, ow, oh] = v.as_slice() else {
            return None;
        };
        let r = |x, y, w, h| Rect { x, y, w, h };
        rest.is_empty().then_some(Self {
            show,
            normal: r(nx, ny, nw, nh),
            outer: r(ox, oy, ow, oh),
        })
    }
}

/// The outer rectangle that makes the visible part fill `to`, given where both are now: a window's
/// resize borders are invisible but count as part of it.
fn outer_for(to: Rect, outer: Rect, seen: Rect) -> Rect {
    Rect {
        x: to.x - (seen.x - outer.x),
        y: to.y - (seen.y - outer.y),
        w: to.w + (outer.w - seen.w),
        h: to.h + (outer.h - seen.h),
    }
}

fn outer(h: HWND) -> Result<Rect> {
    // SAFETY: `r` is a live RECT the call writes; a dead handle fails it.
    unsafe {
        let mut r: RECT = zeroed();
        if GetWindowRect(h, &mut r) == 0 {
            return Err(PlatformError::NotFound);
        }
        Ok(rect(r))
    }
}

/// Refuses a window that has gone, that a person could not resize, or whose app is not answering.
fn movable(h: HWND) -> Result<()> {
    // SAFETY: all only read, and take the handle by value.
    unsafe {
        if IsWindow(h) == 0 {
            return Err(PlatformError::NotFound);
        }
        if GetWindowLongW(h, GWL_STYLE) as u32 & WS_THICKFRAME == 0 {
            return Err(PlatformError::Unsupported);
        }
        if IsHungAppWindow(h) != 0 {
            return Err(PlatformError::Busy);
        }
    }
    Ok(())
}

fn until(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + SETTLE;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        sleep(LOOK_EVERY);
    }
}

fn arranged(h: HWND) -> bool {
    // SAFETY: both only read.
    unsafe { IsIconic(h) != 0 || IsZoomed(h) != 0 }
}

pub(super) fn placement(h: HWND) -> Result<Placement> {
    movable(h)?;
    // SAFETY: `p` is live and sized; a dead handle fails the call.
    let p = unsafe {
        let mut p: WINDOWPLACEMENT = zeroed();
        p.length = size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(h, &mut p) == 0 {
            return Err(last_error());
        }
        p
    };
    let saved = Saved {
        show: p.showCmd as i32,
        normal: rect(p.rcNormalPosition),
        outer: outer(h)?,
    };
    Ok(Placement(saved.to_bytes()))
}

/// Moves `h` by asking the window thread for each `change`.
pub(super) fn place(h: HWND, to: Rect, mut change: impl FnMut(Change) -> Result<()>) -> Result<()> {
    if to.w <= 0 || to.h <= 0 {
        return Err(INVALID);
    }
    movable(h)?;
    if arranged(h) {
        change(Change::Restore)?;
        if !until(|| !arranged(h)) {
            return Err(PlatformError::Busy);
        }
    }
    // Twice, because crossing to a screen of another scale changes the borders and can make an app
    // resize itself.
    for _ in 0..2 {
        let seen = list::bounds(h).map(rect).ok_or(PlatformError::NotFound)?;
        if seen == to {
            break;
        }
        let want = outer_for(to, outer(h)?, seen);
        change(Change::Move(want))?;
        until(|| outer(h).is_ok_and(|r| r == want));
    }
    Ok(())
}

pub(super) fn put_back(
    h: HWND,
    p: &Placement,
    mut change: impl FnMut(Change) -> Result<()>,
) -> Result<()> {
    let saved = Saved::from_bytes(&p.0).ok_or(INVALID)?;
    movable(h)?;
    change(Change::PutBack(saved))
}

/// Runs on the window thread.
pub(super) fn apply(h: HWND, change: Change) -> Result<()> {
    match change {
        Change::Restore => {
            // SAFETY: takes the handle by value. It reports the earlier state, not a failure.
            unsafe { ShowWindowAsync(h, SW_SHOWNOACTIVATE) };
            Ok(())
        }
        Change::Move(r) => {
            set_pos(h, ptr::null_mut(), r, SWP_NOZORDER)?;
            // SAFETY: only reads.
            if unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST == 0 {
                // Through topmost and out again: the one way to the front that takes no focus.
                let still = SWP_NOMOVE | SWP_NOSIZE;
                set_pos(h, HWND_TOPMOST, r, still)?;
                set_pos(h, HWND_NOTOPMOST, r, still)?;
            }
            Ok(())
        }
        Change::PutBack(s) if s.show != SW_SHOWMAXIMIZED && s.show != SW_SHOWMINIMIZED => {
            set_pos(h, ptr::null_mut(), s.outer, SWP_NOZORDER)
        }
        Change::PutBack(s) => {
            let n = s.normal;
            let p = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                flags: WPF_ASYNCWINDOWPLACEMENT,
                showCmd: if s.show == SW_SHOWMINIMIZED {
                    SW_SHOWMINNOACTIVE as u32
                } else {
                    s.show as u32
                },
                ptMinPosition: POINT { x: 0, y: 0 },
                ptMaxPosition: POINT { x: 0, y: 0 },
                rcNormalPosition: RECT {
                    left: n.x,
                    top: n.y,
                    right: n.x.saturating_add(n.w),
                    bottom: n.y.saturating_add(n.h),
                },
            };
            // SAFETY: `p` is live for the call.
            if unsafe { SetWindowPlacement(h, &p) } == 0 {
                return Err(last_error());
            }
            Ok(())
        }
    }
}

fn set_pos(h: HWND, after: HWND, r: Rect, flags: SET_WINDOW_POS_FLAGS) -> Result<()> {
    let flags = flags | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    // SAFETY: takes both handles by value and fails on a dead one.
    if unsafe { SetWindowPos(h, after, r.x, r.y, r.w, r.h, flags) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

pub(super) fn monitors() -> Result<Vec<Monitor>> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        // SAFETY: `data` is the vector below, alive and unshared for the whole enumeration.
        unsafe { &mut *(data as *mut Vec<HMONITOR>) }.push(m);
        1
    }
    let mut found: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback runs only during this call, and `found` outlives it.
    let ok = unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(each),
            &raw mut found as LPARAM,
        )
    };
    if ok == 0 {
        return Err(PlatformError::Unsupported);
    }
    // Without this only the question of which screen is the laptop's goes unanswered.
    let panels = panel_corners().unwrap_or_default();
    Ok(found
        .into_iter()
        .filter_map(|m| {
            // SAFETY: `info` is live, sized and written by the call.
            let info = unsafe {
                let mut info: MONITORINFO = zeroed();
                info.cbSize = size_of::<MONITORINFO>() as u32;
                (GetMonitorInfoW(m, &mut info) != 0).then_some(info)
            }?;
            Some(Monitor {
                work: rect(info.rcWork),
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
                built_in: panels.contains(&(info.rcMonitor.left, info.rcMonitor.top)),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn invisible_borders_are_added_around_the_part_a_person_sees() {
        let now = outer_for(
            r(0, 0, 960, 1040),
            r(93, 50, 414, 307),
            r(100, 50, 400, 300),
        );
        assert_eq!(now, r(-7, 0, 974, 1047));
    }

    #[test]
    fn a_placement_round_trips_and_other_bytes_are_refused() {
        let s = Saved {
            show: SW_SHOWMAXIMIZED,
            normal: r(1, -2, 3, 4),
            outer: r(-1920, 6, 7, 8),
        };
        let bytes = s.to_bytes();
        assert_eq!(Saved::from_bytes(&bytes), Some(s));
        assert_eq!(Saved::from_bytes(&bytes[1..]), None);
        assert_eq!(Saved::from_bytes(&[]), None);
    }
}
