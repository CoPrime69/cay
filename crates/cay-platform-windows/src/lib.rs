//! The Windows backend: implements every `cay-platform` trait on Win32, COM, WinRT, Direct2D, DXGI and UIA. The only workspace crate that depends on `windows` or `windows-sys`.
//!
//! Off Windows the crate is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod crash;
#[cfg(windows)]
mod crypto;
#[cfg(windows)]
mod display;
#[cfg(windows)]
mod error;
#[cfg(windows)]
pub mod files;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod hotkeys;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod pdh;
#[cfg(windows)]
mod process;
#[cfg(windows)]
mod radios;
#[cfg(windows)]
mod secrets;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use crypto::WinCrypto;
#[cfg(windows)]
pub use display::WinDisplay;
#[cfg(windows)]
pub use gpu::WinGpu;
#[cfg(windows)]
pub use hotkeys::WinHotkeys;
#[cfg(windows)]
pub use input::WinInput;
#[cfg(windows)]
pub use process::{WinMemory, WinProcesses};
#[cfg(windows)]
pub use radios::WinRadios;
#[cfg(windows)]
pub use secrets::WinSecrets;
#[cfg(windows)]
pub use windows::WinWindows;
