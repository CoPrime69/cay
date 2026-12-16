//! The island's window, its tray icon and the UI thread's message loop (docs/architecture.md,
//! "Island"). `WinOverlay` and `WinTray` can be used from any thread: they only queue a command and
//! post a message, so no other thread ever touches the window. The window procedure only records what
//! arrived; the loop acts on it afterwards, so nothing here runs re-entrantly when a call into
//! Windows sends a message back.

mod draw;
mod gfx;
pub mod layout;
mod outline;
mod tray;
mod uia;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cay_platform::{
    Anchor, Badge, IslandHandler, IslandInput, Key, MenuItem, Mods, Overlay, PlatformError, Rect,
    Result, Scene, Toast, Tray, TrayIcon, View, WindowId,
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetSystemMetricsForDpi,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_NUMPAD0, VK_NUMPAD9, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
    GetMessageTime, GetMessageW, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, KillTimer,
    MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SM_CYCAPTION, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, WM_ACTIVATEAPP, WM_APP, WM_CHAR, WM_CLOSE,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_POWERBROADCAST,
    WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use self::draw::{Palette, Type};
use self::gfx::Gfx;
use self::layout::{HEIGHT_MAX, Layout, WIDTH};
use self::uia::Shared;
use crate::error::from_hresult;

/// Work was queued: wake the loop.
const WM_PUMP: u32 = WM_APP + 1;
/// The tray icon's messages.
const WM_TRAY: u32 = WM_APP + 2;
/// The pointer left, after `TrackMouseEvent`.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// The handler's next wake.
const TIMER_WAKE: usize = 1;
/// Hidden this long, the island is Dormant and gives its drawing device back.
const TIMER_DORMANT: usize = 2;
const DORMANT_AFTER: Duration = Duration::from_secs(5 * 60);

const TOP_MARGIN: f32 = 12.0;
const TITLEBAR_ZONE: f32 = 48.0;
const TITLEBAR_GAP: f32 = 8.0;
const WHEEL_STEP: f32 = 48.0;
const KEY_STEP: f32 = 40.0;
const PAGE_STEP: f32 = 200.0;

/// What other threads ask of the UI thread.
enum Cmd {
    Show(Anchor, Scene, Instant),
    Hide,
    TakeFocus,
    Icon(TrayIcon),
    Menu(Vec<MenuItem>),
    Outlines(Vec<Rect>),
}

/// What the window procedure recorded.
enum Raw {
    Pump,
    Timer(usize),
    Key {
        vk: u16,
        repeat: bool,
        at: Instant,
    },
    KeyUp(u16, Instant),
    Char {
        unit: u16,
        repeat: bool,
        at: Instant,
    },
    Click {
        x: i32,
        y: i32,
        at: Instant,
    },
    Wheel(i32),
    Moved,
    Left,
    Focus(bool),
    Tray(u32),
    Relayout,
    Quit,
}

thread_local! {
    static RAW: RefCell<VecDeque<Raw>> = const { RefCell::new(VecDeque::new()) };
    static UIA: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

/// Records one message's worth of work. A message sent while the loop waits inside `GetMessageW` does
/// not make it return, so the first record posts a message that does.
fn record(hwnd: HWND, raw: Raw) {
    let first = RAW.with(|q| {
        let mut q = q.borrow_mut();
        q.push_back(raw);
        q.len() == 1
    });
    if first {
        // SAFETY: posting takes no pointers.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_PUMP, WPARAM(0), LPARAM(0)) };
    }
}

/// When the input being dispatched happened. A key or click that waited in the queue behind a slow
/// frame came before that frame showed, whatever the time is when the loop reads it.
fn input_time() -> Instant {
    // SAFETY: both only read this thread's clock and its last message's time.
    let (tick, sent) = unsafe { (GetTickCount(), GetMessageTime()) };
    time_of(sent, tick, Instant::now())
}

/// A message's time from Windows' millisecond tick, which wraps about every 49 days.
fn time_of(sent: i32, tick: u32, now: Instant) -> Instant {
    let age = tick.wrapping_sub(sent as u32);
    now.checked_sub(Duration::from_millis(age.into()))
        .unwrap_or(now)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let low = (lp.0 & 0xffff) as i16 as i32;
    let high = ((lp.0 >> 16) & 0xffff) as i16 as i32;
    let repeat = lp.0 & (1 << 30) != 0;
    let raw = match msg {
        WM_PUMP => {
            RAW.with(|q| q.borrow_mut().push_back(Raw::Pump));
            return LRESULT(0);
        }
        WM_TIMER => Raw::Timer(wp.0),
        WM_KEYDOWN | WM_SYSKEYDOWN => Raw::Key {
            vk: wp.0 as u16,
            repeat,
            at: input_time(),
        },
        WM_KEYUP | WM_SYSKEYUP => Raw::KeyUp(wp.0 as u16, input_time()),
        WM_CHAR => Raw::Char {
            unit: wp.0 as u16,
            repeat,
            at: input_time(),
        },
        WM_LBUTTONUP => Raw::Click {
            x: low,
            y: high,
            at: input_time(),
        },
        WM_MOUSEWHEEL => Raw::Wheel(((wp.0 >> 16) & 0xffff) as i16 as i32),
        WM_MOUSEMOVE => Raw::Moved,
        WM_MOUSELEAVE => Raw::Left,
        WM_SETFOCUS => Raw::Focus(true),
        WM_KILLFOCUS => Raw::Focus(false),
        WM_TRAY => Raw::Tray(lp.0 as u32 & 0xffff),
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_POWERBROADCAST => Raw::Relayout,
        WM_DESTROY => {
            uia::window_destroyed(hwnd);
            Raw::Quit
        }
        // The island decides when focus moves; a click never does it on its own.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        // Alt+F4 and the like: nothing closes the island but the app.
        WM_CLOSE => return LRESULT(0),
        WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => {
            let shared = UIA.with(|u| u.borrow().clone());
            return match shared {
                Some(s) => LRESULT(uia::answer(&s, hwnd, wp, lp)),
                // SAFETY: passes the message's own arguments on.
                None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            };
        }
        WM_PAINT | WM_ACTIVATEAPP => {
            // SAFETY: passes the message's own arguments on; default handling validates a paint.
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        _ if msg == tray::taskbar_created() => Raw::Relayout,
        // SAFETY: passes the message's own arguments on.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    };
    record(hwnd, raw);
    LRESULT(0)
}

/// The island as other threads see it.
#[derive(Clone)]
pub struct WinOverlay {
    commands: Sender<Cmd>,
    hwnd: usize,
    last_frame_us: Arc<AtomicU64>,
    frames: Arc<AtomicU64>,
}

impl WinOverlay {
    fn send(&self, c: Cmd) {
        if self.commands.send(c).is_ok() {
            wake(self.hwnd);
        }
    }

    /// Microseconds from the last `show` call to its frame being presented.
    pub fn last_frame_us(&self) -> u64 {
        self.last_frame_us.load(Ordering::Relaxed)
    }

    /// Frames presented so far.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

fn wake(hwnd: usize) {
    // SAFETY: posting takes no pointers, and fails on a window that has gone.
    let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_PUMP, WPARAM(0), LPARAM(0)) };
}

impl Overlay for WinOverlay {
    fn show(&self, anchor: Anchor, scene: Scene) -> Result<()> {
        self.send(Cmd::Show(anchor, scene, Instant::now()));
        Ok(())
    }

    fn hide(&self) {
        self.send(Cmd::Hide);
    }

    fn take_focus(&self) {
        self.send(Cmd::TakeFocus);
    }

    /// Outlines only: a label's text comes with the numbered overlay.
    fn badges(&self, items: &[Badge]) -> Result<()> {
        if items.iter().any(|b| !b.label.is_empty()) {
            return Err(PlatformError::Unsupported);
        }
        self.send(Cmd::Outlines(items.iter().map(|b| b.rect).collect()));
        Ok(())
    }
}

/// The tray icon as other threads see it. The icon appears with the first `menu` call.
#[derive(Clone)]
pub struct WinTray {
    overlay: WinOverlay,
}

impl Tray for WinTray {
    fn set_icon(&self, i: TrayIcon) {
        self.overlay.send(Cmd::Icon(i));
    }

    /// Progress on the icon has no look yet; the island shows it.
    fn set_progress(&self, _: Option<f32>) {}

    /// Toasts need the installer's AppUserModelID.
    fn toast(&self, _: &Toast) -> Result<()> {
        Err(PlatformError::Unsupported)
    }

    fn menu(&self, items: &[MenuItem]) {
        self.overlay.send(Cmd::Menu(items.to_vec()));
    }
}

/// Held for the process's life. `Err` when another `cay.exe` for this user holds it.
pub fn already_running() -> Result<Instance> {
    // SAFETY: the name is static; the handle is owned by the value returned.
    let handle = unsafe { CreateMutexW(None, false, w!("Local\\CayApp")) }.map_err(from_hresult)?;
    // SAFETY: reads this thread's last error, set by the call above.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: this value owns the handle and nothing else uses it.
        let _ = unsafe { CloseHandle(handle) };
        return Err(PlatformError::Busy);
    }
    Ok(Instance(handle))
}

/// See [`already_running`]; the OS frees it when the process ends.
pub struct Instance(#[allow(dead_code)] HANDLE);

/// Wakes the UI thread from any thread.
#[derive(Clone)]
pub struct UiWaker {
    hwnd: usize,
}

impl UiWaker {
    pub fn wake(&self) {
        wake(self.hwnd);
    }
}

/// Where the window goes.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiOptions {
    /// A fixed top-left corner in place of the top of a monitor; tests keep their window off screen.
    pub fixed_origin: Option<(i32, i32)>,
}

/// The UI thread's window and loop. Made and run on one thread.
pub struct UiLoop {
    hwnd: HWND,
    commands: Receiver<Cmd>,
    actions: Receiver<IslandInput>,
    overlay: WinOverlay,
    shared: Arc<Shared>,
    options: UiOptions,
    gfx: Option<Gfx>,
    text: Option<Type>,
    colors: Option<Palette>,
    anchor: Anchor,
    scene: Option<Scene>,
    layout: Layout,
    scroll: f32,
    shown_at: Option<Instant>,
    /// A high surrogate from `WM_CHAR`, waiting for its low half.
    surrogate: Option<u16>,
    tracking_mouse: bool,
    tray: tray::TrayIconState,
    outlines: outline::Outlines,
    timer_set: bool,
}

impl UiLoop {
    /// Creates the hidden window on this thread.
    pub fn new(options: UiOptions) -> Result<(UiLoop, WinOverlay, WinTray, UiWaker)> {
        // SAFETY: only sets a process flag; a later call fails harmlessly.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // SAFETY: a null name asks for this module; the class name is static; a second window in
        // this process finds the class already registered and that failure is harmless.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(from_hresult)?;
            let class = WNDCLASSW {
                style: CS_HREDRAW,
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: w!("CayIsland"),
                ..Default::default()
            };
            RegisterClassW(&class);
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                w!("CayIsland"),
                w!("Cay"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(from_hresult)?;
        let (commands_tx, commands) = unbounded();
        let (actions_tx, actions) = unbounded();
        let shared = Shared::new(hwnd, actions_tx);
        UIA.with(|u| *u.borrow_mut() = Some(shared.clone()));
        let overlay = WinOverlay {
            commands: commands_tx,
            hwnd: hwnd.0 as usize,
            last_frame_us: Arc::new(AtomicU64::new(0)),
            frames: Arc::new(AtomicU64::new(0)),
        };
        let tray = WinTray {
            overlay: overlay.clone(),
        };
        let waker = UiWaker {
            hwnd: hwnd.0 as usize,
        };
        Ok((
            UiLoop {
                hwnd,
                commands,
                actions,
                overlay: overlay.clone(),
                shared,
                options,
                gfx: None,
                text: None,
                colors: None,
                anchor: Anchor::Primary,
                scene: None,
                layout: Layout::default(),
                scroll: 0.0,
                shown_at: None,
                surrogate: None,
                tracking_mouse: false,
                tray: tray::TrayIconState::default(),
                outlines: outline::Outlines::default(),
                timer_set: false,
            },
            overlay,
            tray,
            waker,
        ))
    }

    /// The island's window, so the app can tell it from other apps' windows.
    pub fn window_id(&self) -> WindowId {
        WindowId(self.hwnd.0 as u64)
    }

    /// Runs the message loop until the handler says it is done.
    pub fn run(mut self, handler: &mut dyn IslandHandler) {
        let mut msg = MSG::default();
        handler.on_wake(Instant::now());
        self.pump(handler);
        while !handler.done() {
            // SAFETY: `msg` is a valid out-pointer; no filter takes every message for this thread.
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if got.0 <= 0 {
                break;
            }
            // SAFETY: `msg` came from GetMessageW on this thread.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            self.pump(handler);
        }
        self.tray.remove(self.hwnd);
        // The composition target goes while its window is still there.
        self.gfx = None;
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        // SAFETY: no preconditions; ends any later GetMessageW on this thread.
        unsafe { PostQuitMessage(0) };
        UIA.with(|u| *u.borrow_mut() = None);
    }

    /// Acts on everything recorded and queued, until nothing is left.
    fn pump(&mut self, h: &mut dyn IslandHandler) {
        let mut woken = false;
        loop {
            let mut idle = true;
            while let Some(raw) = RAW.with(|q| q.borrow_mut().pop_front()) {
                idle = false;
                woken |= self.on_raw(raw, h);
            }
            while let Ok(input) = self.actions.try_recv() {
                idle = false;
                h.on_input(input, Instant::now());
            }
            if woken {
                woken = false;
                idle = false;
                h.on_wake(Instant::now());
            }
            while let Ok(cmd) = self.commands.try_recv() {
                idle = false;
                self.on_cmd(cmd, h);
            }
            if idle {
                break;
            }
        }
        self.set_wake_timer(h.next_wake());
    }

    fn set_wake_timer(&mut self, next: Option<Instant>) {
        match next {
            Some(at) => {
                let ms = at.saturating_duration_since(Instant::now()).as_millis() as u32;
                // SAFETY: the window belongs to this thread; no callback, so WM_TIMER is posted.
                unsafe { SetTimer(Some(self.hwnd), TIMER_WAKE, ms.max(1), None) };
                self.timer_set = true;
            }
            None if self.timer_set => {
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_WAKE) };
                self.timer_set = false;
            }
            None => {}
        }
    }

    /// Returns whether the handler should be woken.
    fn on_raw(&mut self, raw: Raw, h: &mut dyn IslandHandler) -> bool {
        let now = Instant::now();
        match raw {
            Raw::Pump => return true,
            Raw::Timer(TIMER_DORMANT) => {
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_DORMANT) };
                self.gfx = None;
                self.text = None;
            }
            Raw::Timer(_) => return true,
            Raw::Key { vk, repeat, at } => {
                if let Some(key) = key_of(vk) {
                    self.scroll_key(key, h);
                    h.on_input(
                        IslandInput::Key {
                            key,
                            mods: mods(),
                            repeat,
                        },
                        at,
                    );
                }
            }
            Raw::KeyUp(vk, at) => {
                if let Some(key) = key_of(vk) {
                    h.on_input(IslandInput::KeyUp(key), at);
                }
            }
            Raw::Char { unit, repeat, at } => {
                if let Some(c) = self.char_of(unit) {
                    h.on_input(IslandInput::Char { c, repeat }, at);
                }
            }
            Raw::Click { x, y, at } => {
                let scale = self.dpi() as f32 / 96.0;
                let hit = self
                    .layout
                    .hit(x as f32 / scale, y as f32 / scale, self.scroll);
                let input = hit.map_or(IslandInput::ClickBody, IslandInput::Control);
                h.on_input(input, at);
            }
            Raw::Wheel(delta) => self.scroll_by(-delta as f32 / 120.0 * WHEEL_STEP, h),
            Raw::Moved => {
                if !self.tracking_mouse {
                    self.tracking_mouse = true;
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: `t` is fully initialised and valid for the call.
                    let _ = unsafe { TrackMouseEvent(&mut t) };
                    h.on_input(IslandInput::Pointer(true), now);
                }
            }
            Raw::Left => {
                self.tracking_mouse = false;
                h.on_input(IslandInput::Pointer(false), now);
            }
            Raw::Focus(focused) => {
                if !focused {
                    self.set_activatable(false);
                }
                let held = if focused { held_keys() } else { Vec::new() };
                h.on_input(IslandInput::Focus { focused, held }, now);
            }
            Raw::Tray(event) => {
                if let Some(id) = self.tray.on_event(self.hwnd, event) {
                    h.on_input(IslandInput::Tray(id), now);
                }
            }
            Raw::Relayout => {
                self.colors = None;
                self.gfx = None;
                self.tray.add_again(self.hwnd);
                self.draw(h, false);
            }
            Raw::Quit => {}
        }
        false
    }

    fn on_cmd(&mut self, cmd: Cmd, h: &mut dyn IslandHandler) {
        match cmd {
            Cmd::Show(anchor, scene, sent) => {
                let new_state = self
                    .scene
                    .as_ref()
                    .is_none_or(|old| kind_changed(&old.view, &scene.view));
                // What was scrolled through was the old text: at its end, a shorter new card would
                // report its own end as seen while its start never was.
                let new_text = self
                    .scene
                    .as_ref()
                    .is_some_and(|old| cards_changed(&old.view, &scene.view));
                if new_state || new_text {
                    self.scroll = 0.0;
                }
                self.anchor = anchor;
                self.shared.update(&scene, new_state);
                self.scene = Some(scene);
                self.shown_at = Some(sent);
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_DORMANT) };
                self.draw(h, true);
            }
            Cmd::Hide => {
                self.scene = None;
                self.shared.update(&Scene::default(), false);
                // SAFETY: the window belongs to this thread.
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                    SetTimer(
                        Some(self.hwnd),
                        TIMER_DORMANT,
                        DORMANT_AFTER.as_millis() as u32,
                        None,
                    );
                }
            }
            Cmd::TakeFocus => {
                self.set_activatable(true);
                // SAFETY: the window belongs to this thread. Windows may refuse the foreground.
                let got = unsafe { SetForegroundWindow(self.hwnd).as_bool() };
                if got {
                    // SAFETY: as above.
                    let _ = unsafe { SetFocus(Some(self.hwnd)) };
                } else {
                    self.set_activatable(false);
                    // A text box nobody can type in must not stay open.
                    h.on_input(
                        IslandInput::Focus {
                            focused: false,
                            held: Vec::new(),
                        },
                        Instant::now(),
                    );
                }
            }
            Cmd::Icon(i) => self.tray.set_look(self.hwnd, i),
            Cmd::Outlines(around) => self.outlines.show(&around),
            Cmd::Menu(items) => self.tray.set_menu(self.hwnd, items),
        }
    }

    /// `WS_EX_NOACTIVATE` stays on except while the island is being given focus.
    fn set_activatable(&self, on: bool) {
        // SAFETY: the window belongs to this thread; only one style bit changes.
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let bit = WS_EX_NOACTIVATE.0 as isize;
            SetWindowLongPtrW(
                self.hwnd,
                GWL_EXSTYLE,
                if on { style & !bit } else { style | bit },
            );
        }
    }

    fn monitor(&self) -> HMONITOR {
        // SAFETY: both only read; a dead window falls back to the nearest monitor.
        unsafe {
            match self.anchor {
                Anchor::Primary => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
                Anchor::MonitorOf(w) => {
                    MonitorFromWindow(HWND(w.0 as *mut _), MONITOR_DEFAULTTONEAREST)
                }
            }
        }
    }

    fn dpi(&self) -> u32 {
        let (mut x, mut y) = (96, 96);
        // SAFETY: both out-pointers are valid; on failure they stay at the default.
        let _ = unsafe { GetDpiForMonitor(self.monitor(), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
        x
    }

    /// The window's top-left corner in pixels.
    fn origin(&self, width: i32, scale: f32, dpi: u32) -> (i32, i32) {
        if let Some(o) = self.options.fixed_origin {
            return o;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is valid and its size is set.
        let _ = unsafe { GetMonitorInfoW(self.monitor(), &mut info) };
        let work = info.rcWork;
        let x = work.left + (work.right - work.left - width) / 2;
        let mut y = work.top + (TOP_MARGIN * scale) as i32;
        if let Anchor::MonitorOf(w) = self.anchor {
            let mut r = RECT::default();
            // SAFETY: `r` is valid for writing; a dead window fails and is skipped.
            if unsafe { GetWindowRect(HWND(w.0 as *mut _), &mut r) }.is_ok()
                && r.top - work.top < (TITLEBAR_ZONE * scale) as i32
            {
                // SAFETY: only reads a system metric.
                let caption = unsafe { GetSystemMetricsForDpi(SM_CYCAPTION, dpi) };
                y = y.max(r.top + caption + (TITLEBAR_GAP * scale) as i32);
            }
        }
        (x, y)
    }

    /// Lays out and paints the current scene, and moves the window to fit it. `reassert`: a new frame
    /// also puts the island back on top. Only the frame's report tells the app it was seen.
    fn draw(&mut self, h: &mut dyn IslandHandler, reassert: bool) {
        let Some(scene) = self.scene.clone() else {
            return;
        };
        let dpi = self.dpi();
        let scale = dpi as f32 / 96.0;
        let w = (WIDTH * scale).ceil() as i32;
        if self.gfx.as_ref().is_some_and(|g| g.dpi != dpi) {
            self.gfx = None;
        }
        if self.text.is_none() {
            self.text = Type::new().ok();
        }
        let Some(text) = self.text.as_mut() else {
            return;
        };
        self.layout = layout::layout(&scene, text);
        if self.layout.follow_end {
            self.scroll = self.layout.max_scroll();
        }
        self.scroll = self.scroll.clamp(0.0, self.layout.max_scroll());
        let height = (self.layout.height * scale).ceil() as i32;
        let (x, y) = self.origin(w, scale, dpi);
        // SAFETY: the window belongs to this thread, and this flag keeps it from activating.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                reassert.then_some(HWND_TOPMOST),
                x,
                y,
                w,
                height,
                SWP_NOACTIVATE,
            )
        };
        if self.gfx.is_none() {
            let full = (HEIGHT_MAX * scale).ceil() as u32;
            self.gfx = Gfx::new(self.hwnd, w as u32, full, dpi).ok();
        }
        let colors = *self.colors.get_or_insert_with(draw::palette);
        let (Some(g), Some(t)) = (self.gfx.as_ref(), self.text.as_ref()) else {
            return;
        };
        let (l, scroll) = (&self.layout, self.scroll);
        if g.frame(|dc| draw::paint(dc, t, l, scroll, &colors))
            .is_err()
        {
            // A lost device: the next frame makes a new one.
            self.gfx = None;
            return;
        }
        // Up only now: before its frame the window would take clicks on nothing, or show the last
        // card that was on it.
        // SAFETY: the window belongs to this thread, and this show cannot activate it.
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
        self.overlay.frames.fetch_add(1, Ordering::Relaxed);
        if let Some(sent) = self.shown_at.take() {
            self.overlay
                .last_frame_us
                .store(sent.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        h.on_input(
            IslandInput::Viewed {
                version: scene.version,
                at_end: self.layout.at_end(self.scroll),
            },
            Instant::now(),
        );
    }

    fn scroll_key(&mut self, key: Key, h: &mut dyn IslandHandler) {
        if !matches!(
            self.scene.as_ref().map(|s| &s.view),
            Some(View::Cards { .. })
        ) {
            return;
        }
        match key {
            Key::Down => self.scroll_by(KEY_STEP, h),
            Key::Up => self.scroll_by(-KEY_STEP, h),
            Key::PageDown => self.scroll_by(PAGE_STEP, h),
            Key::PageUp => self.scroll_by(-PAGE_STEP, h),
            _ => {}
        }
    }

    fn scroll_by(&mut self, by: f32, h: &mut dyn IslandHandler) {
        let to = (self.scroll + by).clamp(0.0, self.layout.max_scroll());
        if to != self.scroll {
            self.scroll = to;
            self.draw(h, false);
        }
    }

    /// Puts a UTF-16 pair back together.
    fn char_of(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.surrogate = Some(unit);
                None
            }
            0xDC00..=0xDFFF => {
                let high = self.surrogate.take()?;
                char::decode_utf16([high, unit]).next()?.ok()
            }
            _ => {
                self.surrogate = None;
                char::from_u32(u32::from(unit)).filter(|c| !c.is_control())
            }
        }
    }
}

