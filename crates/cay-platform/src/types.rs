//! Plain types in the trait signatures. Each is the smallest type that carries what its trait
//! needs today; later milestones may widen it.

use std::ffi::OsString;
use std::fmt;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::SystemTime;

use crossbeam_channel::Receiver;

use crate::error::{PlatformError, Result};
use crate::traits::Crypto;

/// Which OS features this machine has, so the core asks instead of using `cfg` checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// The microphone's echo cancellation can be queried.
    pub aec_query: bool,
    /// Wi-Fi can be switched through the radios API.
    pub radios_api: bool,
    /// A running recycle can be cancelled.
    pub ifileop_cancel: bool,
    /// The Recycle Bin's undelete verb is available.
    pub undelete_verb: bool,
    /// The default audio device can be set.
    pub policy_config: bool,
    /// The accessibility tree can be read.
    pub uia: bool,
    /// The GPU reports its VRAM budget.
    pub dxgi_budget: bool,
    /// Per-process GPU counters are available.
    pub pdh: bool,
    /// Text can be written into another process's console.
    pub console_attach: bool,
}

/// A top-level window as an integer; never an OS handle type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

/// A Chrome profile, by its folder name (`Profile 2`).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ProfileId(pub std::sync::Arc<str>);

/// A Chrome tab within one profile.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TabId(pub i64);

/// A screen point in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A screen rectangle in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn centre(self) -> Point {
        Point {
            x: self.x + self.w / 2,
            y: self.y + self.h / 2,
        }
    }
}

/// Held modifier keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

/// A key to press; letters and digits as `Char`, the rest named.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// A function key, 1 to 24.
    F(u8),
}

/// A mouse button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

/// A hotkey: modifiers plus one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    pub mods: Mods,
    pub key: Key,
}

/// A registered hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u32);

/// A hotkey going down or coming up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyEvent {
    Down(HotkeyId),
    Up(HotkeyId),
}

/// An element's state as a list shows it. Disabled is `Element::enabled`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElemState {
    On,
    Off,
    Expanded,
    Selected,
}

/// One accessibility element as the OS reports it; `cay-core::perception` turns these into its element list.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Element {
    /// Backend key for `invoke`, `set_value` and `refresh`; valid only for the reader that returned
    /// it, until that reader reads the same window again.
    pub key: u64,
    /// The same in every read for as long as its app keeps the element, and 0 where the app gives nothing to
    /// tell it by. An app may use it again for what takes the element's place, so its name counts too.
    pub same: u64,
    /// The role in lower case, in the ARIA spelling where one exists (`link`, `textbox`, `tab`).
    pub role: String,
    /// Empty for a password field.
    pub name: String,
    pub rect: Rect,
    pub depth: u8,
    pub focused: bool,
    pub enabled: bool,
    pub password: bool,
    pub state: Option<ElemState>,
    /// What an editable field holds, or from `A11y::refresh` where a link goes. Never read from a
    /// password field.
    pub value: Option<String>,
}

// The name is what the user read on screen, so `Debug` leaves it out.
impl fmt::Debug for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Element")
            .field("key", &self.key)
            .field("role", &self.role)
            .field("name", &"..")
            .field("rect", &self.rect)
            .field("depth", &self.depth)
            .field("focused", &self.focused)
            .field("enabled", &self.enabled)
            .field("password", &self.password)
            .field("state", &self.state)
            .field("value", &self.value.as_ref().map(|_| ".."))
            .finish()
    }
}

/// A process's integrity level; Cay never types into a window above its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Integrity {
    Low,
    Medium,
    High,
    System,
}

/// A change to the foreground window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowEvent {
    FocusChanged(WindowId),
    /// The window now covers its whole monitor.
    Fullscreen(WindowId),
    Resized(WindowId),
}

/// Where the island sits: the top edge of a monitor, never screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    /// The primary monitor.
    Primary,
    /// The monitor holding this window.
    MonitorOf(WindowId),
}

/// A short id drawn over an on-screen element.
#[derive(Clone, PartialEq, Eq)]
pub struct Badge {
    pub label: String,
    pub rect: Rect,
}

impl fmt::Debug for Badge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Badge")
            .field("label", &"..")
            .field("rect", &self.rect)
            .finish()
    }
}

