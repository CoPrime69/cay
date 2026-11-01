//! A test binary of its own: it needs a process in which nothing has touched the radios or COM yet.

#![cfg(windows)]

use std::sync::mpsc::channel;
use std::thread;

use cay_platform::Radios;
use cay_platform_windows::WinRadios;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// The last thread in the multithreaded apartment leaving unloads the classes it loaded, and the
/// `windows` crate keeps its cached factory for the radios class. The radios must keep that apartment
/// alive, or the next read jumps into an unloaded library and kills the process.
#[test]
fn a_read_survives_the_last_thread_leaving_the_multithreaded_apartment() {
    let (joined, has_joined) = channel();
    let (leave, may_leave) = channel::<()>();
    let holder = thread::spawn(move || {
        // SAFETY: balanced by the CoUninitialize below on the same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        joined.send(()).unwrap();
        may_leave.recv().unwrap();
        // SAFETY: one for the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    });
    has_joined.recv().unwrap();
    let first = WinRadios.wifi_state();
    leave.send(()).unwrap();
    holder.join().unwrap();
    for _ in 0..5 {
        assert_eq!(WinRadios.wifi_state(), first);
    }
}