fn kind_changed(a: &View, b: &View) -> bool {
    std::mem::discriminant(a) != std::mem::discriminant(b)
}

fn cards_changed(a: &View, b: &View) -> bool {
    matches!((a, b), (View::Cards { cards: x, .. }, View::Cards { cards: y, .. }) if x != y)
}

fn mods() -> Mods {
    // SAFETY: only reads this thread's key state; the high bit means down.
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    Mods {
        ctrl: down(VK_CONTROL.0),
        alt: down(VK_MENU.0),
        shift: down(VK_SHIFT.0),
        win: down(VK_LWIN.0) || down(VK_RWIN.0),
    }
}

/// The keys that answer a card, if already down when the island gains focus.
fn held_keys() -> Vec<Key> {
    let mut keys = vec![VK_RETURN.0, VK_ESCAPE.0, VK_SPACE.0];
    keys.extend(u16::from(b'0')..=u16::from(b'9'));
    keys.extend(VK_NUMPAD0.0..=VK_NUMPAD9.0);
    keys.into_iter()
        // SAFETY: only reads key state; the high bit means down.
        .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
        .filter_map(key_of)
        .collect()
}

/// The keys the island reacts to.
fn key_of(vk: u16) -> Option<Key> {
    const CTRL_Z: u16 = b'Z' as u16;
    Some(match vk {
        v if v == VK_RETURN.0 => Key::Enter,
        v if v == VK_ESCAPE.0 => Key::Escape,
        v if v == VK_BACK.0 => Key::Backspace,
        v if v == VK_DELETE.0 => Key::Delete,
        v if v == VK_TAB.0 => Key::Tab,
        v if v == VK_SPACE.0 => Key::Space,
        v if v == VK_LEFT.0 => Key::Left,
        v if v == VK_RIGHT.0 => Key::Right,
        v if v == VK_UP.0 => Key::Up,
        v if v == VK_DOWN.0 => Key::Down,
        v if v == VK_HOME.0 => Key::Home,
        v if v == VK_END.0 => Key::End,
        v if v == VK_PRIOR.0 => Key::PageUp,
        v if v == VK_NEXT.0 => Key::PageDown,
        CTRL_Z => Key::Char('z'),
        0x30..=0x39 => Key::Char(char::from(vk as u8)),
        v if (VK_NUMPAD0.0..=VK_NUMPAD9.0).contains(&v) => {
            Key::Char(char::from(b'0' + (v - VK_NUMPAD0.0) as u8))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_input_that_waited_in_the_queue_keeps_its_own_time() {
        // Unattended for a day first, so that subtracting 300 ms from `now` cannot underflow.
        let now = Instant::now() + Duration::from_secs(86_400);
        assert_eq!(time_of(1000, 1300, now), now - Duration::from_millis(300));
        assert_eq!(time_of(1300, 1300, now), now);
    }

    #[test]
    fn the_tick_wrapping_changes_nothing() {
        let now = Instant::now() + Duration::from_secs(86_400);
        let sent = u32::MAX - 99;
        assert_eq!(
            time_of(sent as i32, 200, now),
            now - Duration::from_millis(300)
        );
    }
}
