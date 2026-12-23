//! In-memory fakes of every platform trait, for the tests of the crates above this one.
//!
//! Each fake is a [`Fake`]: a [`Log`] of the calls with a side effect, and a state struct whose
//! public fields are the values its queries return. Clones share both, so a test keeps a handle
//! while the `Platform` owns the boxed copy. Events are injected with [`Channel::send`].

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};

use crate::*;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct LogInner {
    calls: Vec<String>,
    fail: HashMap<&'static str, VecDeque<PlatformError>>,
}

/// The calls a fake received that have a side effect, and the errors scripted for its next calls.
///
/// Queries are not recorded, so a test can assert that `check()` and `preview()` acted on nothing.
#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<LogInner>>);

impl Log {
    /// Every recorded call as `method(args)`, oldest first.
    pub fn calls(&self) -> Vec<String> {
        lock(&self.0).calls.clone()
    }

    /// Makes the next call of `method` fail with `e`; several queue up in order.
    pub fn fail_next(&self, method: &'static str, e: PlatformError) {
        lock(&self.0).fail.entry(method).or_default().push_back(e);
    }

    fn record(&self, method: &str, args: String) {
        lock(&self.0).calls.push(format!("{method}({args})"));
    }

    fn act(&self, method: &'static str, args: String) -> Result<()> {
        self.record(method, args);
        self.query(method)
    }

    fn query(&self, method: &'static str) -> Result<()> {
        match lock(&self.0)
            .fail
            .get_mut(method)
            .and_then(VecDeque::pop_front)
        {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// One fake: its call log and its scripted state, shared by every clone.
pub struct Fake<S> {
    pub log: Log,
    state: Arc<Mutex<S>>,
}

impl<S> Fake<S> {
    /// The scripted state; set a field to change what the fake returns.
    ///
    /// Release the guard before calling the fake or dropping a `ChildHandle`, `Listener` or
    /// `MicStream` it made, or the call deadlocks.
    pub fn state(&self) -> MutexGuard<'_, S> {
        lock(&self.state)
    }
}

impl<S> Clone for Fake<S> {
    fn clone(&self) -> Self {
        Self {
            log: self.log.clone(),
            state: Arc::clone(&self.state),
        }
    }
}

impl<S: Default> Default for Fake<S> {
    fn default() -> Self {
        Self {
            log: Log::default(),
            state: Arc::default(),
        }
    }
}

/// An event source; every receiver from `events()` shares its queue.
pub struct Channel<T> {
    tx: Sender<T>,
    rx: Receiver<T>,
}

impl<T> Channel<T> {
    /// Injects an event.
    pub fn send(&self, v: T) {
        // Cannot fail: the channel holds its own receiver.
        let _ = self.tx.send(v);
    }

    fn receiver(&self) -> Receiver<T> {
        self.rx.clone()
    }
}

impl<T> Default for Channel<T> {
    fn default() -> Self {
        let (tx, rx) = unbounded();
        Self { tx, rx }
    }
}

/// Scripted state of [`FakeHotkeys`].
#[derive(Default)]
pub struct HotkeysState {
    pub registered: Vec<(HotkeyId, Chord)>,
    pub events: Channel<HotkeyEvent>,
    next_id: u32,
}

/// Fake [`Hotkeys`]: registers into a list and hands out fresh ids.
pub type FakeHotkeys = Fake<HotkeysState>;

impl Hotkeys for FakeHotkeys {
    fn register(&self, chord: Chord) -> Result<HotkeyId> {
        self.log.act("register", format!("{chord:?}"))?;
        let mut s = self.state();
        if s.registered.iter().any(|(_, c)| *c == chord) {
            return Err(PlatformError::Busy);
        }
        s.next_id += 1;
        let id = HotkeyId(s.next_id);
        s.registered.push((id, chord));
        Ok(id)
    }

    fn unregister(&self, id: HotkeyId) {
        self.log.record("unregister", format!("{id:?}"));
        self.state().registered.retain(|(r, _)| *r != id);
    }

    fn events(&self) -> Receiver<HotkeyEvent> {
        self.state().events.receiver()
    }
}

/// Scripted state of [`FakeInput`].
#[derive(Default)]
pub struct InputState {
    pub pointer: Option<Point>,
    pub last_input_age: Duration,
    /// Calls of `modifier_held` that say true before it says false.
    pub modifier_polls: u32,
}

/// Fake [`Input`]: records what was typed, pressed and clicked; a whole string is one batch.
pub type FakeInput = Fake<InputState>;

/// What `Input` calls return without the `input` lock.
fn need_input(locks: &HeldLocks) -> Result<()> {
    if locks.holds(&Lock::Input) {
        Ok(())
    } else {
        Err(PlatformError::NoLock)
    }
}

impl Input for FakeInput {
    fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        need_input(locks)?;
        if s.chars().any(char::is_control) {
            return Err(PlatformError::Os(87));
        }
        self.log.act("type_text", format!("{s:?}"))?;
        between()
    }

    fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()> {
        need_input(locks)?;
        // The real backend refuses a key no virtual-key code names.
        let named = match k {
            Key::Char(c) => c.is_ascii_alphanumeric(),
            Key::F(n) => (1..=24).contains(&n),
            _ => true,
        };
        if !named {
            return Err(PlatformError::Os(87));
        }
        self.log.act("key", format!("{k:?}, {mods:?}"))
    }

    fn click(&self, locks: &HeldLocks, p: Point, b: Button) -> Result<()> {
        need_input(locks)?;
        self.log.act("click", format!("{p:?}, {b:?}"))
    }

    fn pointer(&self) -> Option<Point> {
        self.state().pointer
    }

    fn scroll(&self, locks: &HeldLocks, p: Point, notches: i32) -> Result<()> {
        need_input(locks)?;
        self.log.act("scroll", format!("{p:?}, {notches}"))
    }

    fn release_all(&self) {
        self.log.record("release_all", String::new());
    }

    fn last_input_age(&self) -> Duration {
        self.state().last_input_age
    }

    fn modifier_held(&self) -> bool {
        let mut s = self.state();
        let held = s.modifier_polls > 0;
        s.modifier_polls = s.modifier_polls.saturating_sub(1);
        held
    }
}

/// Scripted state of [`FakeA11y`]; a window missing from a map is `NotFound`.
#[derive(Default)]
pub struct A11yState {
    /// `None` makes `focused()` return `NotFound`.
    pub focused: Option<Element>,
    /// The elements under each root window; `tree` returns those within its depth.
    pub tree: HashMap<WindowId, Vec<Element>>,
    pub integrity: HashMap<WindowId, Integrity>,
}

/// Fake [`A11y`]: returns scripted element lists per window; records invokes and set values by
/// element key.
pub type FakeA11y = Fake<A11yState>;

impl A11y for FakeA11y {
    fn focused(&self) -> Result<Element> {
        self.log.query("focused")?;
        self.state().focused.clone().ok_or(PlatformError::NotFound)
    }

