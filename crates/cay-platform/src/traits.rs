//! The OS services the core uses (docs/architecture.md, "Platform boundary"). Every trait is
//! `Send + Sync` because `Platform` is built in `main.rs`, moved to `coord` and shared by
//! reference with the task workers.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossbeam_channel::Receiver;

use crate::error::{PlatformError, Result};
use crate::island::{Icon, Meter, Scene};
use crate::lock::HeldLocks;
use crate::page::Page;
use crate::types::*;

/// Global hotkeys; presses arrive as events, never as callbacks.
pub trait Hotkeys: Send + Sync {
    /// Registers a chord; `Busy` when another app holds it.
    fn register(&self, chord: Chord) -> Result<HotkeyId>;
    /// Frees a registered chord.
    fn unregister(&self, id: HotkeyId);
    /// Down and up of every registered chord.
    fn events(&self) -> Receiver<HotkeyEvent>;
}

/// Synthetic keyboard and mouse input. Everything that presses or clicks takes the step's
/// [`HeldLocks`] and returns `NoLock` without acting unless they hold `Lock::Input`, in every build.
/// A send refused because a modifier key is down, the user's or anyone's, returns `Busy`: it would
/// combine with what Cay presses, turning Enter into Ctrl+Enter. Nothing of that send went out.
/// Only the key going up ends it: `release_all` touches no key but Cay's own.
pub trait Input: Send + Sync {
    /// Types `s` in batches of at most 40 ms, calling `between` after each; an error from it,
    /// such as `Cancelled` on a stop, ends typing and is returned. `between` may give `input` up
    /// and take it back, so `locks` is checked once, on entry. Text with a control character is
    /// refused with an `Os` error before anything is typed, so text can never act as Enter or
    /// Tab; a line break is a separate `key` call. The first batch goes out before `between`
    /// first runs, so the caller checks the foreground before this call too. An error after
    /// `between` has run, `Busy` included, leaves the earlier batches typed, so the text is never
    /// typed again on it; only `Busy` before `between` first runs means nothing went out.
    fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
    /// Presses and releases one key with modifiers.
    fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()>;
    /// Clicks at a screen point.
    fn click(&self, locks: &HeldLocks, p: Point, b: Button) -> Result<()>;
    /// Turns the wheel `notches` over a screen point, up if positive, moving the pointer there first.
    fn scroll(&self, locks: &HeldLocks, p: Point, notches: i32) -> Result<()>;
    /// Where the mouse pointer is.
    fn pointer(&self) -> Option<Point>;
    /// Releases every key and button Cay holds. Needs no lock, so a stop can always do it.
    fn release_all(&self);
    /// Time since the user's last keyboard or mouse input, not counting Cay's own.
    fn last_input_age(&self) -> Duration;
    /// Whether a modifier is down now, whoever holds it: what a `Busy` waits on. Needs no lock.
    fn modifier_held(&self) -> bool;
}

/// The accessibility tree of other apps' windows. What it returns is what the app wrote, so a caller
/// treats it as data. `Busy` means the app did not answer in time.
pub trait A11y: Send + Sync {
    /// The element with keyboard focus.
    fn focused(&self) -> Result<Element>;
    /// On-screen elements under `root` in the app's own order, down to `depth`. At `budget` it stops and
    /// returns what it has, which is what is nearest the root.
    fn tree(&self, root: WindowId, depth: u8, budget: Duration) -> Result<Vec<Element>>;
    /// The same element read again, in one quick call to its app; `NotFound` once it has gone or a
    /// page has hidden it.
    fn refresh(&self, e: &Element) -> Result<Element>;
    /// The text inside an element, which is what a person reads on it: its name can say otherwise.
    fn inner_text(&self, e: &Element) -> Result<String>;
    /// All the text of a document, the part scrolled out of view too. `Unsupported` where the app has no
    /// such reading.
    fn document_text(&self, _: &Element) -> Result<String> {
        Err(PlatformError::Unsupported)
    }
    /// Whether a press at this point goes to the element: what is there is the element or a part of it, and no
    /// other control. Where the app can't say, it counts as yes.
    fn reaches(&self, _: &Element, _: Point) -> Result<bool> {
        Ok(true)
    }
    /// Invokes an element's default action; `Unsupported` when it has none. A `Busy` may have acted.
    fn invoke(&self, e: &Element) -> Result<()>;
    /// Sets an element's value; `Denied` on a password field, `Unsupported` when it has no value.
    fn set_value(&self, e: &Element, v: &str) -> Result<()>;
    /// The integrity level of a window's process.
    fn integrity(&self, w: WindowId) -> Result<Integrity>;
    /// Lets go of the reader: an open client keeps other apps' accessibility trees switched on, so
    /// none stays open while idle. The next call opens a new one, and earlier elements are gone.
    fn release(&self);
}

