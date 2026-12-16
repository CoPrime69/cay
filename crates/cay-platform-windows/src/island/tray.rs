//! The tray icon, the mark in one solid colour drawn at run time, and its menu.

use std::sync::OnceLock;

use cay_platform::{MenuItem, TrayIcon};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON,
    MF_CHECKED, MF_STRING, RegisterWindowMessageW, SetForegroundWindow, TPM_NONOTIFY,
    TPM_RETURNCMD, TrackPopupMenu, WM_LBUTTONUP, WM_RBUTTONUP,
};
use windows::core::{PCWSTR, w};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::w as ws;

use super::{WM_TRAY, screen};

const SIZE: usize = 32;

/// Explorer's message that it restarted and every tray icon must be added again.
pub(super) fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is static.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// The mark, an eye half shut, in a 16 by 16 box: an outline and the cut in it, each a start and then
/// three points for every curve. A straight side is a curve too.
const MARK: [&[(f32, f32)]; 2] = [
    &[
        (5.0, 5.0),
        (7.5, 5.0),
        (9.0, 3.5),
        (12.0, 3.5),
        (14.0, 3.5),
        (15.0, 5.0),
        (15.0, 7.0),
        (15.0, 7.5),
        (15.0, 8.0),
        (15.0, 8.5),
        (15.0, 10.433),
        (13.433, 12.0),
        (11.5, 12.0),
        (9.333, 12.0),
        (7.167, 12.0),
        (5.0, 12.0),
        (3.067, 12.0),
        (1.5, 10.433),
        (1.5, 8.5),
        (1.5, 6.567),
        (3.067, 5.0),
        (5.0, 5.0),
    ],
    &[
        (10.0, 7.0),
        (10.667, 7.0),
        (11.333, 7.0),
        (12.0, 7.0),
        (13.333, 7.0),
        (13.333, 9.0),
        (12.0, 9.0),
        (11.333, 9.0),
        (10.667, 9.0),
        (10.0, 9.0),
        (8.667, 9.0),
        (8.667, 7.0),
        (10.0, 7.0),
    ],
];
/// Samples across one pixel, each way.
const FINE: usize = 4;

/// The outline as short straight lines.
fn flat(curve: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut out = vec![curve[0]];
    for (i, c) in curve[1..].as_chunks::<3>().0.iter().enumerate() {
        let from = curve[i * 3];
        for n in 1..=8 {
            let t = n as f32 / 8.0;
            let u = 1.0 - t;
            let mix = |a: f32, b: f32, c: f32, d: f32| {
                u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
            };
            out.push((
                mix(from.0, c[0].0, c[1].0, c[2].0),
                mix(from.1, c[0].1, c[1].1, c[2].1),
            ));
        }
    }
    out
}

/// Whether a point is in the mark: an odd number of its edges lie to the right.
fn inside(edges: &[Vec<(f32, f32)>], x: f32, y: f32) -> bool {
    edges
        .iter()
        .flat_map(|e| e.windows(2))
        .filter(|p| {
            let ((ax, ay), (bx, by)) = (p[0], p[1]);
            (ay > y) != (by > y) && x < ax + (y - ay) / (by - ay) * (bx - ax)
        })
        .count()
        % 2
        == 1
}

/// Whether the taskbar is light; the registry keeps the value in memory.
pub(super) fn light_taskbar() -> bool {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the names are NUL-terminated and `value` is valid for `size` bytes.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            ws!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            ws!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    r == 0 && value != 0
}

/// The icon in BGRA, with its AND mask all clear: the mark, or a dot while a game has the screen.
fn pixels(look: TrayIcon, light: bool) -> Vec<u8> {
    let plain = if light { [0x1B; 3] } else { [0xFF; 3] };
    let ([b, g, r], strength) = match look {
        TrayIcon::Idle | TrayIcon::Dot => (plain, 1.0),
        // The accent, dark enough to see on a light taskbar.
        TrayIcon::Active if light => ([0x71, 0x78, 0x00], 1.0),
        TrayIcon::Active => ([0xCE, 0xDA, 0x00], 1.0),
        TrayIcon::Paused => (plain, 0.5),
    };
    let edges = MARK.map(flat);
    let covers = |x: f32, y: f32| match look {
        TrayIcon::Dot => (x - 8.0).hypot(y - 8.0) <= 2.5,
        _ => inside(&edges, x, y),
    };
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);
    let step = 16.0 / (SIZE * FINE) as f32;
    let place = |pixel: usize, n: usize| ((pixel * FINE + n) as f32 + 0.5) * step;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let hits = (0..FINE * FINE)
                .filter(|n| covers(place(x, n % FINE), place(y, n / FINE)))
                .count();
            let a = hits as f32 / (FINE * FINE) as f32 * strength * 255.0;
            out.extend([b, g, r, a.round() as u8]);
        }
    }
    out
}