    fn tree(&self, root: WindowId, depth: u8, _budget: Duration) -> Result<Vec<Element>> {
        self.log.query("tree")?;
        let s = self.state();
        let all = s.tree.get(&root).ok_or(PlatformError::NotFound)?;
        Ok(all.iter().filter(|e| e.depth <= depth).cloned().collect())
    }

    fn refresh(&self, e: &Element) -> Result<Element> {
        self.log.query("refresh")?;
        let s = self.state();
        s.tree
            .values()
            .flatten()
            .find(|x| x.key == e.key)
            .cloned()
            .ok_or(PlatformError::NotFound)
    }

    fn inner_text(&self, _: &Element) -> Result<String> {
        self.log.query("inner_text")?;
        Ok(String::new())
    }

    fn invoke(&self, e: &Element) -> Result<()> {
        self.log.act("invoke", e.key.to_string())
    }

    fn set_value(&self, e: &Element, v: &str) -> Result<()> {
        self.log.act("set_value", format!("{}, {v:?}", e.key))
    }

    fn integrity(&self, w: WindowId) -> Result<Integrity> {
        self.log.query("integrity")?;
        self.state()
            .integrity
            .get(&w)
            .copied()
            .ok_or(PlatformError::NotFound)
    }

    fn release(&self) {
        self.log.record("release", String::new());
    }
}

/// Scripted state of [`FakeWindows`].
#[derive(Default)]
pub struct WindowsState {
    pub foreground: Option<WindowId>,
    pub titles: HashMap<WindowId, String>,
    pub events: Channel<WindowEvent>,
    pub list: Vec<WindowInfo>,
    /// What sits over every point, when it is not the foreground window.
    pub over_all: Option<WindowId>,
    /// A window on top, such as the island, and where it is.
    pub on_top: Option<(Rect, WindowId)>,
    /// What `process` gives.
    pub processes: HashMap<WindowId, ProcInfo>,
    pub monitors: Vec<Monitor>,
    /// Windows a person cannot resize.
    pub fixed: Vec<WindowId>,
    /// Windows that cover their monitor.
    pub full: Vec<WindowId>,
    /// Windows that stay when asked to close.
    pub stubborn: Vec<WindowId>,
}

/// Fake [`Windows`]: `bring_forward` makes its window the foreground.
pub type FakeWindows = Fake<WindowsState>;

impl Windows for FakeWindows {
    fn foreground(&self) -> Option<WindowId> {
        self.state().foreground
    }

    fn list(&self) -> Result<Vec<WindowInfo>> {
        self.log.query("list")?;
        Ok(self.state().list.clone())
    }

    fn fullscreen(&self, w: WindowId) -> Result<bool> {
        self.log.query("fullscreen")?;
        Ok(self.state().full.contains(&w))
    }

    fn window_at(&self, p: Point) -> Option<WindowId> {
        let s = self.state();
        let within = |r: &Rect| (r.x..r.x + r.w).contains(&p.x) && (r.y..r.y + r.h).contains(&p.y);
        if let Some((_, top)) = s.on_top.filter(|(r, _)| within(r)) {
            return Some(top);
        }
        s.over_all.or(s.foreground)
    }

    fn events(&self) -> Receiver<WindowEvent> {
        self.state().events.receiver()
    }

    fn allow_set_foreground(&self, pid: u32) -> Result<()> {
        self.log.act("allow_set_foreground", pid.to_string())
    }

    fn bring_forward(&self, w: WindowId) -> Result<()> {
        self.log.act("bring_forward", format!("{w:?}"))?;
        self.state().foreground = Some(w);
        Ok(())
    }

    fn close(&self, w: WindowId) -> Result<()> {
        self.log.act("close", format!("{w:?}"))?;
        let mut s = self.state();
        if !s.list.iter().any(|i| i.window == w) {
            return Err(PlatformError::NotFound);
        }
        if !s.stubborn.contains(&w) {
            s.list.retain(|i| i.window != w);
            if s.foreground == Some(w) {
                s.foreground = s.list.first().map(|i| i.window);
            }
        }
        Ok(())
    }

    fn title(&self, w: WindowId) -> Result<String> {
        self.log.query("title")?;
        self.state()
            .titles
            .get(&w)
            .cloned()
            .ok_or(PlatformError::NotFound)
    }

    fn process(&self, w: WindowId) -> Result<ProcInfo> {
        self.log.query("process")?;
        let s = self.state();
        s.processes.get(&w).cloned().ok_or(PlatformError::NotFound)
    }

    fn monitors(&self) -> Result<Vec<Monitor>> {
        self.log.query("monitors")?;
        Ok(self.state().monitors.clone())
    }

    /// A window's place is its rectangle in `list`.
    fn placement(&self, w: WindowId) -> Result<Placement> {
        self.log.query("placement")?;
        let s = self.state();
        if s.fixed.contains(&w) {
            return Err(PlatformError::Unsupported);
        }
        let info = s.list.iter().find(|i| i.window == w);
        let r = info.ok_or(PlatformError::NotFound)?.rect;
        let sides = [r.x, r.y, r.w, r.h];
        Ok(Placement(
            sides.iter().flat_map(|v| v.to_le_bytes()).collect(),
        ))
    }

    fn place(&self, w: WindowId, to: Rect) -> Result<()> {
        self.log.act("place", format!("{w:?}, {to:?}"))?;
        let mut s = self.state();
        let info = s.list.iter_mut().find(|i| i.window == w);
        let info = info.ok_or(PlatformError::NotFound)?;
        (info.rect, info.on_screen) = (to, true);
        Ok(())
    }

    fn put_back(&self, w: WindowId, p: &Placement) -> Result<()> {
        self.log.act("put_back", format!("{w:?}"))?;
        let side = |i: usize| {
            let b = p.0.get(i * 4..i * 4 + 4).and_then(|b| b.try_into().ok());
            b.map(i32::from_le_bytes).ok_or(PlatformError::Os(87))
        };
        let rect = Rect {
            x: side(0)?,
            y: side(1)?,
            w: side(2)?,
            h: side(3)?,
        };
        let mut s = self.state();
        let info = s.list.iter_mut().find(|i| i.window == w);
        info.ok_or(PlatformError::NotFound)?.rect = rect;
        Ok(())
    }
}

/// Scripted state of [`FakeOverlay`].
#[derive(Default)]
pub struct OverlayState {
    /// The scene on screen, or `None` while hidden.
    pub shown: Option<(Anchor, Scene)>,
    pub badges: Vec<Badge>,
    /// The page in the ordinary window.
    pub page: Option<Page>,
    pub meter: Meter,
}

/// Fake [`Overlay`]: captures the scene and badges on screen.
pub type FakeOverlay = Fake<OverlayState>;

impl Overlay for FakeOverlay {
    fn show(&self, anchor: Anchor, scene: Scene) -> Result<()> {
        self.log.act("show", format!("{anchor:?}, {scene:?}"))?;
        self.state().shown = Some((anchor, scene));
        Ok(())
    }

