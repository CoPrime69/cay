//! `Display` on the Win32 display configuration API (docs/architecture.md, "Windows backend").

mod brightness;
mod config;

use std::ptr;

use cay_platform::{Display, DisplayMode, PlatformError, Result, Topology};
use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, GetDisplayConfigBufferSizes, QDC_ALL_PATHS,
    QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig, SDC_ALLOW_CHANGES,
    SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_CLONE, SDC_TOPOLOGY_EXTEND,
    SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
    SET_DISPLAY_CONFIG_FLAGS, SetDisplayConfig,
};
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};

use crate::error::{INVALID, from_win32};
use config::Config;

/// Queries a topology change can interrupt before one is given up (est.).
const QUERY_TRIES: usize = 3;

/// [`Display`] on `QueryDisplayConfig` and `SetDisplayConfig`.
///
/// - `topology` saves the active paths and their modes as `QueryDisplayConfig` returns them;
///   `set_topology` hands those back to `SetDisplayConfig` (`SDC_USE_SUPPLIED_DISPLAY_CONFIG`,
///   saved to the display database like any other change, and with `SDC_ALLOW_CHANGES` so
///   Windows may adjust a mode that no longer fits rather than refuse), so an undo or an
///   auto-revert puts back the same displays, arrangement, resolution and refresh rate, or the
///   nearest Windows can show; success does not say which, so a caller that needs the exact
///   one compares `topology` afterwards. Bytes it did not write are
///   `Os(ERROR_INVALID_PARAMETER)`. Adapter ids change when Windows restarts, so a topology
///   saved before a restart may no longer apply.
/// - `mode` reads all paths: only the built-in panel on is `Internal`; only external displays
///   on is `External` when the panel is connected but off, or when one display is on; otherwise
///   all showing one desktop is `Clone` and anything else `Extend`, so a PC with no panel and
///   two monitors is `Clone` or `Extend`. `NotFound` when no display is on.
/// - `set_mode` is Win+P: `SetDisplayConfig` with `SDC_APPLY` and the mode's `SDC_TOPOLOGY_*`
///   flag, which needs no admin. A mode whose displays are not connected (any mode but
///   `Internal` with only the panel) is `NotFound`, checked on all paths first.
/// - Every call is `Unsupported` in a remote session (`SM_REMOTESESSION`), whose displays are
///   the remote client's. A process without access to the console session gets
///   `ERROR_ACCESS_DENIED` from Windows, which is `Denied`.
///
/// The calls are plain user32 functions, so any thread may make them. Nothing here reads a
/// monitor's name or EDID.
#[derive(Debug)]
pub struct WinDisplay {
    remote: fn() -> bool,
}

impl Default for WinDisplay {
    fn default() -> Self {
        Self {
            remote: remote_session,
        }
    }
}

impl WinDisplay {
    fn local(&self) -> Result<()> {
        if (self.remote)() {
            return Err(PlatformError::Unsupported);
        }
        Ok(())
    }
}

impl Display for WinDisplay {
    fn topology(&self) -> Result<Topology> {
        self.local()?;
        Ok(Topology(query(QDC_ONLY_ACTIVE_PATHS)?.to_bytes()))
    }

    fn set_topology(&self, t: Topology) -> Result<()> {
        self.local()?;
        let c = Config::from_bytes(&t.0).ok_or(INVALID)?;
        apply(
            &c.paths,
            &c.modes,
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE,
        )
    }

    fn mode(&self) -> Result<DisplayMode> {
        self.local()?;
        // All paths, so a connected panel that is off is seen.
        query(QDC_ALL_PATHS)?.mode().ok_or(PlatformError::NotFound)
    }

    fn set_mode(&self, m: DisplayMode) -> Result<()> {
        self.local()?;
        if !query(QDC_ALL_PATHS)?.can_show(m) {
            return Err(PlatformError::NotFound);
        }
        let topology = match m {
            DisplayMode::Clone => SDC_TOPOLOGY_CLONE,
            DisplayMode::Extend => SDC_TOPOLOGY_EXTEND,
            DisplayMode::Internal => SDC_TOPOLOGY_INTERNAL,
            DisplayMode::External => SDC_TOPOLOGY_EXTERNAL,
        };
        apply(&[], &[], SDC_APPLY | topology)
    }

    fn brightness(&self) -> Result<u8> {
        self.local()?;
        brightness::get()
    }

    fn set_brightness(&self, percent: u8) -> Result<()> {
        self.local()?;
        brightness::set(percent.min(100))
    }
}

/// Where on the desktop the built-in panels are.
pub(crate) fn panel_corners() -> Result<Vec<(i32, i32)>> {
    Ok(query(QDC_ONLY_ACTIVE_PATHS)?.panel_corners())
}