/// What the name of a file or folder ends in while it is being written (docs/architecture.md, "Write
/// rule").
pub const STAGING_SUFFIX: &str = ".cay-partial";

/// An audio endpoint's stable id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(pub String);

/// An audio endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: DeviceId,
    pub name: String,
    /// A playback device; otherwise a microphone.
    pub output: bool,
    /// The roles this device is the default for.
    pub default_for: Roles,
    /// A capture device that records what the PC plays (such as "Stereo Mix"), not a microphone;
    /// never set on a playback device. Recognised from the endpoint's properties, so a loopback
    /// device the backend does not recognise is reported as a microphone.
    pub loopback: bool,
}

/// Which default-device roles to set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Roles {
    pub console: bool,
    pub multimedia: bool,
    pub communications: bool,
}

/// Which microphone to open. `Default` and `Communications` follow Windows' role defaults as they
/// change, and are looked up again at each open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicSource {
    /// The default capture device, unless playing through a Bluetooth headset, where the backend
    /// prefers another microphone so the headset keeps its stereo profile.
    Default,
    /// The default communications capture device.
    Communications,
    /// This capture device; `NotFound` when it is gone.
    Device(DeviceId),
}

/// Samples in one microphone frame: 20 ms at 16 kHz.
pub const FRAME_SAMPLES: usize = 320;

/// One 20 ms frame of 16 kHz mono i16 audio.
pub type Frame = [i16; FRAME_SAMPLES];

/// An open microphone; frames arrive on the `audio` thread's channel. Dropping it closes the
/// microphone. `frames` disconnects when the microphone is lost, for example unplugged.
pub struct MicStream {
    pub frames: Receiver<Frame>,
    _capture: Box<dyn Send>,
}

impl MicStream {
    /// Wraps a backend's capture guard, whose drop closes the microphone.
    pub fn new(frames: Receiver<Frame>, capture: impl Send + 'static) -> Self {
        Self {
            frames,
            _capture: Box::new(capture),
        }
    }
}

impl fmt::Debug for MicStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MicStream").finish_non_exhaustive()
    }
}

/// Whether the OS echo cancellation is running on the open microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AecStatus {
    On,
    Off,
    /// The OS cannot tell (no AEC query capability).
    Unknown,
}

/// The five sound cues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Listen,
    Heard,
    Done,
    NeedsYou,
    Stop,
}

/// A saved display configuration, opaque to everyone but the backend; undo records keep it as bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topology(pub Vec<u8>);

/// The four display modes Windows offers on Win+P.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    /// Every display shows the same desktop.
    Clone,
    /// The desktop spans the displays.
    Extend,
    /// Only the built-in panel is on.
    Internal,
    /// Only the external displays are on.
    External,
}

/// A GPU adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub luid: u64,
    pub name: String,
    /// Dedicated VRAM in bytes.
    pub vram: u64,
    pub discrete: bool,
}

/// An adapter's VRAM budget and current use, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VramInfo {
    pub budget: u64,
    pub usage: u64,
}

/// A device name as `llama-server --list-devices` prints it, such as `CUDA0`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuDevice(pub String);

/// A running process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub exe: PathBuf,
}

/// One run of one program. A pid is used again after its process ends; with the start time it is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AppInstance {
    pub pid: u32,
    /// When it started, on the backend's own clock; only compared for equality.
    pub started: u64,
}

/// A visible top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub window: WindowId,
    pub app: AppInstance,
    /// The app's program file, lower case and without `.exe`: "chrome".
    pub program: String,
    /// What a person sees of it, in physical pixels.
    pub rect: Rect,
    /// Drawn now: not minimised, and not on another virtual desktop.
    pub on_screen: bool,
    /// A console or terminal, where text followed by Enter runs as a command.
    pub terminal: bool,
}

/// One screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// Where windows go: the screen without the taskbar, in physical pixels.
    pub work: Rect,
    pub primary: bool,
    /// The laptop's own panel.
    pub built_in: bool,
}

/// Where a window was, as the backend needs it to put it back.
#[derive(Clone, PartialEq, Eq)]
pub struct Placement(pub Vec<u8>);

impl fmt::Debug for Placement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Placement")
    }
}