/// Top-level windows and foreground changes.
pub trait Windows: Send + Sync {
    /// The foreground window, if any.
    fn foreground(&self) -> Option<WindowId>;
    /// The visible top-level windows, topmost first, each with the app a person would say it is. One
    /// whose process can't be told apart from another run of it is left out.
    fn list(&self) -> Result<Vec<WindowInfo>>;
    /// Whether a window covers the whole of its monitor, the taskbar too.
    fn fullscreen(&self, w: WindowId) -> Result<bool>;
    /// Focus, fullscreen and resize changes.
    fn events(&self) -> Receiver<WindowEvent>;
    /// Lets a process take the foreground.
    fn allow_set_foreground(&self, pid: u32) -> Result<()>;
    /// Brings a window to the foreground.
    fn bring_forward(&self, w: WindowId) -> Result<()>;
    /// A window's title.
    fn title(&self, w: WindowId) -> Result<String>;
    /// The top-level window a click at this point would reach, if any.
    fn window_at(&self, p: Point) -> Option<WindowId>;
    /// The process a window belongs to, in one quick read.
    fn process(&self, w: WindowId) -> Result<ProcInfo>;
    /// Asks a window to close, as its X does, and returns at once: its app may ask the user something
    /// first, or stay open. `Denied` when it runs as administrator.
    fn close(&self, w: WindowId) -> Result<()>;
    /// Every screen that is on.
    fn monitors(&self) -> Result<Vec<Monitor>>;
    /// Where a window is, for `put_back`; `Unsupported` for one a person cannot resize, such as the
    /// desktop or a menu.
    fn placement(&self, w: WindowId) -> Result<Placement>;
    /// Moves a window so that what a person sees of it fills `to`, out of minimised or maximised first
    /// and without giving it focus. `Busy` when its app is not answering, `Denied` when it runs as
    /// administrator. An app with a least size may stay larger.
    fn place(&self, w: WindowId, to: Rect) -> Result<()>;
    /// Puts a window back where `placement` found it.
    fn put_back(&self, w: WindowId, p: &Placement) -> Result<()>;
}

/// The launchers that install games and apps of their own, and their accounts.
pub trait Launchers: Send + Sync {
    /// What every launcher on this PC has installed. One that cannot be read is left out.
    fn titles(&self) -> Result<Vec<Title>>;
    /// Asks its launcher to start a title, outside Cay.
    fn start(&self, t: &Title) -> Result<()>;
    /// The accounts a launcher remembers; empty for one whose accounts Cay cannot read.
    fn accounts(&self, launcher: &str) -> Result<Vec<LauncherAccount>>;
    /// Restarts the launcher signed in to another account it remembers, and returns once it is:
    /// `Busy` while a title it started runs, `Os` when it did not come up as that account. `stop` is asked
    /// while it waits.
    fn use_account(&self, launcher: &str, id: &str, stop: &mut dyn FnMut() -> bool) -> Result<()>;
}

/// The island and element badges, drawn by the backend.
pub trait Overlay: Send + Sync {
    /// Shows a scene at an anchor.
    fn show(&self, anchor: Anchor, scene: Scene) -> Result<()>;
    /// Hides the island.
    fn hide(&self);
    /// While on, nothing of Cay's is drawn over the other windows: what shows goes at once, with no
    /// animation. For a game that has the whole screen.
    fn withhold(&self, on: bool);
    /// Asks for keyboard focus, which only a hotkey tap, a click or a tray action may cause. The
    /// answer comes back as [`IslandInput::Focus`](crate::IslandInput::Focus): not focused, if the OS
    /// refuses.
    fn take_focus(&self);
    /// Draws badges over elements; an empty slice clears them.
    fn badges(&self, items: &[Badge]) -> Result<()>;
    /// Glides Cay's own pointer to a point, in pixels, for the user to follow. A picture only: it clicks
    /// nothing, takes no clicks, and nobody waits for it.
    fn point(&self, to: Point) -> Result<()>;
    /// Where whoever hears the microphone writes how loud it is. The listening island reads it as it
    /// draws its waveform.
    fn meter(&self) -> Meter;
    /// Shows a page in Cay's ordinary window, or closes it. `raise` also brings the window to the
    /// front, which only something the user did may cause.
    fn page(&self, page: Option<Page>, raise: bool) -> Result<()>;
}

