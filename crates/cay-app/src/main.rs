//! cay.exe: builds the `Platform`, starts the coordinator and runs the UI thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// cay.exe ships with the static CRT. A RUSTFLAGS variable replaces the flag in
// .cargo/config.toml without a warning, so an optimised build without it stops here. To add flags,
// set CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS instead: Cargo joins it with the config's flags.
#[cfg(all(
    target_env = "msvc",
    not(debug_assertions),
    not(target_feature = "crt-static")
))]
compile_error!("cay.exe needs the static CRT; RUSTFLAGS overrode it (see the comment above)");

#[cfg(windows)]
fn main() {
    use cay_app::island::{TRAY_OPEN, TRAY_QUIT};
    use cay_app::ui::UiDriver;
    use cay_platform::{MenuItem, Tray};
    use cay_platform_windows::island::{UiLoop, UiOptions};

    let Ok((ui, overlay, tray, _waker)) = UiLoop::new(UiOptions::default()) else {
        return;
    };
    tray.menu(&[
        MenuItem {
            id: TRAY_OPEN,
            label: "Open Cay".into(),
            checked: false,
        },
        MenuItem {
            id: TRAY_QUIT,
            label: "Quit".into(),
            checked: false,
        },
    ]);
    let (_events_tx, events) = crossbeam_channel::unbounded();
    let (commands, _commands_rx) = crossbeam_channel::unbounded();
    ui.run(&mut UiDriver::new(Box::new(overlay), events, commands));
}

#[cfg(not(windows))]
fn main() {}