/// Something a store's launcher installed, such as a game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Title {
    pub name: String,
    /// The backend's own key for starting it.
    pub id: String,
    /// The launcher it belongs to, by the name a person uses.
    pub launcher: String,
    /// Where it is installed; its processes run from here.
    pub folder: PathBuf,
}

/// An account a launcher can sign in to with no password typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherAccount {
    /// The launcher's own key for it.
    pub id: String,
    /// The names a person may know it by, the one they chose first.
    pub names: Vec<String>,
    /// The one the launcher starts with.
    pub current: bool,
}

/// A process's CPU priority class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcPriority {
    Idle,
    BelowNormal,
    #[default]
    Normal,
    AboveNormal,
}

/// One end of a pipe handed to a child as stdin or stdout; an opaque backend value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipeHandle(pub u64);

/// How to start a child process. By default the child is bound to Cay: it starts suspended, joins
/// a fresh kill-on-close job, then resumes. `Debug` shows `env` names only, since values can hold
/// keys.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LaunchSpec {
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    pub cwd: Option<PathBuf>,
    /// Not bound to a job: the child outlives its `ChildHandle` and Cay. Only for the crash
    /// relaunch helper.
    pub unbound: bool,
    pub priority: ProcPriority,
    /// Start outside Cay's console.
    pub detached: bool,
    pub stdin: Option<PipeHandle>,
    pub stdout: Option<PipeHandle>,
}

impl fmt::Debug for LaunchSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_names: Vec<&OsString> = self.env.iter().map(|(name, _)| name).collect();
        f.debug_struct("LaunchSpec")
            .field("exe", &self.exe)
            .field("args", &self.args)
            .field("env_names", &env_names)
            .field("cwd", &self.cwd)
            .field("unbound", &self.unbound)
            .field("priority", &self.priority)
            .field("detached", &self.detached)
            .field("stdin", &self.stdin)
            .field("stdout", &self.stdout)
            .finish()
    }
}

/// A launched child; dropping it closes its job, which ends the child (unless it is unbound).
pub struct ChildHandle {
    pub pid: u32,
    _job: Box<dyn Send>,
}

impl ChildHandle {
    /// Wraps a backend's job guard, whose drop ends the child.
    pub fn new(pid: u32, job: impl Send + 'static) -> Self {
        Self {
            pid,
            _job: Box::new(job),
        }
    }
}

impl fmt::Debug for ChildHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildHandle")
            .field("pid", &self.pid)
            .finish()
    }
}

/// A process's memory use in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemInfo {
    /// Includes what the OS charges for the process's GPU allocations (on Windows, WDDM charges
    /// their backing to private commit), so a RAM figure that leaves out VRAM subtracts
    /// `gpu_dedicated` and `gpu_shared`.
    pub private_commit: u64,
    pub working_set: u64,
    /// GPU memory dedicated to the process, summed over adapters; 0 when the GPU counters are
    /// missing or unreadable (`Capabilities::pdh` says whether the machine has them).
    pub gpu_dedicated: u64,
    /// System memory the GPU uses for the process, summed over adapters; 0 as above.
    pub gpu_shared: u64,
}

/// A process's memory priority, for trimming children.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemPriority {
    VeryLow,
    Low,
    Normal,
}

/// What a recycle moved to the Recycle Bin, enough to restore it (the undo record's shape).
#[derive(Clone, PartialEq, Eq)]
pub struct RecycleReceipt {
    pub items: Vec<(PathBuf, SystemTime)>,
    /// Total bytes recycled.
    pub size: u64,
}

// The paths name the user's files, so `Debug` counts them.
impl fmt::Debug for RecycleReceipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecycleReceipt")
            .field("items", &self.items.len())
            .field("size", &self.size)
            .finish()
    }
}

/// Why a recycle failed, and what it left in the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycleError {
    pub cause: PlatformError,
    /// What went to the Bin and could not be put back, ready for [`Files::restore`] once the cause
    /// is cleared. Empty when every path is where it was. Its `Debug` counts the paths.
    ///
    /// [`Files::restore`]: crate::Files::restore
    pub left_in_bin: RecycleReceipt,
}

impl From<PlatformError> for RecycleError {
    fn from(cause: PlatformError) -> Self {
        RecycleError {
            cause,
            left_in_bin: RecycleReceipt {
                items: Vec::new(),
                size: 0,
            },
        }
    }
}

