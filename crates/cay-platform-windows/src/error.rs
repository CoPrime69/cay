//! Win32 error codes and COM `HRESULT`s to `PlatformError`.

use cay_platform::PlatformError;
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DIRECTORY,
    ERROR_ELEVATION_REQUIRED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER,
    ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD, ERROR_SHARING_VIOLATION,
    GetLastError,
};

/// Maps a Win32 error code; anything without a closer variant is `Os(code)`.
pub(crate) fn from_win32(code: u32) -> PlatformError {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_NAME | ERROR_DIRECTORY => {
            PlatformError::NotFound
        }
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD | ERROR_ELEVATION_REQUIRED => {
            PlatformError::Denied
        }
        ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED => PlatformError::Unsupported,
        ERROR_BUSY | ERROR_SHARING_VIOLATION => PlatformError::Busy,
        other => PlatformError::Os(other.into()),
    }
}

/// Maps a COM error: a wrapped Win32 code (`0x8007xxxx`) as [`from_win32`] does, DXGI's not
/// found and unsupported to their variants, anything else to `Os(hresult)`.
pub(crate) fn from_hresult(e: windows::core::Error) -> PlatformError {
    match e.code() {
        DXGI_ERROR_NOT_FOUND => PlatformError::NotFound,
        DXGI_ERROR_UNSUPPORTED | E_NOTIMPL => PlatformError::Unsupported,
        hr if (hr.0 as u32) >> 16 == 0x8007 => from_win32(hr.0 as u32 & 0xFFFF),
        hr => PlatformError::Os((hr.0 as u32).into()),
    }
}

/// The calling thread's last Win32 error, mapped.
pub(crate) fn last_error() -> PlatformError {
    // SAFETY: GetLastError only reads the calling thread's error value.
    from_win32(unsafe { GetLastError() })
}

/// An argument Windows would refuse: an interior NUL, `=` in a variable name, or a hotkey whose key
/// no virtual-key code names.
pub(crate) const INVALID: PlatformError = PlatformError::Os(ERROR_INVALID_PARAMETER as i64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_their_variant() {
        assert_eq!(from_win32(ERROR_FILE_NOT_FOUND), PlatformError::NotFound);
        assert_eq!(from_win32(ERROR_DIRECTORY), PlatformError::NotFound);
        assert_eq!(from_win32(ERROR_ACCESS_DENIED), PlatformError::Denied);
        assert_eq!(from_win32(ERROR_ELEVATION_REQUIRED), PlatformError::Denied);
        assert_eq!(from_win32(ERROR_NOT_SUPPORTED), PlatformError::Unsupported);
        assert_eq!(from_win32(ERROR_SHARING_VIOLATION), PlatformError::Busy);
        // ERROR_BAD_EXE_FORMAT has no closer variant.
        assert_eq!(from_win32(193), PlatformError::Os(193));
    }

    #[test]
    fn hresults_map_to_their_variant() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
        let map = |hr| from_hresult(windows::core::Error::from_hresult(hr));
        assert_eq!(map(DXGI_ERROR_NOT_FOUND), PlatformError::NotFound);
        assert_eq!(map(DXGI_ERROR_UNSUPPORTED), PlatformError::Unsupported);
        assert_eq!(map(E_NOTIMPL), PlatformError::Unsupported);
        // E_ACCESSDENIED wraps ERROR_ACCESS_DENIED.
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
    }
}