    fn hide(&self) {
        self.log.record("hide", String::new());
        self.state().shown = None;
    }

    fn withhold(&self, on: bool) {
        self.log.record("withhold", on.to_string());
        if on {
            self.state().shown = None;
        }
    }

    fn take_focus(&self) {
        self.log.record("take_focus", String::new());
    }

    fn badges(&self, items: &[Badge]) -> Result<()> {
        self.log.act("badges", format!("{items:?}"))?;
        self.state().badges = items.to_vec();
        Ok(())
    }

    fn point(&self, to: Point) -> Result<()> {
        self.log.act("point", format!("{to:?}"))
    }

    fn meter(&self) -> Meter {
        self.state().meter.clone()
    }

    fn page(&self, page: Option<Page>, raise: bool) -> Result<()> {
        let title = page.as_ref().map(|p| p.title.as_str());
        self.log.act("page", format!("{title:?}, {raise}"))?;
        self.state().page = page;
        Ok(())
    }
}

/// Scripted state of [`FakeAudio`].
pub struct AudioState {
    pub devices: Vec<AudioDevice>,
    pub aec: AecStatus,
    /// Frames sent here go to the open microphones, which share one queue as `events()` receivers do.
    pub mic: Channel<Frame>,
    /// Sends here reach `device_changes` receivers.
    pub changes: Channel<()>,
    pub volume: u8,
    /// Every file given to `play_wav`.
    pub played: Vec<Vec<u8>>,
    /// How loud the output is.
    pub output_level: f32,
    open_mics: usize,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            aec: AecStatus::On,
            mic: Channel::default(),
            changes: Channel::default(),
            volume: 50,
            played: Vec::new(),
            output_level: 0.0,
            open_mics: 0,
        }
    }
}

/// Closes a fake microphone when its `MicStream` drops, as stopping the capture would.
struct FakeCapture {
    state: Arc<Mutex<AudioState>>,
}

impl Drop for FakeCapture {
    fn drop(&mut self) {
        lock(&self.state).open_mics -= 1;
    }
}

/// Fake [`Audio`]: a microphone fed with injected frames, scripted devices whose default roles
/// `set_default` moves one at a time, recorded cues. `set_default.console`, `.multimedia` and
/// `.communications` script a refusal of that role alone, which leaves the roles before it moved.
pub type FakeAudio = Fake<AudioState>;

impl FakeAudio {
    /// Microphones opened whose `MicStream` has not dropped yet.
    pub fn open_mics(&self) -> usize {
        self.state().open_mics
    }
}

impl Audio for FakeAudio {
    fn open_mic(&self, want_aec: bool, source: MicSource) -> Result<(MicStream, AecStatus)> {
        self.log
            .act("open_mic", format!("{want_aec}, {source:?}"))?;
        let mut s = self.state();
        s.open_mics += 1;
        let capture = FakeCapture {
            state: Arc::clone(&self.state),
        };
        Ok((MicStream::new(s.mic.receiver(), capture), s.aec))
    }

    fn device_changes(&self) -> Result<Receiver<()>> {
        self.log.query("device_changes")?;
        Ok(self.state().changes.receiver())
    }

    fn devices(&self) -> Result<Vec<AudioDevice>> {
        self.log.query("devices")?;
        Ok(self.state().devices.clone())
    }

    fn volume(&self) -> Result<u8> {
        self.log.query("volume")?;
        Ok(self.state().volume)
    }

    fn set_volume(&self, percent: u8) -> Result<()> {
        self.log.act("set_volume", percent.to_string())?;
        self.state().volume = percent.min(100);
        Ok(())
    }

    fn set_default(&self, id: &DeviceId, roles: Roles) -> Result<()> {
        self.log.act("set_default", format!("{id:?}, {roles:?}"))?;
        let mut s = self.state();
        let output = s
            .devices
            .iter()
            .find(|d| d.id == *id)
            .ok_or(PlatformError::NotFound)?
            .output;
        // Only the roles given move; a switch that misses one leaves it on the old device.
        let mut set = |method: &'static str, role: fn(&mut Roles) -> &mut bool| {
            self.log.query(method)?;
            for d in s.devices.iter_mut().filter(|d| d.output == output) {
                *role(&mut d.default_for) = d.id == *id;
            }
            Ok(())
        };
        if roles.console {
            set("set_default.console", |r| &mut r.console)?;
        }
        if roles.multimedia {
            set("set_default.multimedia", |r| &mut r.multimedia)?;
        }
        if roles.communications {
            set("set_default.communications", |r| &mut r.communications)?;
        }
        Ok(())
    }

    fn set_ducking_opt_out(&self) -> Result<()> {
        self.log.act("set_ducking_opt_out", String::new())
    }

    fn play_cue(&self, cue: Cue) {
        self.log.record("play_cue", format!("{cue:?}"));
    }

    fn play_wav(&self, wav: &[u8]) -> Result<()> {
        self.log.act("play_wav", format!("{} bytes", wav.len()))?;
        self.state().played.push(wav.to_vec());
        Ok(())
    }

    fn output_level(&self) -> Option<Box<dyn Fn() -> f32>> {
        let state = Arc::clone(&self.state);
        Some(Box::new(move || lock(&state).output_level))
    }

    fn play(&self, sound: Vec<i16>, rate: u32) {
        self.log
            .record("play", format!("{} samples, {rate}", sound.len()));
    }

    fn speak(&self, line: &str) {
        self.log.record("speak", line.to_owned());
    }

    fn hush(&self) {
        self.log.record("hush", String::new());
    }
}

/// Scripted state of [`FakeDisplay`].
pub struct DisplayState {
    pub mode: DisplayMode,
    pub brightness: u8,
}

impl Default for DisplayState {
    fn default() -> Self {
        Self {
            mode: DisplayMode::Internal,
            brightness: 50,
        }
    }
}

/// Fake [`Display`]: `set_mode` and `set_topology` change the mode it reports. Its topology is
/// the mode as one byte; any other bytes are refused, as the backend refuses bytes it did not
/// write.
pub type FakeDisplay = Fake<DisplayState>;

/// In declaration order, so a mode's byte is its index.
const MODES: [DisplayMode; 4] = [
    DisplayMode::Clone,
    DisplayMode::Extend,
    DisplayMode::Internal,
    DisplayMode::External,
];

