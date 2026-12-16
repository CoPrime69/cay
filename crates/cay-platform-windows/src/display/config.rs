//! A `QueryDisplayConfig` result as plain data: the bytes a `Topology` holds, the mode it is in,
//! and whether a mode's displays are connected.

use std::mem::size_of;
use std::ptr;

use cay_platform::DisplayMode;
use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY,
};
use windows_sys::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE;

/// The first byte of a saved topology; another value is a format this build cannot read.
const VERSION: u8 = 1;
/// The version byte and the two counts.
const HEADER: usize = 1 + 4 + 4;

// The layouts the saved bytes copy, with no padding: 20 + 48 + 4 and 16 + 48.
const _: () = assert!(size_of::<DISPLAYCONFIG_PATH_INFO>() == 72);
const _: () = assert!(size_of::<DISPLAYCONFIG_MODE_INFO>() == 64);

/// A type copied to and from bytes as it is.
///
/// # Safety
///
/// The type has no padding, so every byte of a value is initialised, and every bit pattern is a
/// valid value.
unsafe trait Plain: Copy {}
// SAFETY: integers, `BOOL`s and `i32` enums only, laid out without padding (checked above);
// every union member is made of the same, and the largest one fills the union.
unsafe impl Plain for DISPLAYCONFIG_PATH_INFO {}
// SAFETY: as for DISPLAYCONFIG_PATH_INFO.
unsafe impl Plain for DISPLAYCONFIG_MODE_INFO {}

/// The paths and modes `QueryDisplayConfig` returned, in its order: each path names its modes by
/// index into `modes`.
pub(super) struct Config {
    pub paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    pub modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Config {
    /// The version, the path and mode counts (little-endian `u32`s), then the structs as Windows
    /// laid them out, so `SetDisplayConfig` gets back exactly what the query gave.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            HEADER
                + size_of::<DISPLAYCONFIG_PATH_INFO>() * self.paths.len()
                + size_of::<DISPLAYCONFIG_MODE_INFO>() * self.modes.len(),
        );
        out.push(VERSION);
        out.extend_from_slice(&(self.paths.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.modes.len() as u32).to_le_bytes());
        out.extend_from_slice(as_bytes(&self.paths));
        out.extend_from_slice(as_bytes(&self.modes));
        out
    }

    /// The config `to_bytes` wrote; `None` for any other bytes.
    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let (&version, rest) = b.split_first()?;
        if version != VERSION {
            return None;
        }
        let (paths, rest) = rest.split_first_chunk::<4>()?;
        let (modes, rest) = rest.split_first_chunk::<4>()?;
        let paths_len = size_of::<DISPLAYCONFIG_PATH_INFO>()
            .checked_mul(usize::try_from(u32::from_le_bytes(*paths)).ok()?)?;
        let modes_len = size_of::<DISPLAYCONFIG_MODE_INFO>()
            .checked_mul(usize::try_from(u32::from_le_bytes(*modes)).ok()?)?;
        if rest.len() != paths_len.checked_add(modes_len)? {
            return None;
        }
        let (paths, modes) = rest.split_at(paths_len);
        Some(Self {
            paths: from_bytes(paths),
            modes: from_bytes(modes),
        })
    }

    /// The mode of a config of all paths (`QDC_ALL_PATHS`); `None` when no path is active.
    ///
    /// Only internal panels on is `Internal`. Only external displays on is `External` when there
    /// is one, or when a connected panel is off. Otherwise (both on, or several displays on a PC
    /// with no panel) it is `Clone` when every display shows the same desktop rectangle (its
    /// source mode's position and size) and `Extend` otherwise, so a desktop shown on two
    /// displays and extended onto a third is `Extend`.
    pub fn mode(&self) -> Option<DisplayMode> {
        let active: Vec<_> = self.paths.iter().filter(|p| is_active(p)).collect();
        let internal = active
            .iter()
            .filter(|p| is_internal(p.targetInfo.outputTechnology))
            .count();
        let panel_connected = self.paths.iter().any(|p| {
            p.targetInfo.targetAvailable != 0 && is_internal(p.targetInfo.outputTechnology)
        });
        Some(match internal {
            _ if active.is_empty() => return None,
            n if n == active.len() => DisplayMode::Internal,
            0 if panel_connected || active.len() == 1 => DisplayMode::External,
            _ => {
                let desktops: Vec<_> = active.iter().map(|p| self.desktop(p)).collect();
                if desktops[0].is_some() && desktops.iter().all(|d| *d == desktops[0]) {
                    DisplayMode::Clone
                } else {
                    DisplayMode::Extend
                }
            }
        })
    }

    /// Whether the displays `m` needs are connected, in a config of all paths
    /// (`QDC_ALL_PATHS`): an internal panel for `Internal`, an external display for `External`,
    /// and two displays, one of them external, for `Clone` and `Extend`.
    pub fn can_show(&self, m: DisplayMode) -> bool {
        let mut targets: Vec<_> = self
            .paths
            .iter()
            .filter(|p| p.targetInfo.targetAvailable != 0)
            .map(|p| {
                let t = &p.targetInfo;
                let luid = (t.adapterId.LowPart, t.adapterId.HighPart);
                (luid, t.id, is_internal(t.outputTechnology))
            })
            .collect();
        // QDC_ALL_PATHS lists each target once for every source that can drive it.
        targets.sort_unstable();
        targets.dedup();
        let internal = targets.iter().any(|t| t.2);
        let external = targets.iter().filter(|t| !t.2).count();
        match m {
            DisplayMode::Internal => internal,
            DisplayMode::External => external > 0,
            DisplayMode::Clone | DisplayMode::Extend => external > 1 || (internal && external > 0),
        }
    }

    /// The top-left corner of the desktop each built-in panel shows, which no two screens share
    /// unless they show the same picture.
    pub fn panel_corners(&self) -> Vec<(i32, i32)> {
        let on = |p: &&DISPLAYCONFIG_PATH_INFO| {
            is_active(p) && is_internal(p.targetInfo.outputTechnology)
        };
        let desktops = self.paths.iter().filter(on).filter_map(|p| self.desktop(p));
        desktops.map(|(x, y, ..)| (x, y)).collect()
    }

    /// The desktop rectangle a path shows (its source mode's position and size).
    fn desktop(&self, p: &DISPLAYCONFIG_PATH_INFO) -> Option<(i32, i32, u32, u32)> {
        // SAFETY: without QDC_VIRTUAL_MODE_AWARE the union is the plain mode index; every
        // bit pattern is a valid u32.
        let i = unsafe { p.sourceInfo.Anonymous.modeInfoIdx };
        let m = self.modes.get(usize::try_from(i).ok()?)?;
        if m.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            return None;
        }
        // SAFETY: `infoType` says the union holds a source mode; it is plain integers.
        let s = unsafe { m.Anonymous.sourceMode };
        Some((s.position.x, s.position.y, s.width, s.height))
    }
}

