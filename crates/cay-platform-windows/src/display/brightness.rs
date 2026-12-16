//! The built-in panel's brightness, through the panel driver. An external monitor has no such device.

use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{PlatformError, Result};
use windows_sys::Win32::Devices::Display::{
    DISPLAY_BRIGHTNESS, DISPLAYPOLICY_AC, DISPLAYPOLICY_DC, IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
    IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use crate::error::from_win32;

/// How long a new level may take to show.
const SETTLES: Duration = Duration::from_secs(1);
const SIZE: u32 = size_of::<DISPLAY_BRIGHTNESS>() as u32;

struct Panel(HANDLE);

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle and closes it once.
        unsafe { CloseHandle(self.0) };
    }
}

/// No panel, and a driver that cannot change its brightness, are the same to a caller.
fn failed() -> PlatformError {
    // SAFETY: reads this thread's last error.
    match unsafe { GetLastError() } {
        ERROR_FILE_NOT_FOUND | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => {
            PlatformError::Unsupported
        }
        code => from_win32(code),
    }
}

fn panel() -> Result<Panel> {
    let name: Vec<u16> = "\\\\.\\LCD\0".encode_utf16().collect();
    // SAFETY: the name is NUL-terminated and outlives the call; the optional pointers may be null.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(failed());
    }
    Ok(Panel(h))
}

pub(super) fn get() -> Result<u8> {
    let p = panel()?;
    let mut b = DISPLAY_BRIGHTNESS::default();
    let mut n = 0;
    // SAFETY: `b` and `n` are live, and the size given is `b`'s.
    let ok = unsafe {
        DeviceIoControl(
            p.0,
            IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
            ptr::null(),
            0,
            (&raw mut b).cast(),
            SIZE,
            &mut n,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(failed());
    }
    Ok(in_use(&b))
}

/// The level for the power source in use, as the driver's policy names it.
fn in_use(b: &DISPLAY_BRIGHTNESS) -> u8 {
    if u32::from(b.ucDisplayPolicy) == DISPLAYPOLICY_DC {
        b.ucDCBrightness
    } else {
        b.ucACBrightness
    }
}

/// Sets both levels, so the screen does not jump back when the charger goes in or out.
pub(super) fn set(percent: u8) -> Result<()> {
    let p = panel()?;
    let b = DISPLAY_BRIGHTNESS {
        ucDisplayPolicy: (DISPLAYPOLICY_AC | DISPLAYPOLICY_DC) as u8,
        ucACBrightness: percent,
        ucDCBrightness: percent,
    };
    let mut n = 0;
    // SAFETY: as in `get`; the driver only reads `b`.
    let ok = unsafe {
        DeviceIoControl(
            p.0,
            IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
            (&raw const b).cast(),
            SIZE,
            ptr::null_mut(),
            0,
            &mut n,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(failed());
    }
    // The driver takes the level at once and shows it a little later. One that never does is for the
    // caller's own read to find.
    let until = Instant::now() + SETTLES;
    while get()? != percent && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_is_the_one_for_the_power_in_use() {
        let b = |policy: u32| DISPLAY_BRIGHTNESS {
            ucDisplayPolicy: policy as u8,
            ucACBrightness: 80,
            ucDCBrightness: 40,
        };
        assert_eq!(in_use(&b(DISPLAYPOLICY_AC)), 80);
        assert_eq!(in_use(&b(DISPLAYPOLICY_DC)), 40);
        assert_eq!(in_use(&b(DISPLAYPOLICY_AC | DISPLAYPOLICY_DC)), 80);
    }
}