/// Microphone, audio devices and sound cues.
pub trait Audio: Send + Sync {
    /// Opens a microphone, asking for echo cancellation, and says whether it is on.
    fn open_mic(&self, want_aec: bool, source: MicSource) -> Result<(MicStream, AecStatus)>;
    /// Fires when devices come or go or a default changes; several changes may fire once.
    fn device_changes(&self) -> Result<Receiver<()>>;
    /// Playback and capture devices.
    fn devices(&self) -> Result<Vec<AudioDevice>>;
    /// Makes a device the default for the given roles.
    fn set_default(&self, id: &DeviceId, roles: Roles) -> Result<()>;
    /// The default output's volume, 0 to 100; `NotFound` with no output.
    fn volume(&self) -> Result<u8>;
    /// Sets it; above 100 is 100.
    fn set_volume(&self, percent: u8) -> Result<()>;
    /// Stops Windows ducking other audio while Cay listens.
    fn set_ducking_opt_out(&self) -> Result<()>;
    /// Plays a sound cue without waiting.
    fn play_cue(&self, cue: Cue);
    /// Plays a whole WAV file that Cay made, and returns when it ends.
    fn play_wav(&self, wav: &[u8]) -> Result<()>;
    /// Reads how loud the PC's default output is, 0.0 to 1.0, on the thread that asked for it. `None`
    /// when nothing can say.
    fn output_level(&self) -> Option<Box<dyn Fn() -> f32>>;
    /// Plays mono sound at `rate` samples a second, after any given before it. Never waits, and a PC with no
    /// output plays nothing.
    fn play(&self, sound: Vec<i16>, rate: u32);
    /// Says a line aloud with the PC's own voice, in place of any line still being said. Never waits, and
    /// a PC with no voice says nothing.
    fn speak(&self, line: &str);
    /// Stops the line being said and what `play` was given.
    fn hush(&self);
}

/// Display topology.
pub trait Display: Send + Sync {
    /// The current topology, exactly enough to put it back with `set_topology`.
    fn topology(&self) -> Result<Topology>;
    /// Restores a topology that `topology` returned. The OS may adjust a mode that no longer
    /// fits, so a caller that needs the exact topology compares `topology` afterwards.
    fn set_topology(&self, t: Topology) -> Result<()>;
    /// Which of the four modes the current topology is; `NotFound` when no display is on.
    fn mode(&self) -> Result<DisplayMode>;
    /// Switches to a mode, as Win+P does; `NotFound` when a display the mode needs is not connected.
    fn set_mode(&self, m: DisplayMode) -> Result<()>;
    /// The built-in panel's brightness, 0 to 100; `Unsupported` when there is none to change.
    fn brightness(&self) -> Result<u8>;
    /// Sets it; above 100 is 100.
    fn set_brightness(&self, percent: u8) -> Result<()>;
}

/// GPU adapters, VRAM budget and game signals.
pub trait Gpu: Send + Sync {
    /// Every adapter.
    fn adapters(&self) -> Result<Vec<Adapter>>;
    /// An adapter's VRAM budget and use.
    fn budget(&self, a: &Adapter) -> Result<VramInfo>;
    /// A process's 3D engine use, 0.0 to 1.0.
    fn process_3d_use(&self, pid: u32) -> Result<f32>;
    /// The `--list-devices` entry for an adapter.
    fn match_device(&self, a: &Adapter, list: &str) -> Option<GpuDevice>;
}

/// Processes and job-bound children.
pub trait Processes: Send + Sync {
    /// Every running process.
    fn enumerate(&self) -> Result<Vec<ProcInfo>>;
    /// Starts a child bound to Cay by a job object.
    fn launch(&self, spec: &LaunchSpec) -> Result<ChildHandle>;
    /// Fires once when the process exits.
    fn watch_exit(&self, pid: u32) -> Receiver<()>;
    /// Sets a process's CPU priority.
    fn set_priority(&self, pid: u32, p: ProcPriority) -> Result<()>;
    /// A process's memory use.
    fn memory(&self, pid: u32) -> Result<MemInfo>;
}

/// Writing into another process's console, through the helper.
pub trait Console: Send + Sync {
    /// Writes `text` as console input of `pid`. It checks nothing: the caller runs the terminal rules
    /// (`cay_core::screen::deny`) on `text` first.
    fn write_input(&self, pid: u32, text: &str) -> Result<()>;
}

/// Memory trimming of Cay's processes.
pub trait Memory: Send + Sync {
    /// Trims a process's working set.
    fn trim(&self, pid: u32) -> Result<()>;
    /// Sets a process's memory priority.
    fn set_priority(&self, pid: u32, p: MemPriority) -> Result<()>;
}

