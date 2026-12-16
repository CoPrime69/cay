//! `Input` on `SendInput` (docs/architecture.md, "Windows backend").

mod engine;
#[cfg(test)]
mod tests;

use std::fmt;
use std::mem::size_of;
use std::time::{Duration, Instant};

use cay_platform::{Button, HeldLocks, Input, Key, Mods, Point, Rect, Result};
use windows_sys::Win32::Foundation::{GetLastError, POINT, SetLastError};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, LASTINPUTINFO, MAPVK_VK_TO_VSC,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW,
    SendInput, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WHEEL_DELTA,
};

use crate::hotkeys::key_down;
use engine::{Engine, Event, Os, Press, Sent};

/// [`Input`] on `SendInput`.
///
/// Each press and its release go in one send, so nothing stays down between calls unless the OS
/// cuts a send short; what that leaves down is released at once, and by `release_all` if that
/// fails too. `Denied` means the OS refused the send: an elevated foreground window (UIPI) or the
/// secure desktop. `Busy` means a modifier is down, so that send did not go out; earlier batches of
/// a text stay typed. UIPI can also drop input
/// with no error, so a caller checks the target's integrity first and verifies afterwards. The
/// foreground check is the caller's, before each call and in `between` for typing: the first batch
/// goes out before `between` first runs.
/// `Point`s are physical pixels, so the process must be per-monitor DPI aware.
pub struct WinInput {
    engine: Engine<RealOs>,
}

impl WinInput {
    pub fn new() -> Self {
        Self {
            engine: Engine::new(RealOs),
        }
    }
}

impl Default for WinInput {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WinInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.engine.fmt(f)
    }
}

impl Input for WinInput {
    fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.engine.type_text(locks, s, between)
    }

    fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()> {
        self.engine.key(locks, k, mods)
    }

    fn click(&self, locks: &HeldLocks, p: Point, b: Button) -> Result<()> {
        self.engine.click(locks, p, b)
    }

    fn scroll(&self, locks: &HeldLocks, p: Point, notches: i32) -> Result<()> {
        self.engine.scroll(locks, p, notches)
    }

    fn pointer(&self) -> Option<Point> {
        let mut p = POINT::default();
        // SAFETY: `p` is a live POINT; the call fails on a desktop that isn't ours.
        (unsafe { GetCursorPos(&mut p) } != 0).then_some(Point { x: p.x, y: p.y })
    }

    fn release_all(&self) {
        self.engine.release_all();
    }

    fn last_input_age(&self) -> Duration {
        self.engine.last_input_age()
    }

    fn modifier_held(&self) -> bool {
        RealOs.modifier_down()
    }
}

struct RealOs;

impl Os for RealOs {
    fn send(&self, events: &[Event]) -> Sent {
        let inputs: Vec<INPUT> = events.iter().map(to_input).collect();
        // SAFETY: SetLastError only sets the calling thread's error value. `inputs` is valid for
        // its length, which the call is given along with the element size. Clearing first keeps
        // a stale code from being read, since a refusal may set none.
        unsafe {
            SetLastError(0);
            let count = SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<INPUT>() as i32,
            );
            Sent {
                count: count as usize,
                error: GetLastError(),
            }
        }
    }

    fn last_input_tick(&self) -> u32 {
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` is a live LASTINPUTINFO with cbSize set, the call's only failure.
        unsafe { GetLastInputInfo(&mut info) };
        info.dwTime
    }

    fn tick(&self) -> u32 {
        // SAFETY: GetTickCount only reads the system tick.
        unsafe { GetTickCount() }
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }

    fn desktop(&self) -> Rect {
        // SAFETY: GetSystemMetrics only reads a system value; an unknown index returns 0.
        unsafe {
            Rect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn buttons_swapped(&self) -> bool {
        // SAFETY: as in `desktop`.
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }

    fn modifier_down(&self) -> bool {
        [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(key_down)
    }
}

fn to_input(event: &Event) -> INPUT {
    match *event {
        Event::Down(Press::Key { vk, extended }) => key_input(vk, extended, false),
        Event::Up(Press::Key { vk, extended }) => key_input(vk, extended, true),
        Event::Down(Press::Unit(unit)) => keyboard(0, unit, KEYEVENTF_UNICODE),
        Event::Up(Press::Unit(unit)) => keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
        Event::Down(Press::Button(b)) => mouse(0, 0, 0, button_flag(b, false)),
        Event::Up(Press::Button(b)) => mouse(0, 0, 0, button_flag(b, true)),
        Event::MoveTo { x, y } => mouse(
            x,
            y,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        ),
        // A negative turn is the same 32 bits read as signed.
        Event::Wheel(n) => mouse(
            0,
            0,
            n.saturating_mul(WHEEL_DELTA as i32) as u32,
            MOUSEEVENTF_WHEEL,
        ),
    }
}

fn key_input(vk: u16, extended: bool, up: bool) -> INPUT {
    // Pages read the scan code for `KeyboardEvent.code`, so a real keystroke carries one.
    // SAFETY: MapVirtualKeyW only reads the keyboard layout; an unmapped key returns 0.
    let scan = unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = 0;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    keyboard(vk, scan, flags)
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse(x: i32, y: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: x,
                dy: y,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flag(b: Button, up: bool) -> MOUSE_EVENT_FLAGS {
    match (b, up) {
        (Button::Left, false) => MOUSEEVENTF_LEFTDOWN,
        (Button::Left, true) => MOUSEEVENTF_LEFTUP,
        (Button::Right, false) => MOUSEEVENTF_RIGHTDOWN,
        (Button::Right, true) => MOUSEEVENTF_RIGHTUP,
        (Button::Middle, false) => MOUSEEVENTF_MIDDLEDOWN,
        (Button::Middle, true) => MOUSEEVENTF_MIDDLEUP,
    }
}
