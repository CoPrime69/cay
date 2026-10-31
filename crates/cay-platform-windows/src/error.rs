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
}