/// The mark as an icon for something light, such as a light taskbar, or dark.
pub(super) fn make_icon(look: TrayIcon, light: bool) -> Option<HICON> {
    let xor = pixels(look, light);
    let and = [0u8; SIZE * SIZE / 8];
    // SAFETY: the buffers hold exactly what a 32 by 32 icon with 32 bits per pixel needs, and live
    // for the call; a null name asks for this module.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        CreateIcon(
            Some(module.into()),
            SIZE as i32,
            SIZE as i32,
            1,
            32,
            and.as_ptr(),
            xor.as_ptr(),
        )
        .ok()
    }
}

pub(super) struct TrayIconState {
    added: bool,
    look: TrayIcon,
    icon: Option<HICON>,
    items: Vec<MenuItem>,
}

impl Default for TrayIconState {
    fn default() -> Self {
        Self {
            added: false,
            look: TrayIcon::Idle,
            icon: None,
            items: Vec::new(),
        }
    }
}

impl TrayIconState {
    fn data(&self, hwnd: HWND) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon.unwrap_or_default(),
            ..Default::default()
        };
        for (slot, c) in d.szTip.iter_mut().zip("Cay".encode_utf16()) {
            *slot = c;
        }
        d
    }

    fn apply(&mut self, hwnd: HWND, verb: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE) {
        let d = self.data(hwnd);
        // SAFETY: `d` is fully initialised and lives for the call.
        let _ = unsafe { Shell_NotifyIconW(verb, &d) };
    }

    fn replace_icon(&mut self) {
        let new = make_icon(self.look, light_taskbar());
        if let Some(old) = std::mem::replace(&mut self.icon, new) {
            // SAFETY: this type made the icon, and the shell keeps its own copy.
            let _ = unsafe { DestroyIcon(old) };
        }
    }

    pub fn set_look(&mut self, hwnd: HWND, look: TrayIcon) {
        self.look = look;
        if self.added {
            self.replace_icon();
            self.apply(hwnd, NIM_MODIFY);
        }
    }

    /// The first call adds the icon.
    pub fn set_menu(&mut self, hwnd: HWND, items: Vec<MenuItem>) {
        self.items = items;
        if !self.added {
            self.replace_icon();
            self.apply(hwnd, NIM_ADD);
            screen::listen(hwnd);
            self.added = true;
        }
    }

    /// Explorer restarted, or the taskbar may have changed colour.
    pub fn add_again(&mut self, hwnd: HWND) {
        if self.added {
            self.replace_icon();
            self.apply(hwnd, NIM_MODIFY);
            self.apply(hwnd, NIM_ADD);
            // Refused while Explorer still has it.
            screen::listen(hwnd);
        }
    }

    pub fn remove(&mut self, hwnd: HWND) {
        if self.added {
            self.apply(hwnd, NIM_DELETE);
            screen::stop(hwnd);
            self.added = false;
        }
    }

    /// The item chosen, if the event chose one. The menu's own loop runs until it closes; other
    /// threads keep working and their messages wait.
    pub fn on_event(&mut self, hwnd: HWND, event: u32) -> Option<u32> {
        match event {
            WM_LBUTTONUP => self.items.first().map(|i| i.id),
            WM_RBUTTONUP => self.show_menu(hwnd),
            _ => None,
        }
    }

    fn show_menu(&self, hwnd: HWND) -> Option<u32> {
        let mut at = POINT::default();
        // SAFETY: the menu is made and destroyed here, each label lives for its call, and Windows
        // needs the window in front or the menu never closes on a click elsewhere.
        unsafe {
            GetCursorPos(&mut at).ok()?;
            let menu = CreatePopupMenu().ok()?;
            for item in &self.items {
                let label: Vec<u16> = item.label.encode_utf16().chain([0]).collect();
                let flags = if item.checked {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, flags, item.id as usize, PCWSTR(label.as_ptr()));
            }
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY,
                at.x,
                at.y,
                None,
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            (chosen.0 > 0).then_some(chosen.0 as u32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(look: TrayIcon, x: usize, y: usize) -> u8 {
        pixels(look, false)[(y * SIZE + x) * 4 + 3]
    }

    #[test]
    fn the_mark_is_solid_with_a_cut_and_clear_corners() {
        assert_eq!(alpha(TrayIcon::Idle, 8, 17), 255);
        assert_eq!(alpha(TrayIcon::Idle, 22, 16), 0, "the cut");
        assert_eq!(alpha(TrayIcon::Idle, 0, 0), 0);
        assert_eq!(alpha(TrayIcon::Paused, 8, 17), 128);
        assert_eq!(alpha(TrayIcon::Dot, 16, 16), 255);
        assert_eq!(alpha(TrayIcon::Dot, 8, 17), 0);
    }

    #[test]
    fn the_icon_is_dark_on_a_light_taskbar() {
        assert_eq!(pixels(TrayIcon::Idle, true)[0], 0x1B);
        assert_eq!(pixels(TrayIcon::Idle, false)[0], 0xFF);
    }
}