fn is_active(p: &DISPLAYCONFIG_PATH_INFO) -> bool {
    p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0
}

/// A laptop's or tablet's own panel.
fn is_internal(t: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    matches!(
        t,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
            | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
    )
}

fn as_bytes<T: Plain>(v: &[T]) -> &[u8] {
    // SAFETY: `Plain` types have no padding, so all `size_of_val(v)` bytes are initialised; the
    // slice borrows `v`.
    unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), size_of_val(v)) }
}

/// `b` as whole `T`s; the caller passes a multiple of `size_of::<T>()` bytes.
fn from_bytes<T: Plain>(b: &[u8]) -> Vec<T> {
    b.chunks_exact(size_of::<T>())
        // SAFETY: each chunk holds `size_of::<T>()` bytes, read unaligned, and every bit pattern
        // is a valid `T`.
        .map(|c| unsafe { ptr::read_unaligned(c.as_ptr().cast::<T>()) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Devices::Display::DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;

    /// A fixture's bytes: hex digits, with `#` comments and whitespace ignored.
    fn fixture(text: &str) -> Config {
        let hex: Vec<u8> = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or_default())
            .flat_map(|l| l.bytes().filter(|b| !b.is_ascii_whitespace()))
            .collect();
        let (pairs, odd) = hex.as_chunks::<2>();
        assert!(odd.is_empty(), "an odd number of hex digits");
        let bytes: Vec<u8> = pairs
            .iter()
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
            .collect();
        Config::from_bytes(&bytes).expect("a fixture in the saved format")
    }

    #[test]
    fn bytes_round_trip() {
        let c = fixture(CLONE);
        let again = Config::from_bytes(&c.to_bytes()).unwrap();
        assert_eq!(again.to_bytes(), c.to_bytes());
        assert_eq!(again.paths.len(), c.paths.len());
        assert_eq!(again.modes.len(), c.modes.len());
    }

    #[test]
    fn other_bytes_are_refused() {
        let good = fixture(CLONE).to_bytes();
        assert!(Config::from_bytes(&[]).is_none());
        // Another version.
        let mut b = good.clone();
        b[0] = 2;
        assert!(Config::from_bytes(&b).is_none());
        // Cut short, or one byte too many.
        assert!(Config::from_bytes(&good[..good.len() - 1]).is_none());
        let mut b = good.clone();
        b.push(0);
        assert!(Config::from_bytes(&b).is_none());
        // Counts that overflow the length.
        let mut b = good;
        b[1..5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Config::from_bytes(&b).is_none());
        // The fake's one-byte topology.
        assert!(Config::from_bytes(&[1]).is_none());
    }

    const CLONE: &str = include_str!("../../tests/fixtures/display-clone.txt");
    const EXTEND: &str = include_str!("../../tests/fixtures/display-extend.txt");
    const INTERNAL: &str = include_str!("../../tests/fixtures/display-internal.txt");
    const EXTERNAL: &str = include_str!("../../tests/fixtures/display-external.txt");
    const ALL_PATHS: &str = include_str!("../../tests/fixtures/display-all-paths.txt");

    #[test]
    fn each_recorded_topology_has_its_mode() {
        for (text, mode) in [
            (CLONE, DisplayMode::Clone),
            (EXTEND, DisplayMode::Extend),
            (INTERNAL, DisplayMode::Internal),
            (EXTERNAL, DisplayMode::External),
        ] {
            assert_eq!(fixture(text).mode(), Some(mode));
        }
    }

    #[test]
    fn no_active_path_has_no_mode() {
        let mut c = fixture(EXTEND);
        for p in &mut c.paths {
            p.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
        }
        assert_eq!(c.mode(), None);
        c.paths.clear();
        assert_eq!(c.mode(), None);
    }

    #[test]
    fn a_path_without_a_source_mode_is_not_a_clone() {
        let mut c = fixture(CLONE);
        c.paths[1].sourceInfo.Anonymous.modeInfoIdx = u32::MAX;
        assert_eq!(c.mode(), Some(DisplayMode::Extend));
        // Both paths without a source mode, or both pointing at a target mode (mode 0).
        for i in [u32::MAX, 0] {
            for p in &mut c.paths {
                p.sourceInfo.Anonymous.modeInfoIdx = i;
            }
            assert_eq!(c.mode(), Some(DisplayMode::Extend), "{i}");
        }
    }

    #[test]
    fn an_embedded_panel_is_internal() {
        for t in [
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
        ] {
            let mut c = fixture(INTERNAL);
            c.paths[0].targetInfo.outputTechnology = t;
            assert_eq!(c.mode(), Some(DisplayMode::Internal), "{t}");
        }
    }

    #[test]
    fn every_path_of_a_config_gives_the_mode_of_its_active_ones() {
        assert_eq!(fixture(ALL_PATHS).mode(), Some(DisplayMode::External));
    }

    #[test]
    fn a_pc_without_a_panel_is_clone_or_extend() {
        for (text, panel, mode) in [
            (CLONE, 1, DisplayMode::Clone),
            (EXTEND, 0, DisplayMode::Extend),
        ] {
            let mut c = fixture(text);
            c.paths[panel].targetInfo.outputTechnology = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
            assert_eq!(c.mode(), Some(mode));
        }
    }

    #[test]
    fn a_laptop_with_its_panel_off_is_external() {
        let mut c = fixture(EXTEND);
        let mut panel = c.paths[0];
        panel.flags &= !DISPLAYCONFIG_PATH_ACTIVE;
        // Two monitors extended, and the panel connected but off.
        c.paths[0].targetInfo.outputTechnology = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
        c.paths.push(panel);
        assert_eq!(c.mode(), Some(DisplayMode::External));
        // A panel that is not connected (a closed lid) leaves the two monitors extended.
        c.paths.last_mut().unwrap().targetInfo.targetAvailable = 0;
        assert_eq!(c.mode(), Some(DisplayMode::Extend));
    }

    #[test]
    fn a_panel_and_a_monitor_can_show_every_mode() {
        let all = fixture(ALL_PATHS);
        for m in [
            DisplayMode::Clone,
            DisplayMode::Extend,
            DisplayMode::Internal,
            DisplayMode::External,
        ] {
            assert!(all.can_show(m), "{m:?}");
        }
    }

    #[test]
    fn one_display_can_show_only_its_own_mode() {
        let mut panel_only = fixture(ALL_PATHS);
        panel_only
            .paths
            .retain(|p| is_internal(p.targetInfo.outputTechnology));
        assert!(panel_only.can_show(DisplayMode::Internal));
        for m in [
            DisplayMode::Clone,
            DisplayMode::Extend,
            DisplayMode::External,
        ] {
            assert!(!panel_only.can_show(m), "{m:?}");
        }
        let mut monitor_only = fixture(ALL_PATHS);
        monitor_only
            .paths
            .retain(|p| !is_internal(p.targetInfo.outputTechnology));
        assert!(monitor_only.can_show(DisplayMode::External));
        assert!(!monitor_only.can_show(DisplayMode::Internal));
        assert!(!monitor_only.can_show(DisplayMode::Extend));
    }

    #[test]
    fn a_disconnected_monitor_does_not_count() {
        let mut all = fixture(ALL_PATHS);
        for p in &mut all.paths {
            if !is_internal(p.targetInfo.outputTechnology) {
                p.targetInfo.targetAvailable = 0;
            }
        }
        assert!(all.can_show(DisplayMode::Internal));
        assert!(!all.can_show(DisplayMode::Extend));
        assert!(!all.can_show(DisplayMode::External));
    }
}