impl Display for FakeDisplay {
    fn topology(&self) -> Result<Topology> {
        self.log.query("topology")?;
        Ok(Topology(vec![self.state().mode as u8]))
    }

    fn set_topology(&self, t: Topology) -> Result<()> {
        self.log.act("set_topology", format!("{t:?}"))?;
        let mode = match t.0[..] {
            [b] => MODES.get(usize::from(b)).copied(),
            _ => None,
        };
        // ERROR_INVALID_PARAMETER, as the backend gives for bytes it did not write.
        self.state().mode = mode.ok_or(PlatformError::Os(87))?;
        Ok(())
    }

    fn mode(&self) -> Result<DisplayMode> {
        self.log.query("mode")?;
        Ok(self.state().mode)
    }

    fn set_mode(&self, m: DisplayMode) -> Result<()> {
        self.log.act("set_mode", format!("{m:?}"))?;
        self.state().mode = m;
        Ok(())
    }

    fn brightness(&self) -> Result<u8> {
        self.log.query("brightness")?;
        Ok(self.state().brightness)
    }

    fn set_brightness(&self, percent: u8) -> Result<()> {
        self.log.act("set_brightness", percent.to_string())?;
        self.state().brightness = percent.min(100);
        Ok(())
    }
}

/// Scripted state of [`FakeGpu`].
#[derive(Default)]
pub struct GpuState {
    pub adapters: Vec<Adapter>,
    /// VRAM per adapter luid; an absent luid is `NotFound`.
    pub budgets: HashMap<u64, VramInfo>,
    /// 3D use per pid; absent pids report 0.0.
    pub process_3d: HashMap<u32, f32>,
    /// The `--list-devices` entry per adapter luid; it matches only a list that names it, and an
    /// absent luid matches nothing.
    pub devices: HashMap<u64, GpuDevice>,
}

/// Fake [`Gpu`]: scripted adapters, per-adapter budgets and devices, and per-process 3D use.
pub type FakeGpu = Fake<GpuState>;

impl Gpu for FakeGpu {
    fn adapters(&self) -> Result<Vec<Adapter>> {
        self.log.query("adapters")?;
        Ok(self.state().adapters.clone())
    }

    fn budget(&self, a: &Adapter) -> Result<VramInfo> {
        self.log.query("budget")?;
        self.state()
            .budgets
            .get(&a.luid)
            .copied()
            .ok_or(PlatformError::NotFound)
    }

    fn process_3d_use(&self, pid: u32) -> Result<f32> {
        self.log.query("process_3d_use")?;
        Ok(self.state().process_3d.get(&pid).copied().unwrap_or(0.0))
    }

    fn match_device(&self, a: &Adapter, list: &str) -> Option<GpuDevice> {
        // Matches only when `list` has a line naming the device, as `  CUDA0: ...`.
        let s = self.state();
        let dev = s.devices.get(&a.luid)?;
        list.lines()
            .any(|l| l.trim_start().split(':').next() == Some(dev.0.as_str()))
            .then(|| dev.clone())
    }
}

/// What a test does at each launch.
pub type LaunchHook = Box<dyn Fn(&LaunchSpec) + Send>;

/// Scripted state of [`FakeProcesses`].
#[derive(Default)]
pub struct ProcessesState {
    pub procs: Vec<ProcInfo>,
    pub memory: HashMap<u32, MemInfo>,
    /// Every launch line, secrets included, for tests that must check them.
    pub launched: Vec<LaunchSpec>,
    /// Called during each launch, while the pipes its line names are still open.
    pub on_launch: Option<LaunchHook>,
    /// Pids of launched children whose `ChildHandle` was dropped while they ran, in order.
    pub killed: Vec<u32>,
    next_pid: u32,
    watchers: Vec<(u32, Sender<()>)>,
    /// Pids that have exited, so a later `watch_exit` fires at once as the OS wait would.
    exited: Vec<u32>,
}

fn fire_exit(s: &mut ProcessesState, pid: u32) {
    s.exited.push(pid);
    s.watchers.retain(|(p, tx)| {
        if *p == pid {
            let _ = tx.send(());
        }
        *p != pid
    });
}

/// Ends a fake child when its `ChildHandle` drops, as closing the job would.
struct FakeJob {
    pid: u32,
    state: Arc<Mutex<ProcessesState>>,
}

impl Drop for FakeJob {
    fn drop(&mut self) {
        let mut s = lock(&self.state);
        // A child that already exited has nothing left to kill.
        if !s.exited.contains(&self.pid) {
            s.killed.push(self.pid);
            fire_exit(&mut s, self.pid);
        }
    }
}

/// Fake [`Processes`]: launches scripted children; a bound one dies when its handle drops.
pub type FakeProcesses = Fake<ProcessesState>;

impl FakeProcesses {
    /// Ends process `pid`, firing its `watch_exit` receivers.
    pub fn exit(&self, pid: u32) {
        fire_exit(&mut self.state(), pid);
    }
}

impl Processes for FakeProcesses {
    fn enumerate(&self) -> Result<Vec<ProcInfo>> {
        self.log.query("enumerate")?;
        Ok(self.state().procs.clone())
    }

    fn launch(&self, spec: &LaunchSpec) -> Result<ChildHandle> {
        self.log.act("launch", format!("{spec:?}"))?;
        let mut s = self.state();
        if let Some(hook) = &s.on_launch {
            hook(spec);
        }
        s.launched.push(spec.clone());
        s.next_pid += 1;
        let pid = s.next_pid;
        // The OS reuses pids: this is a new process, not the one that exited.
        s.exited.retain(|&p| p != pid);
        if spec.unbound {
            // No job: dropping the handle leaves the child running.
            return Ok(ChildHandle::new(pid, ()));
        }
        Ok(ChildHandle::new(
            pid,
            FakeJob {
                pid,
                state: Arc::clone(&self.state),
            },
        ))
    }

    fn watch_exit(&self, pid: u32) -> Receiver<()> {
        let (tx, rx) = bounded(1);
        let mut s = self.state();
        if s.exited.contains(&pid) {
            let _ = tx.send(());
        } else {
            s.watchers.push((pid, tx));
        }
        rx
    }

    fn set_priority(&self, pid: u32, p: ProcPriority) -> Result<()> {
        self.log.act("set_priority", format!("{pid}, {p:?}"))
    }

    fn memory(&self, pid: u32) -> Result<MemInfo> {
        self.log.query("memory")?;
        self.state()
            .memory
            .get(&pid)
            .copied()
            .ok_or(PlatformError::NotFound)
    }
}

/// Scripted state of [`FakeConsole`] (none).
#[derive(Default)]
pub struct ConsoleState;

/// Fake [`Console`]: records what was written to which pid.
pub type FakeConsole = Fake<ConsoleState>;

impl Console for FakeConsole {
    fn write_input(&self, pid: u32, text: &str) -> Result<()> {
        self.log.act("write_input", format!("{pid}, {text:?}"))
    }
}

