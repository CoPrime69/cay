//! `cay.exe` is a windowed program, so it starts with no console. A command-line mode borrows the one
//! that started it, if any, to print to.

use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

/// Best effort: without a parent console, or with output piped, nothing changes.
pub fn attach_parent_console() {
    // SAFETY: takes a constant and touches no memory of ours.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
