//! `WinDisplay` on the real OS. The default tests only read the topology; the one that changes
//! it is ignored and puts the starting topology back even when it fails.

#![cfg(windows)]

use std::time::Instant;

use cay_platform::{Display, DisplayMode, PlatformError, Topology};
use cay_platform_windows::WinDisplay;

/// What a machine without a usable console gives instead of a topology: a CI runner's service
/// session (`Denied`), a remote session (`Unsupported`), or no active display (`NotFound`).
fn no_console(e: PlatformError) -> bool {
    matches!(
        e,
        PlatformError::Denied | PlatformError::Unsupported | PlatformError::NotFound
    )
}

#[test]
fn reading_the_topology_twice_gives_the_same_bytes() {
    let d = WinDisplay::default();
    let t = Instant::now();
    let first = d.topology();
    let took = t.elapsed();
    match first {
        Ok(first) => {
            let t = Instant::now();
            let second = d.topology();
            println!(
                "topology: {} bytes in {took:?}, again in {:?}",
                first.0.len(),
                t.elapsed()
            );
            assert!(!first.0.is_empty());
            assert_eq!(second, Ok(first));
        }
        Err(e) => assert!(no_console(e), "{e:?}"),
    }
}

#[test]
fn the_mode_reads_without_changing_anything() {
    let d = WinDisplay::default();
    let before = d.topology();
    let t = Instant::now();
    let mode = d.mode();
    println!("mode: {mode:?} in {:?}", t.elapsed());
    if let Err(e) = mode {
        assert!(no_console(e), "{e:?}");
    }
    assert_eq!(d.topology(), before);
}

/// Puts the saved topology back when dropped, by mode if the exact restore fails.
struct Restore<'a> {
    d: &'a WinDisplay,
    topology: Topology,
    mode: DisplayMode,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if self.d.topology().as_ref() == Ok(&self.topology) {
            return;
        }
        if let Err(e) = self.d.set_topology(self.topology.clone()) {
            eprintln!(
                "exact restore failed ({e:?}); switching back to {:?}",
                self.mode
            );
            if let Err(e) = self.d.set_mode(self.mode) {
                eprintln!("switching back failed too ({e:?}); press Win+P");
            }
        }
    }
}

/// Switches the screens through all four modes, so it needs a built-in panel and a second
/// display and runs by hand: `cargo test -p cay-platform-windows --test display -- --ignored
/// --nocapture`. Each mode's saved bytes are printed in hex, the fixtures' format.
#[test]
#[ignore = "changes the display topology; needs a panel and a second display"]
fn each_mode_is_set_and_the_saved_topology_restored() {
    let d = WinDisplay::default();
    let topology = d.topology().unwrap();
    let mode = d.mode().unwrap();
    let _restore = Restore {
        d: &d,
        topology: topology.clone(),
        mode,
    };
    println!("start: {mode:?}");
    for m in [
        DisplayMode::Extend,
        DisplayMode::Clone,
        DisplayMode::Internal,
        DisplayMode::External,
    ] {
        let t = Instant::now();
        d.set_mode(m).unwrap();
        println!("set_mode({m:?}) in {:?}", t.elapsed());
        assert_eq!(d.mode(), Ok(m));
        let hex: String = d
            .topology()
            .unwrap()
            .0
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        println!("{m:?}: {hex}");
    }
    let t = Instant::now();
    d.set_topology(topology.clone()).unwrap();
    println!("set_topology in {:?}", t.elapsed());
    assert_eq!(d.mode(), Ok(mode));
    assert_eq!(d.topology(), Ok(topology));
}