/// Scripted state of [`FakeMemory`] (none).
#[derive(Default)]
pub struct MemoryState;

/// Fake [`Memory`]: records trims and priorities.
pub type FakeMemory = Fake<MemoryState>;

impl Memory for FakeMemory {
    fn trim(&self, pid: u32) -> Result<()> {
        self.log.act("trim", pid.to_string())
    }

    fn set_priority(&self, pid: u32, p: MemPriority) -> Result<()> {
        self.log.act("set_priority", format!("{pid}, {p:?}"))
    }
}

/// Scripted state of [`FakeFiles`].
#[derive(Default)]
pub struct FilesState {
    /// Paths in the fake Recycle Bin.
    pub bin: Vec<PathBuf>,
    /// The Recycle Bin's size limit per volume root; an absent volume is `NotFound`.
    pub quotas: HashMap<PathBuf, u64>,
    /// Makes the next recycle fail with this error after its first `n` paths reached the Bin and
    /// could not be put back.
    pub strand_next: Option<(usize, PlatformError)>,
    /// Folders that exist; a path's children are the folders whose parent it is.
    pub dirs: BTreeSet<PathBuf>,
}

/// Fake [`Files`]: a Recycle Bin as a list of paths, `stop` asked before each one, and a set of
/// folders that a recycle takes out and a restore puts back; nothing on disk changes.
pub type FakeFiles = Fake<FilesState>;

impl Files for FakeFiles {
    fn recycle(
        &self,
        paths: &[PathBuf],
        stop: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<RecycleReceipt, RecycleError> {
        self.log.act("recycle", format!("{paths:?}"))?;
        let strand = self.state().strand_next.take();
        if let Some((n, cause)) = strand {
            let n = n.min(paths.len());
            self.state().bin.extend_from_slice(&paths[..n]);
            let now = SystemTime::now();
            return Err(RecycleError {
                cause,
                left_in_bin: RecycleReceipt {
                    items: paths[..n].iter().map(|p| (p.clone(), now)).collect(),
                    size: 0,
                },
            });
        }
        let moved: Vec<PathBuf> = paths.iter().take_while(|_| !stop()).cloned().collect();
        let mut s = self.state();
        s.bin.extend_from_slice(&moved);
        for p in &moved {
            s.dirs.remove(p);
        }
        drop(s);
        let now = SystemTime::now();
        Ok(RecycleReceipt {
            items: moved.into_iter().map(|p| (p, now)).collect(),
            size: 0,
        })
    }

    fn restore(&self, r: &RecycleReceipt) -> Result<()> {
        self.log.act("restore", format!("{:?}", r.items))?;
        let mut s = self.state();
        s.bin.retain(|p| !r.items.iter().any(|(q, _)| q == p));
        s.dirs.extend(r.items.iter().map(|(p, _)| p.clone()));
        Ok(())
    }

    fn bin_quota(&self, vol: &Path) -> Result<u64> {
        self.log.query("bin_quota")?;
        self.state()
            .quotas
            .get(vol)
            .copied()
            .ok_or(PlatformError::NotFound)
    }

    fn create_dir(&self, path: &Path) -> Result<()> {
        self.log.act("create_dir", format!("{path:?}"))?;
        let mut s = self.state();
        if s.dirs.contains(path) {
            return Err(PlatformError::Busy);
        }
        if !path.parent().is_some_and(|p| s.dirs.contains(p)) {
            return Err(PlatformError::NotFound);
        }
        s.dirs.insert(path.to_path_buf());
        Ok(())
    }

    fn rename_no_replace(&self, from: &Path, to: &Path) -> Result<()> {
        self.log
            .act("rename_no_replace", format!("{from:?}, {to:?}"))?;
        let mut s = self.state();
        if s.dirs.contains(to) {
            return Err(PlatformError::Busy);
        }
        if !s.dirs.remove(from) {
            return Err(PlatformError::NotFound);
        }
        s.dirs.insert(to.to_path_buf());
        Ok(())
    }

    fn dir_is_empty(&self, path: &Path) -> Result<bool> {
        self.log.query("dir_is_empty")?;
        let s = self.state();
        if !s.dirs.contains(path) {
            return Err(PlatformError::NotFound);
        }
        Ok(!s.dirs.iter().any(|d| d.parent() == Some(path)))
    }

    fn remove_staging_dir(&self, path: &Path) -> Result<()> {
        self.log.act("remove_staging_dir", format!("{path:?}"))?;
        if !path.to_string_lossy().ends_with(STAGING_SUFFIX) {
            return Err(PlatformError::Denied);
        }
        let mut s = self.state();
        if !s.dirs.contains(path) {
            return Err(PlatformError::NotFound);
        }
        if s.dirs.iter().any(|d| d.parent() == Some(path)) {
            return Err(PlatformError::Busy);
        }
        s.dirs.remove(path);
        Ok(())
    }

    /// Only separators and control characters; the backends hold the real OS's rules.
    fn clean_name(&self, raw: &str) -> Option<String> {
        let kept: String = raw
            .chars()
            .filter(|c| !c.is_control() && !"/\\".contains(*c))
            .collect();
        let name = kept.trim();
        (!name.is_empty()).then(|| name.to_string())
    }
}

/// Scripted state of [`FakeClipboard`]: its contents.
#[derive(Default)]
pub struct ClipboardState {
    pub text: Option<String>,
    pub image: Option<Vec<u8>>,
}

/// Fake [`Clipboard`]: holds text and an image in memory.
pub type FakeClipboard = Fake<ClipboardState>;

impl Clipboard for FakeClipboard {
    fn save(&self) -> Result<ClipSnapshot> {
        self.log.query("save")?;
        let s = self.state();
        Ok(ClipSnapshot {
            text: s.text.clone(),
            image: s.image.clone(),
        })
    }

    fn set_text(&self, text: &str, exclude_history: bool) -> Result<()> {
        self.log
            .act("set_text", format!("{text:?}, {exclude_history}"))?;
        let mut s = self.state();
        s.text = Some(text.to_owned());
        s.image = None;
        Ok(())
    }

    fn restore(&self, snap: ClipSnapshot) -> Result<()> {
        self.log.act("restore", String::new())?;
        let mut s = self.state();
        s.text = snap.text;
        s.image = snap.image;
        Ok(())
    }
}

/// Scripted state of [`FakeTray`] (none).
#[derive(Default)]
pub struct TrayState;

/// Fake [`Tray`]: records every call.
pub type FakeTray = Fake<TrayState>;

impl Tray for FakeTray {
    fn set_icon(&self, i: TrayIcon) {
        self.log.record("set_icon", format!("{i:?}"));
    }

    fn set_progress(&self, p: Option<f32>) {
        self.log.record("set_progress", format!("{p:?}"));
    }

