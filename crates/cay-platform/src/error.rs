use std::fmt;

/// Result of every fallible platform call.
pub type Result<T> = std::result::Result<T, PlatformError>;

/// Why a platform call failed; never retried by this crate, mapped by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformError {
    /// This OS or build cannot do it; the caller checks `capabilities()` first.
    Unsupported,
    /// The OS needs the user's consent first (Linux portals later).
    NeedsConsent,
    /// The OS refused, for example an elevated target window.
    Denied,
    /// The window, element, process, device or item does not exist.
    NotFound,
    /// The resource is held by someone else; a skill's `check()` may retry once.
    Busy,
    /// Any other OS failure, as its numeric code (HRESULT or Win32 error); never a path or a name.
    Os(i64),
    /// A call that needs the `input` lock ran without its proof; raised only in debug builds.
    NoLock,
    /// The caller stopped the call partway, for example `type_text`'s `between` hook on a stop
    /// or when the user starts typing.
    Cancelled,
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("unsupported"),
            Self::NeedsConsent => f.write_str("needs consent"),
            Self::Denied => f.write_str("denied"),
            Self::NotFound => f.write_str("not found"),
            Self::Busy => f.write_str("busy"),
            Self::Os(code) => write!(f, "os error {code}"),
            Self::NoLock => f.write_str("input lock not held"),
            Self::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for PlatformError {}
