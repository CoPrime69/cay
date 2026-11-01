//! `WinRadios` on the real OS. The default tests only read; builders and CI need their network, so
//! every test that calls a switch is ignored and must be run by hand on a machine that can lose it.

#![cfg(windows)]

use std::thread;
use std::time::Instant;

use cay_platform::{PlatformError, RadioState, Radios};
use cay_platform_windows::WinRadios;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

/// What a machine with no such radio gives instead of a state: none present (`NotFound`, as on a
/// server image), no radios API (`Unsupported`), or a service session (`Denied`).
fn no_radio(e: PlatformError) -> bool {
    matches!(
        e,
        PlatformError::NotFound | PlatformError::Unsupported | PlatformError::Denied
    )
}

fn reads_the_same_twice(name: &str, read: impl Fn() -> Result<RadioState, PlatformError>) {
    let t = Instant::now();
    let first = read();
    let took = t.elapsed();
    let t = Instant::now();
    let second = read();
    println!("{name}: {first:?} in {took:?}, again in {:?}", t.elapsed());
    match first {
        Ok(_) => assert_eq!(second, first, "{name}"),
        Err(e) => assert!(no_radio(e), "{name}: {e:?}"),
    }
}

#[test]
fn reading_each_radio_twice_gives_the_same_state() {
    reads_the_same_twice("wifi", || WinRadios.wifi_state());
    reads_the_same_twice("bluetooth", || WinRadios.bluetooth_state());
}

#[test]
fn reading_works_from_a_thread_in_a_single_threaded_apartment() {
    let on_this_thread = WinRadios.wifi_state();
    let on_sta = thread::spawn(|| {
        // SAFETY: balanced by the CoUninitialize below on the same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .unwrap();
        let state = WinRadios.wifi_state();
        // SAFETY: one for the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
        state
    })
    .join()
    .unwrap();
    assert_eq!(on_sta, on_this_thread);
}

/// Asks a radio for the state a read reports. On a machine with two adapters, one on and one off,
/// that moves the second, and a bug in the switch could move either, so this is never a default test.
fn asks_for_the_current_state(
    name: &str,
    read: impl Fn() -> Result<RadioState, PlatformError>,
    set: impl Fn(bool) -> Result<(), PlatformError>,
) {
    match read() {
        Ok(state @ (RadioState::On | RadioState::Off)) => {
            assert_eq!(set(state == RadioState::On), Ok(()), "{name}");
            assert_eq!(read(), Ok(state), "{name}");
        }
        Ok(RadioState::Disabled) => println!("{name}: disabled, nothing to ask"),
        Err(e) => assert!(no_radio(e), "{name}: {e:?}"),
    }
}

#[test]
#[ignore = "calls the real switches, which a bug or a second adapter can turn into a real move; run by hand"]
fn asking_for_the_current_state_succeeds() {
    asks_for_the_current_state(
        "wifi",
        || WinRadios.wifi_state(),
        |on| WinRadios.set_wifi(on),
    );
    asks_for_the_current_state(
        "bluetooth",
        || WinRadios.bluetooth_state(),
        |on| WinRadios.set_bluetooth(on),
    );
}

/// Turns Wi-Fi and Bluetooth off and back on, and restores each one's first state even on failure.
#[test]
#[ignore = "turns the real Wi-Fi and Bluetooth off; run by hand on a machine that can lose its network"]
fn switching_is_read_back_and_undone() {
    struct Restore<'a> {
        radios: &'a WinRadios,
        wifi: Result<RadioState, PlatformError>,
        bluetooth: Result<RadioState, PlatformError>,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            if self.wifi == Ok(RadioState::On) {
                let _ = self.radios.set_wifi(true);
            }
            if self.bluetooth == Ok(RadioState::On) {
                let _ = self.radios.set_bluetooth(true);
            }
        }
    }
    let radios = WinRadios;
    let _restore = Restore {
        radios: &radios,
        wifi: radios.wifi_state(),
        bluetooth: radios.bluetooth_state(),
    };
    for on in [false, true] {
        radios.set_wifi(on).unwrap();
        let want = if on { RadioState::On } else { RadioState::Off };
        assert_eq!(radios.wifi_state(), Ok(want));
        radios.set_bluetooth(on).unwrap();
        assert_eq!(radios.bluetooth_state(), Ok(want));
    }
}