/// The Recycle Bin; Cay never deletes outright.
pub trait Files: Send + Sync {
    /// Moves paths to the Recycle Bin, in order. `stop` is asked before each item and while one
    /// is moving; once it returns true no further item starts, the current one finishes or rolls
    /// back, and the receipt lists only the items that reached the Bin. A failure puts back what
    /// moved; the error's `left_in_bin` lists whatever could not be put back.
    fn recycle(
        &self,
        paths: &[PathBuf],
        stop: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<RecycleReceipt, RecycleError>;
    /// Puts recycled items back.
    fn restore(&self, r: &RecycleReceipt) -> Result<()>;
    /// The Recycle Bin's size limit on a volume, in bytes.
    fn bin_quota(&self, vol: &Path) -> Result<u64>;
    /// Creates one empty folder: `Busy` when the name is taken, `NotFound` when its parent is missing.
    fn create_dir(&self, path: &Path) -> Result<()>;
    /// Renames a file or folder, flushed through to disk, and never replaces: `Busy` when `to` exists.
    fn rename_no_replace(&self, from: &Path, to: &Path) -> Result<()>;
    /// Whether a folder has nothing in it; `NotFound` when `path` is not a folder.
    fn dir_is_empty(&self, path: &Path) -> Result<bool>;
    /// Removes an empty staging folder for good. Everything else goes to the Recycle Bin, so a path
    /// not ending in [`STAGING_SUFFIX`](crate::STAGING_SUFFIX), or a link, is `Denied`; `Busy` when it holds
    /// anything, `NotFound` when it is gone.
    fn remove_staging_dir(&self, path: &Path) -> Result<()>;
    /// `raw` as one name this OS accepts for a new file or folder: what it forbids stripped, and room
    /// left for the staging name. `None` when nothing usable is left. Never a path, so a name cannot
    /// leave its parent.
    fn clean_name(&self, raw: &str) -> Option<String>;
}

/// The clipboard, saved and restored around a paste.
pub trait Clipboard: Send + Sync {
    /// Saves the current contents.
    fn save(&self) -> Result<ClipSnapshot>;
    /// Sets text, optionally kept out of clipboard history.
    fn set_text(&self, s: &str, exclude_history: bool) -> Result<()>;
    /// Puts saved contents back.
    fn restore(&self, s: ClipSnapshot) -> Result<()>;
}

/// The tray icon, its menu and toasts.
pub trait Tray: Send + Sync {
    /// Sets the icon.
    fn set_icon(&self, i: TrayIcon);
    /// Shows progress, 0.0 to 1.0, or clears it.
    fn set_progress(&self, p: Option<f32>);
    /// Shows a toast.
    fn toast(&self, t: &Toast) -> Result<()>;
    /// Replaces the menu.
    fn menu(&self, items: &[MenuItem]);
}

/// AC power and suspend.
pub trait Power: Send + Sync {
    /// Whether the machine is on AC.
    fn on_ac(&self) -> bool;
    /// Suspend, resume and AC changes.
    fn events(&self) -> Receiver<PowerEvent>;
}

/// The Wi-Fi and Bluetooth radios.
pub trait Radios: Send + Sync {
    /// The Wi-Fi radio's state.
    fn wifi_state(&self) -> Result<RadioState>;
    /// Turns Wi-Fi on or off.
    fn set_wifi(&self, on: bool) -> Result<()>;
    /// The Bluetooth radio's state.
    fn bluetooth_state(&self) -> Result<RadioState>;
    /// Turns Bluetooth on or off.
    fn set_bluetooth(&self, on: bool) -> Result<()>;
}

/// OS-side settings only; Cay's own settings are settings.toml.
pub trait Settings: Send + Sync {
    /// Asks the OS to run `exe` on the discrete GPU.
    fn set_gpu_preference(&self, exe: &Path) -> Result<()>;
    /// Turns starting with Windows on or off.
    fn autostart(&self, on: bool) -> Result<()>;
    /// Whether Cay starts with Windows.
    fn autostarts(&self) -> Result<bool>;
}

/// The OS credential store.
pub trait Secrets: Send + Sync {
    /// Reads a credential.
    fn get(&self, name: &str) -> Result<Option<Secret>>;
    /// Writes a credential.
    fn put(&self, name: &str, s: &Secret) -> Result<()>;
    /// Deletes a credential; `NotFound` when there is none.
    fn delete(&self, name: &str) -> Result<()>;
}

/// Encryption for the user, hashing, randomness and signatures, all through the OS.
pub trait Crypto: Send + Sync {
    /// Encrypts bytes for the current user.
    fn protect(&self, b: &[u8]) -> Result<Vec<u8>>;
    /// Decrypts bytes from `protect`.
    fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>>;
    /// SHA-256 of a stream.
    fn sha256(&self, r: &mut dyn Read) -> Result<[u8; 32]>;
    /// Fills `out` with random bytes.
    fn random(&self, out: &mut [u8]);
    /// Checks an ECDSA P-256 signature.
    fn verify_p256(&self, msg: &[u8], sig: &[u8], pubkey: &[u8]) -> Result<bool>;
    /// A new random UUID, hyphenated.
    fn uuid_v4(&self) -> String;
    /// Seals a value with AES-256-GCM under `key` and a fresh random nonce, as
    /// `version (1) | nonce (12) | ciphertext | tag (16)`. `aad` is bound to the value but not
    /// stored; it must name where the value lives, so a value moved elsewhere fails to open.
    fn seal(&self, key: &DataKey, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>>;
    /// Opens bytes from `seal`. `Denied`, with no plaintext, for anything tampered, truncated, of
    /// an unknown version, or sealed under another key or `aad`. The returned bytes are the
    /// caller's to wipe.
    fn open(&self, key: &DataKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>>;
    /// A new UUIDv7 (RFC 9562): the Unix time in milliseconds, then random bits.
    fn uuid_v7(&self) -> [u8; 16];
}

/// Named pipes between Cay, the bridge and children.
pub trait Ipc: Send + Sync {
    /// Listens on a pipe name; `Busy` while another listener holds it.
    fn listen(&self, name: &str, acl: Acl) -> Result<Listener>;
    /// Connects to a pipe name.
    fn connect(&self, name: &str) -> Result<Conn>;
    /// The executable path of the process at the other end.
    fn client_image(&self, c: &Conn) -> Result<PathBuf>;
}

/// Shell folders, opening things and the user's notification state.
pub trait Shell: Send + Sync {
    /// A known folder's path.
    fn known_folder(&self, k: KnownFolder) -> Result<PathBuf>;
    /// Opens a path or URL with its default handler, which runs a script or program it is given:
    /// never pass it text a user said or a page held without checking what it names.
    /// [`Shell::launch_app`] is the way to open an app by name.
    fn open(&self, target: &str) -> Result<()>;
    /// The integrity level of the foreground window's process.
    fn integrity_of_foreground(&self) -> Result<Integrity>;
    /// Whether the user can be interrupted.
    fn notification_state(&self) -> Result<NotifState>;
    /// How far into the day it is here, in seconds.
    fn time_of_day(&self) -> u32;
    /// The apps installed for this user, by the names the OS shows.
    fn installed_apps(&self) -> Result<Vec<InstalledApp>>;
    /// Starts one of those apps, outside Cay: it outlives Cay and is never bound to it.
    fn launch_app(&self, app: &InstalledApp) -> Result<()>;
    /// Opens an https address, or a new window with none, in one of a browser's profiles, named by its
    /// folder. `Denied` for a folder or an address [`browser_args`](crate::browser_args) refuses.
    fn open_in_browser(&self, browser: Browser, profile: &str, url: Option<&str>) -> Result<()>;
    /// An app's own icon, about `size` pixels a side; `NotFound` when it has none. It reads the disk, so
    /// never call it on the UI thread.
    fn icon(&self, of: &IconOf, size: u32) -> Result<Icon>;
}

/// The crash path: panic hook, exception filter, minidump, relaunch helper.
pub trait Crash: Send + Sync {
    /// Installs the handlers for the rest of the process. Each crash writes a dump into
    /// `dump_dir`, which keeps the newest `keep` (at least 1), and `history`'s output beside it.
    /// When `RelaunchPolicy::Guarded` keeps Cay down after repeated crashes, the crash leaves an
    /// empty `LOOP` file in `dump_dir` for the next start to report and remove. `Ok` means
    /// everything is in place; on an error nothing is installed. A `keep` of 0 is refused and
    /// changes nothing; after any other call, whether it succeeded or failed, the next is `Busy`.
    fn install(
        &self,
        dump_dir: &Path,
        keep: usize,
        relaunch: RelaunchPolicy,
        history: CrashHistory,
    ) -> Result<()>;
}

/// Lock screen, log-off and Remote Desktop.
pub trait Session: Send + Sync {
    /// Lock, unlock, end-session and Remote Desktop changes.
    fn events(&self) -> Receiver<SessionEvent>;
}