    fn toast(&self, t: &Toast) -> Result<()> {
        self.log.act("toast", format!("{t:?}"))
    }

    fn menu(&self, items: &[MenuItem]) {
        self.log.record("menu", format!("{items:?}"));
    }
}

/// Scripted state of [`FakePower`].
pub struct PowerState {
    pub on_ac: bool,
    pub events: Channel<PowerEvent>,
}

impl Default for PowerState {
    fn default() -> Self {
        Self {
            on_ac: true,
            events: Channel::default(),
        }
    }
}

/// Fake [`Power`]: scripted AC state and injected events.
pub type FakePower = Fake<PowerState>;

impl Power for FakePower {
    fn on_ac(&self) -> bool {
        self.state().on_ac
    }

    fn events(&self) -> Receiver<PowerEvent> {
        self.state().events.receiver()
    }
}

/// Scripted state of [`FakeRadios`].
pub struct RadiosState {
    pub wifi: RadioState,
    pub bluetooth: RadioState,
}

impl Default for RadiosState {
    fn default() -> Self {
        Self {
            wifi: RadioState::On,
            bluetooth: RadioState::On,
        }
    }
}

/// Fake [`Radios`]: `set_wifi` and `set_bluetooth` switch the state they report; a `Disabled` radio
/// is `Denied`.
pub type FakeRadios = Fake<RadiosState>;

impl Radios for FakeRadios {
    fn wifi_state(&self) -> Result<RadioState> {
        self.log.query("wifi_state")?;
        Ok(self.state().wifi)
    }

    fn set_wifi(&self, on: bool) -> Result<()> {
        self.log.act("set_wifi", on.to_string())?;
        let mut s = self.state();
        if s.wifi == RadioState::Disabled {
            return Err(PlatformError::Denied);
        }
        s.wifi = if on { RadioState::On } else { RadioState::Off };
        Ok(())
    }

    fn bluetooth_state(&self) -> Result<RadioState> {
        self.log.query("bluetooth_state")?;
        Ok(self.state().bluetooth)
    }

    fn set_bluetooth(&self, on: bool) -> Result<()> {
        self.log.act("set_bluetooth", on.to_string())?;
        let mut s = self.state();
        if s.bluetooth == RadioState::Disabled {
            return Err(PlatformError::Denied);
        }
        s.bluetooth = if on { RadioState::On } else { RadioState::Off };
        Ok(())
    }
}

/// Scripted state of [`FakeSettings`].
#[derive(Default)]
pub struct SettingsState {
    /// Cay starts with Windows.
    pub autostart: bool,
}

/// Fake [`Settings`]: records every call.
pub type FakeSettings = Fake<SettingsState>;

impl Settings for FakeSettings {
    fn set_gpu_preference(&self, exe: &Path) -> Result<()> {
        self.log.act("set_gpu_preference", format!("{exe:?}"))
    }

    fn autostart(&self, on: bool) -> Result<()> {
        self.log.act("autostart", on.to_string())?;
        self.state().autostart = on;
        Ok(())
    }

    fn autostarts(&self) -> Result<bool> {
        Ok(self.state().autostart)
    }
}

/// Scripted state of [`FakeSecrets`]: the stored credentials.
#[derive(Default)]
pub struct SecretsState {
    pub store: HashMap<String, Secret>,
}

/// Fake [`Secrets`]: a credential map; the log never shows a secret's bytes.
pub type FakeSecrets = Fake<SecretsState>;

impl Secrets for FakeSecrets {
    fn get(&self, name: &str) -> Result<Option<Secret>> {
        self.log.query("get")?;
        Ok(self.state().store.get(name).cloned())
    }

    fn put(&self, name: &str, s: &Secret) -> Result<()> {
        self.log.act("put", format!("{name:?}, {s:?}"))?;
        self.state().store.insert(name.to_owned(), s.clone());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        self.log.act("delete", format!("{name:?}"))?;
        self.state()
            .store
            .remove(name)
            .map(|_| ())
            .ok_or(PlatformError::NotFound)
    }
}

/// Prefix the fake `protect` adds, so a test can see a value was protected.
pub const PROTECT_MARKER: &[u8] = b"fake-protected:";

/// Scripted state of [`FakeCrypto`].
#[derive(Default)]
pub struct CryptoState {
    /// The (message, signature, public key) triples `verify_p256` accepts; any other
    /// combination is bad, so a test sees a check over the wrong bytes or key fail.
    pub good_sigs: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)>,
    counter: u64,
    v7_ms: u64,
}