impl fmt::Display for RecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}; {} items left in the Recycle Bin",
            self.cause,
            self.left_in_bin.items.len()
        )
    }
}

impl std::error::Error for RecycleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// The clipboard's contents before Cay pasted, to put back after.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ClipSnapshot {
    pub text: Option<String>,
    /// An image in the backend's own encoding.
    pub image: Option<Vec<u8>>,
}

// The clipboard holds what the user copied, so `Debug` shows only what is present.
impl fmt::Debug for ClipSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClipSnapshot")
            .field("text", &self.text.as_ref().map(|_| ".."))
            .field("image", &self.image.as_ref().map(Vec::len))
            .finish()
    }
}

/// The tray icon's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayIcon {
    Idle,
    Active,
    Paused,
    /// The small dot shown while a fullscreen game is in front.
    Dot,
}

/// A tray notification.
#[derive(Clone, PartialEq, Eq)]
pub struct Toast {
    pub title: String,
    pub body: String,
}

// A toast can name a task's target or recipient, so `Debug` leaves its text out.
impl fmt::Debug for Toast {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Toast(..)")
    }
}

/// One entry of the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuItem {
    pub id: u32,
    pub label: String,
    pub checked: bool,
}

/// A power change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerEvent {
    Suspend,
    Resume,
    /// The machine is now on AC (`true`) or battery.
    AcChanged(bool),
}

/// A radio's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioState {
    On,
    Off,
    /// Off by a hardware switch or policy; Cay cannot turn it on.
    Disabled,
}

/// A stored credential; its `Debug` never prints the bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub Vec<u8>);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// Overwrites bytes that held a secret, in writes the compiler may not drop.
#[allow(unsafe_code)]
pub fn wipe(b: &mut [u8]) {
    for x in b {
        // SAFETY: `x` is a valid, exclusive reference to one byte.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
}

/// The 256-bit key that seals the store's values. It is boxed so a move leaves no copy behind,
/// wiped on drop, and neither printable nor cloneable. On disk it exists only wrapped for the
/// current user.
///
/// ```compile_fail
/// fn cloneable<T: Clone>() {}
/// cloneable::<cay_platform::DataKey>();
/// ```
pub struct DataKey(Box<[u8; 32]>);

impl DataKey {
    /// A new random key.
    pub fn generate(c: &dyn Crypto) -> Self {
        let mut key = Box::new([0u8; 32]);
        c.random(&mut key[..]);
        Self(key)
    }

    /// The key encrypted for the current user, to keep in the credential store.
    pub fn wrap(&self, c: &dyn Crypto) -> Result<Secret> {
        c.protect(&self.0[..]).map(Secret)
    }

    /// The key from [`DataKey::wrap`]'s bytes. `Denied` when they do not open for this user or
    /// do not hold a key of the right length.
    pub fn from_wrapped(c: &dyn Crypto, wrapped: &Secret) -> Result<Self> {
        let mut plain = c.unprotect(&wrapped.0)?;
        let mut key = Box::new([0u8; 32]);
        let fits = plain.len() == key.len();
        if fits {
            key.copy_from_slice(&plain);
        }
        wipe(&mut plain);
        if fits {
            Ok(Self(key))
        } else {
            Err(PlatformError::Denied)
        }
    }

    /// The raw key, for a [`Crypto`] backend only.
    pub fn expose_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl Drop for DataKey {
    fn drop(&mut self) {
        wipe(&mut self.0[..]);
    }
}

impl fmt::Debug for DataKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DataKey(..)")
    }
}

/// Who may connect to a named pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acl {
    /// Only processes of the current user, local only.
    CurrentUser,
}

/// One pipe connection, in two halves so one thread can read while another writes. Dropping the
/// writer ends a read blocked on the reader.
pub struct Conn {
    /// Backend id, for `client_image`.
    pub id: u64,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

impl fmt::Debug for Conn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conn").field("id", &self.id).finish()
    }
}

/// A listening pipe; each client that connects arrives on `incoming`. Dropping it frees the name.
pub struct Listener {
    pub incoming: Receiver<Conn>,
    _server: Box<dyn Send>,
}

