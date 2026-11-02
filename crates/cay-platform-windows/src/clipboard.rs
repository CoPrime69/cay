//! `Clipboard` on the Win32 clipboard (docs/architecture.md, "Windows backend").

use std::ptr::{copy_nonoverlapping, null_mut};
use std::thread::sleep;
use std::time::Duration;

use cay_platform::{ClipSnapshot, Clipboard, PlatformError, Result};
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};

use crate::error::last_error;

/// Another app may hold the clipboard for a moment.
const OPEN_TRIES: u32 = 20;
const OPEN_WAIT: Duration = Duration::from_millis(10);

/// [`Clipboard`] on `OpenClipboard`.
///
/// A snapshot holds text and a device-independent bitmap, the formats a user can see lost; anything
/// else on the clipboard, such as copied files, does not come back. `set_text` with `exclude_history`
/// adds the format that keeps it out of clipboard history and cloud sync.
#[derive(Debug, Default)]
pub struct WinClipboard;

impl WinClipboard {
    pub fn new() -> Self {
        Self
    }
}

/// The clipboard while it is open, which is closed on drop.
struct Open;

impl Open {
    fn new() -> Result<Open> {
        for _ in 0..OPEN_TRIES {
            // SAFETY: a null owner is allowed; the clipboard is closed on drop.
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                return Ok(Open);
            }
            sleep(OPEN_WAIT);
        }
        Err(PlatformError::Busy)
    }

    fn read(&self, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, and it owns the handle, which is only read while locked.
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return None;
            }
            let h: HGLOBAL = GetClipboardData(format);
            if h.is_null() {
                return None;
            }
            let p = GlobalLock(h);
            if p.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(p.cast::<u8>(), GlobalSize(h)).to_vec();
            GlobalUnlock(h);
            Some(bytes)
        }
    }

    fn write(&self, format: u32, bytes: &[u8]) -> Result<()> {
        // SAFETY: the block is at least as long as the copy, and it is unlocked before it is handed
        // over. The clipboard owns it after a successful set; on failure it is freed here.
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
            if h.is_null() {
                return Err(last_error());
            }
            let p = GlobalLock(h);
            if p.is_null() {
                let e = last_error();
                GlobalFree(h);
                return Err(e);
            }
            copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
            GlobalUnlock(h);
            if SetClipboardData(format, h as HANDLE).is_null() {
                let e = last_error();
                GlobalFree(h);
                return Err(e);
            }
        }
        Ok(())
    }

    fn empty(&self) -> Result<()> {
        // SAFETY: the clipboard is open.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(last_error());
        }
        Ok(())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: this value exists only while the clipboard is open on this thread.
        unsafe { CloseClipboard() };
    }
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn text_of(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|u| *u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

impl Clipboard for WinClipboard {
    fn save(&self) -> Result<ClipSnapshot> {
        let open = Open::new()?;
        Ok(ClipSnapshot {
            text: open.read(CF_UNICODETEXT.into()).map(|b| text_of(&b)),
            image: open.read(CF_DIB.into()),
        })
    }

    fn set_text(&self, s: &str, exclude_history: bool) -> Result<()> {
        let open = Open::new()?;
        open.empty()?;
        open.write(CF_UNICODETEXT.into(), &utf16_bytes(s))?;
        if exclude_history {
            let name: Vec<u16> = "ExcludeClipboardContentFromMonitorProcessing"
                .encode_utf16()
                .chain(Some(0))
                .collect();
            // SAFETY: `name` is NUL-terminated and outlives the call.
            let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
            if format == 0 {
                return Err(last_error());
            }
            open.write(format, &[0])?;
        }
        Ok(())
    }

    fn restore(&self, s: ClipSnapshot) -> Result<()> {
        let open = Open::new()?;
        open.empty()?;
        if let Some(t) = &s.text {
            open.write(CF_UNICODETEXT.into(), &utf16_bytes(t))?;
        }
        if let Some(i) = &s.image {
            open.write(CF_DIB.into(), i)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_survives_its_encoding_and_stops_at_the_terminator() {
        for s in ["", "plain", "नमस्ते ❤", "one\ntwo"] {
            assert_eq!(text_of(&utf16_bytes(s)), s);
        }
        let mut with_tail = utf16_bytes("cut");
        with_tail.extend(utf16_bytes("not this"));
        assert_eq!(text_of(&with_tail), "cut");
    }

    #[test]
    fn a_snapshot_prints_no_text() {
        let s = ClipSnapshot {
            text: Some("private".into()),
            image: None,
        };
        assert!(!format!("{s:?}").contains("private"));
    }

    /// Uses the real clipboard: it saves what is there and puts it back, but a copied file would not
    /// come back. Run by hand: `cargo test -p cay-platform-windows clipboard -- --ignored`.
    #[test]
    #[ignore = "touches the machine's real clipboard"]
    fn it_saves_sets_and_restores_the_real_clipboard() {
        let c = WinClipboard::new();
        let before = c.save().unwrap();
        c.set_text("cay clipboard test", true).unwrap();
        assert_eq!(
            c.save().unwrap().text.as_deref(),
            Some("cay clipboard test")
        );
        c.restore(before.clone()).unwrap();
        assert_eq!(c.save().unwrap().text, before.text);
    }
}
