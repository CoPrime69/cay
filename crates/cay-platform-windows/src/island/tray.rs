//! The tray icon, drawn at run time as one solid shape, and its menu.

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

use super::WM_TRAY;

const SIZE: usize = 32;

/// Explorer's message that it restarted and every tray icon must be added again.
pub(super) fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is static.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

/// A filled rounded square in BGRA, with its AND mask all clear.
fn pixels(look: TrayIcon) -> Vec<u8> {
    let (b, g, r, a): (u8, u8, u8, u8) = match look {
        TrayIcon::Idle => (0x80, 0x78, 0x70, 0xff),
        TrayIcon::Active => (0xc0, 0x67, 0x00, 0xff),
        TrayIcon::Paused => (0x40, 0x3c, 0x38, 0x80),
        TrayIcon::Dot => (0x00, 0xa0, 0xc8, 0xff),
    };
    let mut out = Vec::with_capacity(SIZE * SIZE * 4);
    let radius = 7i32;
    for y in 0..SIZE as i32 {
        for x in 0..SIZE as i32 {
            let last = SIZE as i32 - 1;
            let dx = (radius - x).max(x - (last - radius)).max(0);
            let dy = (radius - y).max(y - (last - radius)).max(0);
            if dx * dx + dy * dy <= radius * radius {
                out.extend([b, g, r, a]);
            } else {
                out.extend([0, 0, 0, 0]);
            }
        }
    }
    out
}

fn make_icon(look: TrayIcon) -> Option<HICON> {
    let xor = pixels(look);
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
        let new = make_icon(self.look);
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
            self.added = true;
        }
    }

    /// Explorer restarted.
    pub fn add_again(&mut self, hwnd: HWND) {
        if self.added {
            self.apply(hwnd, NIM_ADD);
        }
    }

    pub fn remove(&mut self, hwnd: HWND) {
        if self.added {
            self.apply(hwnd, NIM_DELETE);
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
