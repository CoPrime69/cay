//! Platform traits, plain types and the bridge pipe's frame format (docs/architecture.md, "Platform boundary"). No OS types
//! appear in any signature; each trait has an in-memory fake behind the `fakes` feature.

#![deny(unsafe_code)]

mod error;
mod frame;
mod island;
mod lock;
mod page;
mod traits;
mod types;

#[cfg(feature = "fakes")]
pub mod disk;
#[cfg(feature = "fakes")]
pub mod fakes;

pub use crossbeam_channel::Receiver;
pub use error::{PlatformError, Result};
pub use frame::{BRIDGE_PIPE, FrameError, MAX_FRAME, in_folder, read_frame, write_frame};
pub use island::*;
pub use lock::{HeldLocks, Lock};
pub use page::*;
pub use traits::*;
pub use types::*;

/// Every OS service the core uses, built once in `main.rs`.
pub struct Platform {
    pub hotkeys: Box<dyn Hotkeys>,
    pub input: Box<dyn Input>,
    pub a11y: Box<dyn A11y>,
    pub windows: Box<dyn Windows>,
    pub overlay: Box<dyn Overlay>,
    pub audio: Box<dyn Audio>,
    pub display: Box<dyn Display>,
    pub gpu: Box<dyn Gpu>,
    pub processes: Box<dyn Processes>,
    pub console: Box<dyn Console>,
    pub memory: Box<dyn Memory>,
    pub files: Box<dyn Files>,
    pub clipboard: Box<dyn Clipboard>,
    pub tray: Box<dyn Tray>,
    pub power: Box<dyn Power>,
    pub radios: Box<dyn Radios>,
    pub settings: Box<dyn Settings>,
    pub secrets: Box<dyn Secrets>,
    pub crypto: Box<dyn Crypto>,
    pub ipc: Box<dyn Ipc>,
    pub shell: Box<dyn Shell>,
    pub launchers: Box<dyn Launchers>,
    pub crash: Box<dyn Crash>,
    pub session: Box<dyn Session>,
    pub caps: Capabilities,
}

impl Platform {
    /// What this machine supports; the core asks this instead of using `cfg` checks.
    pub fn capabilities(&self) -> Capabilities {
        self.caps
    }
}
