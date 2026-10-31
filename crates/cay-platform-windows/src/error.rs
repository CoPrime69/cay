//! Win32 error codes to `PlatformError`.

use cay_platform::PlatformError;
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

/// Maps an HRESULT: a wrapped Win32 code as `from_win32`, any other failure as `Os(hr)`.
pub(crate) fn from_hresult(hr: i32) -> PlatformError {
    // FACILITY_WIN32 (7) with the failure bit: 0x8007_NNNN wraps Win32 code NNNN.
    if (hr as u32) & 0xFFFF_0000 == 0x8007_0000 {
        from_win32(hr as u32 & 0xFFFF)
    } else {
        PlatformError::Os(hr.into())
    }
}

/// Maps an `std::io` error by its OS code; one without a code is `Os(0)`.
pub(crate) fn from_io(e: &std::io::Error) -> PlatformError {
    e.raw_os_error()
        .map_or(PlatformError::Os(0), |code| from_win32(code as u32))
}

/// The calling thread's last Win32 error, mapped.
pub(crate) fn last_error() -> PlatformError {
    // SAFETY: GetLastError only reads the calling thread's error value.
    from_win32(unsafe { GetLastError() })
}

/// An argument Windows would refuse: an interior NUL, or `=` in a variable name.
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
    fn hresults_and_io_errors_map_through_their_win32_code() {
        // HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED), and E_FAIL, which wraps no Win32 code.
        assert_eq!(from_hresult(0x8007_0005_u32 as i32), PlatformError::Denied);
        assert_eq!(
            from_hresult(0x8000_4005_u32 as i32),
            PlatformError::Os(0x8000_4005_u32 as i32 as i64)
        );
        let missing = std::io::Error::from_raw_os_error(ERROR_PATH_NOT_FOUND as i32);
        assert_eq!(from_io(&missing), PlatformError::NotFound);
        assert_eq!(from_io(&std::io::Error::other("x")), PlatformError::Os(0));
    }
}