impl Listener {
    /// Wraps a backend's pipe server, whose drop frees the name.
    pub fn new(incoming: Receiver<Conn>, server: impl Send + 'static) -> Self {
        Self {
            incoming,
            _server: Box::new(server),
        }
    }
}

impl fmt::Debug for Listener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Listener").finish_non_exhaustive()
    }
}

/// An app from the OS's list. `id` is the backend's own key for starting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub id: String,
    /// Its executable, where the OS says.
    pub exe: Option<PathBuf>,
}

/// A browser whose profiles Cay can open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Browser {
    Chrome,
    Edge,
}

impl Browser {
    /// Its program, as Windows finds it and as [`WindowInfo::program`] names it.
    pub fn program(self) -> &'static str {
        match self {
            Browser::Chrome => "chrome",
            Browser::Edge => "msedge",
        }
    }
}

/// The command line that opens `url`, or a new window with none, in one profile. `None` for a folder or
/// an address that could be read as anything else: the address is https and already percent-encoded, so
/// nothing in it can end its quotes or start a switch.
pub fn browser_args(profile: &str, url: Option<&str>) -> Option<String> {
    let folder = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_');
    if profile.trim().is_empty() || profile.starts_with('-') || !profile.chars().all(folder) {
        return None;
    }
    let start = format!("--profile-directory=\"{profile}\"");
    match url {
        None => Some(format!("{start} --new-window")),
        Some(u) if is_safe_url(u) => Some(format!("{start} \"{u}\"")),
        Some(_) => None,
    }
}

/// An https address with nothing in it that a command line reads.
pub fn is_safe_url(u: &str) -> bool {
    u.strip_prefix("https://").is_some_and(|rest| {
        rest.starts_with(|c: char| c.is_ascii_alphanumeric())
            && rest
                .chars()
                .all(|c| c.is_ascii_graphic() && !"\"'\\<>^`{}|".contains(c))
    })
}

/// Where an app's icon is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconOf {
    /// An entry of the OS's app list, by [`InstalledApp::id`].
    App(String),
    /// A program file's own icon.
    File(PathBuf),
}

/// A well-known user folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KnownFolder {
    LocalAppData,
    RoamingAppData,
    Desktop,
    Documents,
    Downloads,
}

/// Whether the user can be interrupted now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifState {
    AcceptsNotifications,
    Busy,
    /// A fullscreen Direct3D app is in front.
    FullscreenD3d,
    Presentation,
    QuietTime,
    NotPresent,
}

/// Whether the crash path relaunches Cay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelaunchPolicy {
    /// Relaunch through the helper, which stops a crash loop.
    Guarded,
    Never,
}

/// Writes the state history's last rows beside a crash dump. It runs at most once, inside the
/// crashing process, on the crash path's own thread after the dump is written and the relaunch
/// helper started. The crashed thread is stopped meanwhile, so it must not wait on anything that
/// thread may hold; the process ends after a bound whether or not it returns. The backend writes
/// what it is given as is, so keeping user text out of it is the caller's job.
pub type CrashHistory = Box<dyn FnOnce(&mut dyn Write) -> std::io::Result<()> + Send>;

/// A change to the user's session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Lock,
    Unlock,
    EndSession,
    /// The session moved to (`true`) or from Remote Desktop.
    RemoteDesktop(bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_and_an_address_become_one_command_line() {
        assert_eq!(
            browser_args("Profile 1", Some("https://example.com/a?b=c&d=%20")).unwrap(),
            r#"--profile-directory="Profile 1" "https://example.com/a?b=c&d=%20""#
        );
        assert_eq!(
            browser_args("Default", None).unwrap(),
            r#"--profile-directory="Default" --new-window"#
        );
    }

    #[test]
    fn nothing_that_could_add_a_switch_gets_through() {
        for url in [
            "http://example.com",
            "file:///C:/x",
            "javascript:alert(1)",
            "https://",
            "https://-x",
            "https://a.com/\" --load-extension=x",
            "https://a.com/a b",
            "https://a.com\\x",
            "https://a.com/\u{939}",
        ] {
            assert_eq!(browser_args("Default", Some(url)), None, "{url}");
        }
        for folder in ["", " ", "..\\x", "a\" --x", "--x", "a/b"] {
            assert_eq!(browser_args(folder, None), None, "{folder}");
        }
    }
}
