//! The Windows backend: implements every `cay-platform` trait on Win32, COM, WinRT, Direct2D, DXGI and UIA. The only workspace crate that depends on `windows` or `windows-sys`.
//!
//! Off Windows the crate is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(all(windows, feature = "full"))]
mod a11y;
#[cfg(all(windows, feature = "full"))]
mod app_icon;
#[cfg(all(windows, feature = "full"))]
pub mod audio;
#[cfg(all(windows, feature = "full"))]
mod clipboard;
#[cfg(all(windows, feature = "full"))]
pub mod crash;
#[cfg(all(windows, feature = "full"))]
mod crypto;
#[cfg(all(windows, feature = "full"))]
mod display;
#[cfg(windows)]
mod error;
#[cfg(all(windows, feature = "full"))]
pub mod files;
#[cfg(all(windows, feature = "full"))]
mod gpu;
#[cfg(all(windows, feature = "full"))]
mod hotkeys;
#[cfg(all(windows, feature = "full"))]
mod input;
#[cfg(all(windows, feature = "ipc"))]
mod ipc;
#[cfg(all(windows, feature = "full"))]
pub mod island;
#[cfg(all(windows, feature = "full"))]
mod launchers;
#[cfg(all(windows, feature = "full"))]
mod parent_console;
#[cfg(all(windows, feature = "full"))]
mod pdh;
#[cfg(all(windows, feature = "full"))]
mod process;
#[cfg(all(windows, feature = "process_info"))]
pub mod process_info;
#[cfg(all(windows, feature = "full"))]
mod radios;
#[cfg(all(windows, feature = "full"))]
mod secrets;
#[cfg(all(windows, feature = "full"))]
mod settings;
#[cfg(all(windows, feature = "full"))]
mod shell;
#[cfg(all(windows, feature = "full"))]
mod unbuilt;
#[cfg(all(windows, feature = "full"))]
mod windows;

#[cfg(all(windows, feature = "full"))]
pub use a11y::WinA11y;
#[cfg(all(windows, feature = "full"))]
pub use clipboard::WinClipboard;
#[cfg(all(windows, feature = "full"))]
pub use crypto::WinCrypto;
#[cfg(all(windows, feature = "full"))]
pub use display::WinDisplay;
#[cfg(all(windows, feature = "full"))]
pub use gpu::WinGpu;
#[cfg(all(windows, feature = "full"))]
pub use hotkeys::WinHotkeys;
#[cfg(all(windows, feature = "full"))]
pub use input::WinInput;
#[cfg(all(windows, feature = "ipc"))]
pub use ipc::WinIpc;
#[cfg(all(windows, feature = "full"))]
pub use launchers::WinLaunchers;
#[cfg(all(windows, feature = "full"))]
pub use parent_console::attach_parent_console;
#[cfg(all(windows, feature = "full"))]
pub use process::{WinMemory, WinProcesses};
#[cfg(all(windows, feature = "full"))]
pub use radios::WinRadios;
#[cfg(all(windows, feature = "full"))]
pub use secrets::WinSecrets;
#[cfg(all(windows, feature = "full"))]
pub use settings::WinSettings;
#[cfg(all(windows, feature = "full"))]
pub use shell::{WinShell, local_time};
#[cfg(all(windows, feature = "full"))]
pub use unbuilt::build_platform;
#[cfg(all(windows, feature = "full"))]
pub use windows::{WinWindows, set_dpi_aware, top_windows_of};
