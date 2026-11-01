//! Win32 error codes and COM `HRESULT`s to `PlatformError`.

use cay_platform::PlatformError;
#[cfg(feature = "full")]
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE, E_NOTIMPL, REGDB_E_CLASSNOTREG,
};
#[cfg(feature = "full")]
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED};
#[cfg(feature = "full")]
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
    COPYENGINE_E_ACCESSDENIED_READONLY, COPYENGINE_E_PATH_NOT_FOUND_SRC,
    COPYENGINE_E_REQUIRES_ELEVATION, COPYENGINE_E_SHARING_VIOLATION_DEST,
    COPYENGINE_E_SHARING_VIOLATION_SRC,
};
#[cfg(feature = "full")]
use windows::core::HRESULT;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_CALL_NOT_IMPLEMENTED, ERROR_DIRECTORY,
    ERROR_ELEVATION_REQUIRED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER,
    ERROR_NOT_FOUND, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD,
    ERROR_SHARING_VIOLATION, GetLastError,
};

/// Maps a Win32 error code; anything without a closer variant is `Os(code)`.
pub(crate) fn from_win32(code: u32) -> PlatformError {
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_NAME | ERROR_DIRECTORY
        | ERROR_NOT_FOUND => PlatformError::NotFound,
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD | ERROR_ELEVATION_REQUIRED => {
            PlatformError::Denied
        }
        ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED => PlatformError::Unsupported,
        ERROR_BUSY | ERROR_SHARING_VIOLATION => PlatformError::Busy,
        other => PlatformError::Os(other.into()),
    }
}

/// Maps an HRESULT, from a `windows-sys` call or a COM `windows::core::Error`: a wrapped Win32
/// code (`0x8007xxxx`) as [`from_win32`] does, DXGI's not found and unsupported and the shell
/// copy engine's in-use, denied and not-found codes to their variants, a COM class or interface
/// this Windows build lacks to `Unsupported`, anything else to `Os(hresult)`.
#[cfg(feature = "full")]
pub(crate) fn from_hresult(hr: impl Into<HRESULT>) -> PlatformError {
    match hr.into() {
        DXGI_ERROR_NOT_FOUND | COPYENGINE_E_PATH_NOT_FOUND_SRC => PlatformError::NotFound,
        DXGI_ERROR_UNSUPPORTED
        | E_NOTIMPL
        | REGDB_E_CLASSNOTREG
        | CLASS_E_CLASSNOTAVAILABLE
        | E_NOINTERFACE => PlatformError::Unsupported,
        COPYENGINE_E_SHARING_VIOLATION_SRC | COPYENGINE_E_SHARING_VIOLATION_DEST => {
            PlatformError::Busy
        }
        COPYENGINE_E_ACCESS_DENIED_SRC
        | COPYENGINE_E_ACCESS_DENIED_DEST
        | COPYENGINE_E_ACCESSDENIED_READONLY
        | COPYENGINE_E_REQUIRES_ELEVATION => PlatformError::Denied,
        hr if (hr.0 as u32) >> 16 == 0x8007 => from_win32(hr.0 as u32 & 0xFFFF),
        hr => PlatformError::Os((hr.0 as u32).into()),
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

/// An argument Windows would refuse or Cay must not pass on: an interior NUL, `=` in a variable name,
/// a key no virtual-key code names, a control character in typed text or a point off the desktop.
pub(crate) const INVALID: PlatformError = PlatformError::Os(ERROR_INVALID_PARAMETER as i64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_map_to_their_variant() {
        assert_eq!(from_win32(ERROR_FILE_NOT_FOUND), PlatformError::NotFound);
        assert_eq!(from_win32(ERROR_DIRECTORY), PlatformError::NotFound);
        assert_eq!(from_win32(ERROR_NOT_FOUND), PlatformError::NotFound);
        assert_eq!(from_win32(ERROR_ACCESS_DENIED), PlatformError::Denied);
        assert_eq!(from_win32(ERROR_ELEVATION_REQUIRED), PlatformError::Denied);
        assert_eq!(from_win32(ERROR_NOT_SUPPORTED), PlatformError::Unsupported);
        assert_eq!(from_win32(ERROR_SHARING_VIOLATION), PlatformError::Busy);
        // ERROR_BAD_EXE_FORMAT has no closer variant.
        assert_eq!(from_win32(193), PlatformError::Os(193));
    }

    #[cfg(feature = "full")]
    #[test]
    fn hresults_and_io_errors_map_to_their_variant() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
        let map = |hr| from_hresult(windows::core::Error::from_hresult(hr));
        assert_eq!(map(DXGI_ERROR_NOT_FOUND), PlatformError::NotFound);
        assert_eq!(map(DXGI_ERROR_UNSUPPORTED), PlatformError::Unsupported);
        assert_eq!(map(E_NOTIMPL), PlatformError::Unsupported);
        // A file open elsewhere without delete sharing, as an editor holds it.
        assert_eq!(map(COPYENGINE_E_SHARING_VIOLATION_SRC), PlatformError::Busy);
        assert_eq!(map(COPYENGINE_E_ACCESS_DENIED_SRC), PlatformError::Denied);
        assert_eq!(
            map(COPYENGINE_E_PATH_NOT_FOUND_SRC),
            PlatformError::NotFound
        );
        // E_ACCESSDENIED wraps ERROR_ACCESS_DENIED.
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
        // The same codes as a `windows-sys` call returns them.
        assert_eq!(
            from_hresult(HRESULT(0x8007_0005_u32 as i32)),
            PlatformError::Denied
        );
        assert_eq!(from_hresult(E_FAIL), PlatformError::Os(0x8000_4005));
        // E_NOTFOUND (0x80070490), as Core Audio returns for an unknown endpoint id.
        assert_eq!(
            from_hresult(HRESULT(0x8007_0490_u32 as i32)),
            PlatformError::NotFound
        );
        // A COM class or interface this Windows build does not have.
        for hr in [
            REGDB_E_CLASSNOTREG,
            CLASS_E_CLASSNOTAVAILABLE,
            E_NOINTERFACE,
        ] {
            assert_eq!(map(hr), PlatformError::Unsupported, "{hr:?}");
        }
        let missing = std::io::Error::from_raw_os_error(ERROR_PATH_NOT_FOUND as i32);
        assert_eq!(from_io(&missing), PlatformError::NotFound);
        assert_eq!(from_io(&std::io::Error::other("x")), PlatformError::Os(0));
    }
}