fn remote_session() -> bool {
    // SAFETY: GetSystemMetrics only reads a system value.
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

/// The paths and modes for `flags`. The sizes are read first; a topology change between the two
/// calls makes the query `ERROR_INSUFFICIENT_BUFFER`, and it is asked again.
fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Config> {
    for _ in 0..QUERY_TRIES {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        // SAFETY: both pointers are to live u32s.
        check(unsafe { GetDisplayConfigBufferSizes(flags, &mut n_paths, &mut n_modes) })?;
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        // SAFETY: each array holds as many elements as its count says, and the counts are live;
        // the topology id is null, as it must be without QDC_DATABASE_CURRENT.
        let code = unsafe {
            QueryDisplayConfig(
                flags,
                &mut n_paths,
                paths.as_mut_ptr(),
                &mut n_modes,
                modes.as_mut_ptr(),
                ptr::null_mut(),
            )
        };
        if code == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        check(code)?;
        paths.truncate(n_paths as usize);
        modes.truncate(n_modes as usize);
        return Ok(Config { paths, modes });
    }
    Err(from_win32(ERROR_INSUFFICIENT_BUFFER))
}

/// `SetDisplayConfig`; empty arrays are passed as null, as the topology flags require.
fn apply(
    paths: &[DISPLAYCONFIG_PATH_INFO],
    modes: &[DISPLAYCONFIG_MODE_INFO],
    flags: SET_DISPLAY_CONFIG_FLAGS,
) -> Result<()> {
    // SAFETY: each pointer is null with a count of 0 or points to that many elements, which
    // SetDisplayConfig only reads.
    let code = unsafe {
        SetDisplayConfig(
            paths.len() as u32,
            ptr_or_null(paths),
            modes.len() as u32,
            ptr_or_null(modes),
            flags,
        )
    };
    // The function returns its Win32 error code as a LONG.
    check(code as u32)
}

fn ptr_or_null<T>(v: &[T]) -> *const T {
    if v.is_empty() {
        ptr::null()
    } else {
        v.as_ptr()
    }
}

fn check(code: u32) -> Result<()> {
    match code {
        ERROR_SUCCESS => Ok(()),
        code => Err(from_win32(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_GEN_FAILURE, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };

    #[test]
    fn a_remote_session_is_refused_before_any_call() {
        let d = WinDisplay { remote: || true };
        assert_eq!(d.topology(), Err(PlatformError::Unsupported));
        assert_eq!(d.mode(), Err(PlatformError::Unsupported));
        assert_eq!(
            d.set_mode(DisplayMode::Extend),
            Err(PlatformError::Unsupported)
        );
        // Bytes that would otherwise be refused as invalid show the check comes first.
        assert_eq!(
            d.set_topology(Topology(vec![0xFF])),
            Err(PlatformError::Unsupported)
        );
    }

    #[test]
    fn bytes_it_did_not_write_are_invalid() {
        let d = WinDisplay { remote: || false };
        for bytes in [vec![], vec![2], vec![1, 0, 0]] {
            assert_eq!(d.set_topology(Topology(bytes)), Err(INVALID));
        }
    }

    #[test]
    fn display_config_errors_map_through_error_rs() {
        assert_eq!(check(ERROR_SUCCESS), Ok(()));
        // No console access, or a remote desktop Windows itself refuses.
        assert_eq!(check(ERROR_ACCESS_DENIED), Err(PlatformError::Denied));
        // A driver that is not WDDM.
        assert_eq!(check(ERROR_NOT_SUPPORTED), Err(PlatformError::Unsupported));
        // What some drivers return for a mode they cannot set; it reaches the caller as it is.
        assert_eq!(check(ERROR_GEN_FAILURE), Err(PlatformError::Os(31)));
        assert_eq!(check(ERROR_INVALID_PARAMETER), Err(INVALID));
        // ERROR_BAD_CONFIGURATION: no workable modes for the paths given.
        assert_eq!(check(1610), Err(PlatformError::Os(1610)));
    }

    /// Prints this machine's active and all paths in the fixture format (hex of the saved
    /// bytes), read-only: `cargo test -p cay-platform-windows --lib -- --ignored --nocapture
    /// prints_this_machines_config`. Replace the adapter LUIDs before committing a fixture.
    #[test]
    #[ignore = "prints a fixture"]
    fn prints_this_machines_config() {
        for (name, flags) in [("active", QDC_ONLY_ACTIVE_PATHS), ("all", QDC_ALL_PATHS)] {
            let c = query(flags).unwrap();
            let hex: String = c.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
            println!(
                "{name}: {} paths, {} modes\n{hex}",
                c.paths.len(),
                c.modes.len()
            );
        }
    }
}
