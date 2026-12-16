//! Settings of Windows' own that Cay changes for the user: whether it starts with Windows, in the
//! current user's Run key, which needs no admin and shows among Task Manager's startup apps.

use std::path::Path;

use cay_platform::{PlatformError, Result, Settings};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::core::PCWSTR;
use windows_sys::w;

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub struct WinSettings;

impl Settings for WinSettings {
    fn set_gpu_preference(&self, _: &Path) -> Result<()> {
        Err(PlatformError::Unsupported)
    }

    fn autostart(&self, on: bool) -> Result<()> {
        let exe = std::env::current_exe().map_err(|_| PlatformError::NotFound)?;
        set(RUN, on.then_some(exe.as_path()))
    }

    fn autostarts(&self) -> Result<bool> {
        is_set(RUN)
    }
}

/// Writes or removes the value "Cay" of a key. The path is quoted, since a space in it would otherwise
/// end the program's name.
fn set(key: PCWSTR, exe: Option<&Path>) -> Result<()> {
    let Some(exe) = exe else {
        // SAFETY: both names are NUL-terminated.
        let code = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, w!("Cay")) };
        return done(if code == ERROR_FILE_NOT_FOUND {
            ERROR_SUCCESS
        } else {
            code
        });
    };
    let line: Vec<u16> = format!("\"{}\"\0", exe.display()).encode_utf16().collect();
    // SAFETY: the names and `line` are NUL-terminated, and `line` is as long as the call is told.
    done(unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key,
            w!("Cay"),
            REG_SZ,
            line.as_ptr().cast(),
            (line.len() * 2) as u32,
        )
    })
}

fn is_set(key: PCWSTR) -> Result<bool> {
    // SAFETY: the names are NUL-terminated; null out-pointers ask only whether the value is there.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            w!("Cay"),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    done(code).map(|()| true)
}

fn done(code: u32) -> Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(crate::error::from_win32(code))
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    use super::*;

    /// A key of its own, so a test never changes what starts with this PC.
    #[test]
    fn it_is_written_read_and_removed() {
        let key = w!("Software\\CayTest\\Run");
        assert_eq!(is_set(key), Ok(false));
        set(key, Some(Path::new("C:\\Some folder\\cay.exe"))).unwrap();
        assert_eq!(is_set(key), Ok(true));
        set(key, None).unwrap();
        set(key, None).unwrap();
        assert_eq!(is_set(key), Ok(false));
        // SAFETY: the name is NUL-terminated, and only this test uses the key.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, w!("Software\\CayTest")) };
    }
}
