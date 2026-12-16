//! `cay.exe`'s `Platform`: the real backends, and for the services no shipped path uses yet one type
//! that refuses with `Unsupported`, so a skill that reached one would get a plain error.

use std::path::Path;

use cay_platform::{
    Capabilities, Console, Crash, CrashHistory, Overlay, Platform, PlatformError, Power,
    PowerEvent, Receiver, RelaunchPolicy, Result, Session, SessionEvent, Settings, Tray,
};
use crossbeam_channel::never;

use crate::audio::WinAudio;
use crate::files::WinFiles;
use crate::{
    WinA11y, WinClipboard, WinCrypto, WinDisplay, WinGpu, WinHotkeys, WinInput, WinIpc,
    WinLaunchers, WinMemory, WinProcesses, WinRadios, WinSecrets, WinShell, WinWindows,
};

struct Unbuilt;

const NO: PlatformError = PlatformError::Unsupported;

impl Console for Unbuilt {
    fn write_input(&self, _: u32, _: &str) -> Result<()> {
        Err(NO)
    }
}

impl Power for Unbuilt {
    fn on_ac(&self) -> bool {
        true
    }
    fn events(&self) -> Receiver<PowerEvent> {
        never()
    }
}

impl Settings for Unbuilt {
    fn set_gpu_preference(&self, _: &Path) -> Result<()> {
        Err(NO)
    }
    fn autostart(&self, _: bool) -> Result<()> {
        Err(NO)
    }
}

impl Crash for Unbuilt {
    fn install(&self, _: &Path, _: usize, _: RelaunchPolicy, _: CrashHistory) -> Result<()> {
        Err(NO)
    }
}

impl Session for Unbuilt {
    fn events(&self) -> Receiver<SessionEvent> {
        never()
    }
}

/// Every service, with the island's handles from the UI thread. No capability is claimed until
/// something probes for it.
pub fn build_platform(overlay: Box<dyn Overlay>, tray: Box<dyn Tray>) -> Result<Platform> {
    Ok(Platform {
        hotkeys: Box::new(WinHotkeys::new()?),
        input: Box::new(WinInput::default()),
        a11y: Box::new(WinA11y::new()),
        windows: Box::new(WinWindows::focus_only()?),
        overlay,
        audio: Box::new(WinAudio::default()),
        display: Box::new(WinDisplay::default()),
        gpu: Box::new(WinGpu::default()),
        processes: Box::new(WinProcesses),
        console: Box::new(Unbuilt),
        memory: Box::new(WinMemory),
        files: Box::new(WinFiles),
        clipboard: Box::new(WinClipboard::new()),
        tray,
        power: Box::new(Unbuilt),
        radios: Box::new(WinRadios),
        settings: Box::new(Unbuilt),
        secrets: Box::new(WinSecrets),
        crypto: Box::new(WinCrypto),
        ipc: Box::new(WinIpc::default()),
        shell: Box::new(WinShell),
        launchers: Box::new(WinLaunchers),
        crash: Box::new(Unbuilt),
        session: Box::new(Unbuilt),
        caps: Capabilities::default(),
    })
}