impl CryptoState {
    /// The next value of a deterministic splitmix64 sequence.
    fn next(&mut self) -> u64 {
        self.counter = self.counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.counter;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

/// FNV-1a, one lane per seed: the stand-in for every hash in [`FakeCrypto`]. Not cryptography.
fn fnv_lanes(data: &[u8], out: &mut [u8]) {
    for (lane, chunk) in out.chunks_mut(8).enumerate() {
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ lane as u64;
        for b in data {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        chunk.copy_from_slice(&h.to_le_bytes()[..chunk.len()]);
    }
}

/// XORs with a stream from the key and nonce, so a test sees no plaintext in a sealed value.
fn fake_cipher(key: &DataKey, nonce: &[u8], data: &[u8]) -> Vec<u8> {
    let mut stream = vec![0u8; data.len()];
    fnv_lanes(&[&key.expose_bytes()[..], nonce].concat(), &mut stream);
    data.iter().zip(stream).map(|(d, s)| d ^ s).collect()
}

/// Covers the key, nonce, associated data and body, so a change to any of them fails to open.
fn fake_tag(key: &DataKey, nonce: &[u8], aad: &[u8], body: &[u8]) -> [u8; 16] {
    let len = (aad.len() as u64).to_le_bytes();
    let mut tag = [0u8; 16];
    fnv_lanes(
        &[&key.expose_bytes()[..], nonce, &len, aad, body].concat(),
        &mut tag,
    );
    tag
}

/// Fake [`Crypto`]: identity plus a marker for protect, a deterministic stand-in hash (not
/// SHA-256), deterministic random bytes and UUIDs, a signature oracle, and a stand-in for
/// AES-GCM with the same layout that fails closed in the same cases.
pub type FakeCrypto = Fake<CryptoState>;

impl Crypto for FakeCrypto {
    fn protect(&self, b: &[u8]) -> Result<Vec<u8>> {
        self.log.query("protect")?;
        Ok([PROTECT_MARKER, b].concat())
    }

    fn unprotect(&self, b: &[u8]) -> Result<Vec<u8>> {
        self.log.query("unprotect")?;
        b.strip_prefix(PROTECT_MARKER)
            .map(<[u8]>::to_vec)
            .ok_or(PlatformError::Denied)
    }

    fn sha256(&self, r: &mut dyn Read) -> Result<[u8; 32]> {
        self.log.query("sha256")?;
        let mut data = Vec::new();
        // A reader error without an OS code has no better variant; `Os(0)` only says the read failed.
        r.read_to_end(&mut data)
            .map_err(|e| PlatformError::Os(e.raw_os_error().unwrap_or(0).into()))?;
        let mut out = [0u8; 32];
        fnv_lanes(&data, &mut out);
        Ok(out)
    }

    fn random(&self, out: &mut [u8]) {
        let mut s = self.state();
        for chunk in out.chunks_mut(8) {
            let n = s.next().to_le_bytes();
            chunk.copy_from_slice(&n[..chunk.len()]);
        }
    }

    fn verify_p256(&self, msg: &[u8], sig: &[u8], pubkey: &[u8]) -> Result<bool> {
        self.log.query("verify_p256")?;
        Ok(self
            .state()
            .good_sigs
            .iter()
            .any(|(m, s, k)| m == msg && s == sig && k == pubkey))
    }

    fn uuid_v4(&self) -> String {
        let n = self.state().next() & 0xffff_ffff_ffff;
        format!("00000000-0000-4000-8000-{n:012x}")
    }

    fn seal(&self, key: &DataKey, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        self.log.query("seal")?;
        let mut nonce = [0u8; 12];
        self.random(&mut nonce);
        let body = fake_cipher(key, &nonce, plaintext);
        let tag = fake_tag(key, &nonce, aad, &body);
        Ok([&[1u8][..], &nonce, &body, &tag].concat())
    }

    fn open(&self, key: &DataKey, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        self.log.query("open")?;
        if sealed.len() < 29 || sealed[0] != 1 {
            return Err(PlatformError::Denied);
        }
        let (nonce, rest) = sealed[1..].split_at(12);
        let (body, tag) = rest.split_at(rest.len() - 16);
        if fake_tag(key, nonce, aad, body) != tag {
            return Err(PlatformError::Denied);
        }
        Ok(fake_cipher(key, nonce, body))
    }

    fn uuid_v7(&self) -> [u8; 16] {
        let mut s = self.state();
        s.v7_ms += 1;
        let mut b = [0u8; 16];
        b[..6].copy_from_slice(&s.v7_ms.to_be_bytes()[2..]);
        b[6] = 0x70;
        b[8] = 0x80;
        b[9..].copy_from_slice(&s.next().to_le_bytes()[..7]);
        b
    }
}

/// Scripted state of [`FakeIpc`].
#[derive(Default)]
pub struct IpcState {
    /// What `client_image` reports for every connection.
    pub client_image: PathBuf,
    listeners: HashMap<String, Sender<Conn>>,
    next_id: u64,
}

/// The read half of an in-memory pipe; reads end when the other side's writer or this side's
/// writer drops.
struct PipeReader {
    rx: Receiver<Vec<u8>>,
    own_writer: Receiver<()>,
    buf: VecDeque<u8>,
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.buf.is_empty() {
            let next = match self.rx.try_recv() {
                Ok(bytes) => Some(bytes),
                Err(_) => crossbeam_channel::select! {
                    recv(self.rx) -> got => got.ok(),
                    // Only ever disconnects: the writer sends nothing on it.
                    recv(self.own_writer) -> _ => None,
                },
            };
            match next {
                Some(bytes) => self.buf.extend(bytes),
                None => return Ok(0),
            }
        }
        self.buf.read(out)
    }
}

/// The write half of an in-memory pipe.
struct PipeWriter {
    tx: Sender<Vec<u8>>,
    _alive: Sender<()>,
}

impl Write for PipeWriter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if !b.is_empty() {
            self.tx
                .send(b.to_vec())
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// One end of a pipe, as a `Conn`.
fn pipe_end(id: u64, tx: Sender<Vec<u8>>, rx: Receiver<Vec<u8>>) -> Conn {
    let (alive, own_writer) = bounded(0);
    Conn {
        id,
        reader: Box::new(PipeReader {
            rx,
            own_writer,
            buf: VecDeque::new(),
        }),
        writer: Box::new(PipeWriter { tx, _alive: alive }),
    }
}

/// Frees a fake pipe name when its `Listener` drops, as closing the pipe server would.
struct FakePipeServer {
    name: String,
    state: Arc<Mutex<IpcState>>,
}

impl Drop for FakePipeServer {
    fn drop(&mut self) {
        lock(&self.state).listeners.remove(&self.name);
    }
}

/// Fake [`Ipc`]: named in-memory pipes; `connect` hands the server end to the listener.
pub type FakeIpc = Fake<IpcState>;

impl Ipc for FakeIpc {
    fn listen(&self, name: &str, acl: Acl) -> Result<Listener> {
        self.log.act("listen", format!("{name:?}, {acl:?}"))?;
        let mut s = self.state();
        if s.listeners.contains_key(name) {
            return Err(PlatformError::Busy);
        }
        let (tx, rx) = unbounded();
        s.listeners.insert(name.to_owned(), tx);
        Ok(Listener::new(
            rx,
            FakePipeServer {
                name: name.to_owned(),
                state: Arc::clone(&self.state),
            },
        ))
    }

    fn connect(&self, name: &str) -> Result<Conn> {
        self.log.act("connect", format!("{name:?}"))?;
        let mut s = self.state();
        let listener = s
            .listeners
            .get(name)
            .ok_or(PlatformError::NotFound)?
            .clone();
        s.next_id += 1;
        let id = s.next_id;
        let (to_server, from_client) = unbounded();
        let (to_client, from_server) = unbounded();
        listener
            .send(pipe_end(id, to_client, from_client))
            .map_err(|_| PlatformError::NotFound)?;
        Ok(pipe_end(id, to_server, from_server))
    }

    fn client_image(&self, _c: &Conn) -> Result<PathBuf> {
        self.log.query("client_image")?;
        Ok(self.state().client_image.clone())
    }
}

/// Scripted state of [`FakeShell`].
pub struct ShellState {
    pub apps: Vec<InstalledApp>,
    pub apps_reads: usize,
    pub folders: HashMap<KnownFolder, PathBuf>,
    pub integrity: Integrity,
    pub notif: NotifState,
    /// Seconds into the day.
    pub time: u32,
    /// The icons there are, by what they are read from.
    pub icons: Vec<(IconOf, Icon)>,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            apps: Vec::new(),
            apps_reads: 0,
            folders: HashMap::new(),
            integrity: Integrity::Medium,
            notif: NotifState::AcceptsNotifications,
            time: 0,
            icons: Vec::new(),
        }
    }
}

/// Fake [`Shell`]: scripted folders and states; records what was opened.
pub type FakeShell = Fake<ShellState>;

impl Shell for FakeShell {
    fn known_folder(&self, k: KnownFolder) -> Result<PathBuf> {
        self.log.query("known_folder")?;
        self.state()
            .folders
            .get(&k)
            .cloned()
            .ok_or(PlatformError::NotFound)
    }

