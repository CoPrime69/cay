//! cay.exe: builds the `Platform`, starts the coordinator and runs the UI thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// cay.exe ships with the static CRT (plan section 11.2). A RUSTFLAGS variable replaces the flag in
// .cargo/config.toml without a warning, so an optimised build without it stops here. To add flags,
// set CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS instead: Cargo joins it with the config's flags.
#[cfg(all(
    target_env = "msvc",
    not(debug_assertions),
    not(target_feature = "crt-static")
))]
compile_error!("cay.exe needs the static CRT; RUSTFLAGS overrode it (see the comment above)");

fn main() {}