    fn open(&self, target: &str) -> Result<()> {
        self.log.act("open", format!("{target:?}"))
    }

    fn integrity_of_foreground(&self) -> Result<Integrity> {
        self.log.query("integrity_of_foreground")?;
        Ok(self.state().integrity)
    }

    fn notification_state(&self) -> Result<NotifState> {
        self.log.query("notification_state")?;
        Ok(self.state().notif)
    }

    fn time_of_day(&self) -> u32 {
        self.state().time
    }

    fn installed_apps(&self) -> Result<Vec<InstalledApp>> {
        self.log.query("installed_apps")?;
        let mut s = self.state();
        s.apps_reads += 1;
        Ok(s.apps.clone())
    }

    fn launch_app(&self, app: &InstalledApp) -> Result<()> {
        self.log.act("launch_app", format!("{:?}", app.id))
    }

    fn open_in_browser(&self, browser: Browser, profile: &str, url: Option<&str>) -> Result<()> {
        let args = crate::browser_args(profile, url).ok_or(PlatformError::Denied)?;
        self.log
            .act("open_in_browser", format!("{} {args}", browser.program()))
    }

    fn icon(&self, of: &IconOf, _: u32) -> Result<Icon> {
        self.log.query("icon")?;
        let s = self.state();
        let found = s.icons.iter().find(|(from, _)| from == of);
        found.map(|(_, i)| i.clone()).ok_or(PlatformError::NotFound)
    }
}

/// Scripted state of [`FakeLaunchers`].
#[derive(Default)]
pub struct LaunchersState {
    pub titles: Vec<Title>,
    /// Each launcher's accounts, by its name.
    pub accounts: HashMap<String, Vec<LauncherAccount>>,
}

/// Fake [`Launchers`]: `use_account` makes that account the current one.
pub type FakeLaunchers = Fake<LaunchersState>;

impl Launchers for FakeLaunchers {
    fn titles(&self) -> Result<Vec<Title>> {
        self.log.query("titles")?;
        Ok(self.state().titles.clone())
    }

    fn start(&self, t: &Title) -> Result<()> {
        self.log.act("start", format!("{:?}", t.id))
    }

    fn accounts(&self, launcher: &str) -> Result<Vec<LauncherAccount>> {
        self.log.query("accounts")?;
        let s = self.state();
        Ok(s.accounts.get(launcher).cloned().unwrap_or_default())
    }

    fn use_account(&self, launcher: &str, id: &str, stop: &mut dyn FnMut() -> bool) -> Result<()> {
        if stop() {
            return Err(PlatformError::Cancelled);
        }
        self.log.act("use_account", format!("{launcher}, {id}"))?;
        let mut s = self.state();
        let all = s.accounts.get_mut(launcher);
        let all = all.ok_or(PlatformError::NotFound)?;
        if !all.iter().any(|a| a.id == id) {
            return Err(PlatformError::NotFound);
        }
        for a in all {
            a.current = a.id == id;
        }
        Ok(())
    }
}

/// Scripted state of [`FakeCrash`] (none).
#[derive(Default)]
pub struct CrashState;

/// Fake [`Crash`]: records `install` and installs nothing; the history hook is dropped unrun.
pub type FakeCrash = Fake<CrashState>;

impl Crash for FakeCrash {
    fn install(
        &self,
        dump_dir: &Path,
        keep: usize,
        relaunch: RelaunchPolicy,
        _history: CrashHistory,
    ) -> Result<()> {
        self.log
            .act("install", format!("{dump_dir:?}, {keep}, {relaunch:?}"))
    }
}

/// Scripted state of [`FakeSession`].
#[derive(Default)]
pub struct SessionState {
    pub events: Channel<SessionEvent>,
}

/// Fake [`Session`]: injected session events.
pub type FakeSession = Fake<SessionState>;

impl Session for FakeSession {
    fn events(&self) -> Receiver<SessionEvent> {
        self.state().events.receiver()
    }
}

/// Handles to every fake inside a [`platform()`], for scripting and inspection.
#[derive(Clone, Default)]
pub struct Fakes {
    pub hotkeys: FakeHotkeys,
    pub input: FakeInput,
    pub a11y: FakeA11y,
    pub windows: FakeWindows,
    pub overlay: FakeOverlay,
    pub audio: FakeAudio,
    pub display: FakeDisplay,
    pub gpu: FakeGpu,
    pub processes: FakeProcesses,
    pub console: FakeConsole,
    pub memory: FakeMemory,
    pub files: FakeFiles,
    pub clipboard: FakeClipboard,
    pub tray: FakeTray,
    pub power: FakePower,
    pub radios: FakeRadios,
    pub settings: FakeSettings,
    pub secrets: FakeSecrets,
    pub crypto: FakeCrypto,
    pub ipc: FakeIpc,
    pub shell: FakeShell,
    pub launchers: FakeLaunchers,
    pub crash: FakeCrash,
    pub session: FakeSession,
}

/// A whole `Platform` of fakes with every capability on, and the handles that script it.
pub fn platform() -> (Platform, Fakes) {
    let f = Fakes::default();
    let caps = Capabilities {
        aec_query: true,
        radios_api: true,
        ifileop_cancel: true,
        undelete_verb: true,
        policy_config: true,
        uia: true,
        dxgi_budget: true,
        pdh: true,
        console_attach: true,
    };
    let p = Platform {
        hotkeys: Box::new(f.hotkeys.clone()),
        input: Box::new(f.input.clone()),
        a11y: Box::new(f.a11y.clone()),
        windows: Box::new(f.windows.clone()),
        overlay: Box::new(f.overlay.clone()),
        audio: Box::new(f.audio.clone()),
        display: Box::new(f.display.clone()),
        gpu: Box::new(f.gpu.clone()),
        processes: Box::new(f.processes.clone()),
        console: Box::new(f.console.clone()),
        memory: Box::new(f.memory.clone()),
        files: Box::new(f.files.clone()),
        clipboard: Box::new(f.clipboard.clone()),
        tray: Box::new(f.tray.clone()),
        power: Box::new(f.power.clone()),
        radios: Box::new(f.radios.clone()),
        settings: Box::new(f.settings.clone()),
        secrets: Box::new(f.secrets.clone()),
        crypto: Box::new(f.crypto.clone()),
        ipc: Box::new(f.ipc.clone()),
        shell: Box::new(f.shell.clone()),
        launchers: Box::new(f.launchers.clone()),
        crash: Box::new(f.crash.clone()),
        session: Box::new(f.session.clone()),
        caps,
    };
    (p, f)
}
