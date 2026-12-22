//! The island's window, its tray icon and the UI thread's message loop (docs/architecture.md,
//! "Island"). `WinOverlay` and `WinTray` can be used from any thread: they only queue a command and
//! post a message, so no other thread ever touches the window. The window procedure only records what
//! arrived; the loop acts on it afterwards, so nothing here runs re-entrantly when a call into
//! Windows sends a message back.

mod companion;
mod draw;
mod gfx;
pub mod layout;
mod motion;
mod outline;
mod page;
mod pointer;
mod screen;
mod tray;
mod uia;
mod waveform;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cay_platform::{
    Anchor, Badge, CardView, ControlId, IslandHandler, IslandInput, Key, MenuItem, Meter, Mods,
    Overlay, Page, PageInput, PlatformError, Point, Rect, Result, Scene, Toast, Tray, TrayIcon,
    View, WindowId,
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::UiaRootObjectId;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_NUMPAD0, VK_NUMPAD9, VK_OEM_COMMA, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE,
    GetCursorPos, GetMessageTime, GetMessageW, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    KillTimer, MA_NOACTIVATE, MSG, PM_REMOVE, PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_ACTIVATEAPP, WM_APP, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_GETOBJECT, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_POWERBROADCAST, WM_QUIT, WM_SETFOCUS, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

use self::draw::{CANVAS_H, CANVAS_W, Content, Frame, Palette, Type};
use self::gfx::Gfx;
use self::layout::{Layout, Seen};
use self::motion::{Next, Stage};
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
/// The next frame of something slow: a blink, breathing, a spinner.
const TIMER_FRAME: usize = 3;
/// The pointer starts to fade.
const TIMER_POINTER: usize = 4;
/// Frames are never closer than this, also while no display is there to wait for.
const FRAME_LEAST: Duration = Duration::from_millis(4);

const WHEEL_STEP: f32 = 48.0;
const KEY_STEP: f32 = 40.0;
const PAGE_STEP: f32 = 200.0;

/// What other threads ask of the UI thread.
enum Cmd {
    Show(Anchor, Scene, Instant),
    Hide,
    Withhold(bool),
    TakeFocus,
    Icon(TrayIcon),
    Menu(Vec<MenuItem>),
    Outlines(Vec<Rect>),
    /// The pointer glides there.
    Point(Point),
    /// A page for the ordinary window, and whether to bring it to the front.
    Page(Option<Page>, bool),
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
    Moved {
        x: i32,
        y: i32,
    },
    Left,
    Focus(bool),
    Tray(u32),
    Relayout,
    ScreenTaken,
    Page(page::PageRaw),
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
        // Alt+M is the island's; Windows would beep for a window with no menu.
        WM_SYSCHAR if matches!(wp.0 as u8, b'm' | b'M') => return LRESULT(0),
        WM_LBUTTONUP => Raw::Click {
            x: low,
            y: high,
            at: input_time(),
        },
        WM_MOUSEWHEEL => Raw::Wheel(((wp.0 >> 16) & 0xffff) as i16 as i32),
        WM_MOUSEMOVE => Raw::Moved { x: low, y: high },
        WM_MOUSELEAVE => Raw::Left,
        WM_SETFOCUS => Raw::Focus(true),
        WM_KILLFOCUS => Raw::Focus(false),
        WM_TRAY => Raw::Tray(lp.0 as u32 & 0xffff),
        screen::WM_BAR if screen::is_fullscreen(wp) => Raw::ScreenTaken,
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
    meter: Meter,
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

    fn withhold(&self, on: bool) {
        self.send(Cmd::Withhold(on));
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

    fn point(&self, to: Point) -> Result<()> {
        self.send(Cmd::Point(to));
        Ok(())
    }

    fn meter(&self) -> Meter {
        self.meter.clone()
    }

    fn page(&self, page: Option<Page>, raise: bool) -> Result<()> {
        self.send(Cmd::Page(page, raise));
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
    /// How much of the body has been in view; Tab can jump past some of it.
    seen: Seen,
    /// The control with the focus ring in the last layout.
    ringed: Option<ControlId>,
    /// What showed before, while it fades out.
    old: Option<(Layout, f32)>,
    stage: Stage,
    /// The next frame is due with the display's next refresh.
    animating: bool,
    /// ...and not before this.
    due: Instant,
    framed: Instant,
    frame_timer: bool,
    dpi: u32,
    /// The part of the window that takes clicks, in pixels.
    region: [i32; 4],
    visible: bool,
    /// A game has the whole screen, so nothing is drawn over it.
    withheld: bool,
    /// The control under the pointer.
    hot: Option<ControlId>,
    /// The last [`IslandInput::Viewed`] sent.
    viewed: Option<(u64, bool)>,
    shown_at: Option<Instant>,
    /// A high surrogate from `WM_CHAR`, waiting for its low half.
    surrogate: Option<u16>,
    tracking_mouse: bool,
    tray: tray::TrayIconState,
    outlines: outline::Outlines,
    pointer: pointer::Pointer,
    /// The pointer changes with the next frame.
    gliding: bool,
    page: page::PageWindow,
    timer_set: bool,
    /// When the app wants to be woken next.
    wake_at: Option<Instant>,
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
        let page = page::PageWindow::new(hwnd, actions_tx.clone())?;
        let shared = Shared::new(hwnd, actions_tx, IslandInput::Control);
        UIA.with(|u| *u.borrow_mut() = Some(shared.clone()));
        let overlay = WinOverlay {
            commands: commands_tx,
            hwnd: hwnd.0 as usize,
            last_frame_us: Arc::new(AtomicU64::new(0)),
            frames: Arc::new(AtomicU64::new(0)),
            meter: Meter::default(),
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
                seen: Seen::default(),
                ringed: None,
                old: None,
                stage: Stage::new(Instant::now()),
                animating: false,
                due: Instant::now(),
                framed: Instant::now(),
                frame_timer: false,
                dpi: 96,
                region: [0; 4],
                visible: false,
                withheld: false,
                hot: None,
                viewed: None,
                shown_at: None,
                surrogate: None,
                tracking_mouse: false,
                tray: tray::TrayIconState::default(),
                outlines: outline::Outlines::default(),
                pointer: pointer::Pointer::default(),
                gliding: false,
                page,
                timer_set: false,
                wake_at: None,
            },
            overlay,
            tray,
            waker,
        ))
    }

    /// The island and the ordinary window, so the app can tell them from other apps' windows.
    pub fn window_ids(&self) -> Vec<WindowId> {
        vec![WindowId(self.hwnd.0 as u64), self.page.window_id()]
    }

    /// Runs the message loop until the handler says it is done.
    pub fn run(mut self, handler: &mut dyn IslandHandler) {
        let mut msg = MSG::default();
        handler.on_wake(Instant::now());
        self.pump(handler);
        while !handler.done() {
            if !self.take_message(&mut msg) {
                break;
            }
            self.pump(handler);
            if self.animating {
                let now = Instant::now();
                if now >= self.due {
                    self.frame(handler);
                    self.set_wake_timer(handler.next_wake());
                } else {
                    self.framed = now;
                }
            }
            self.marks();
        }
        self.tray.remove(self.hwnd);
        self.page.end();
        // The composition target goes while its window is still there.
        self.gfx = None;
        // SAFETY: the window belongs to this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        // SAFETY: no preconditions; ends any later GetMessageW on this thread.
        unsafe { PostQuitMessage(0) };
        UIA.with(|u| *u.borrow_mut() = None);
    }

    /// Dispatches what Windows has for this thread: between two frames everything that is there, and
    /// at rest it sleeps until something comes. False ends the loop.
    fn take_message(&mut self, msg: &mut MSG) -> bool {
        if !self.animating && !self.gliding && !self.outlines.moving() {
            // SAFETY: `msg` is a valid out-pointer; no filter takes every message for this thread.
            if unsafe { GetMessageW(msg, None, 0, 0) }.0 <= 0 {
                return false;
            }
            dispatch(msg);
            return true;
        }
        // SAFETY: waits for the display's next refresh, and takes no arguments.
        unsafe { DwmFlush() };
        if let Some(early) = FRAME_LEAST.checked_sub(self.framed.elapsed()) {
            std::thread::sleep(early);
        }
        // SAFETY: as above.
        while unsafe { PeekMessageW(msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            dispatch(msg);
        }
        true
    }

    /// Acts on everything recorded and queued, until nothing is left.
    fn pump(&mut self, h: &mut dyn IslandHandler) {
        // Each frame sets the timer anew, which would put the wake off for as long as something moves.
        let mut woken = self.wake_at.is_some_and(|at| at <= Instant::now());
        loop {
            let mut idle = true;
            while let Some(raw) = RAW.with(|q| q.borrow_mut().pop_front()) {
                idle = false;
                woken |= self.on_raw(raw, h);
            }
            while let Ok(input) = self.actions.try_recv() {
                idle = false;
                let input = match input {
                    // Through accessibility too, a field's button sends what is in its box.
                    IslandInput::Page(PageInput::Press(id)) => {
                        IslandInput::Page(self.page.press(id))
                    }
                    other => other,
                };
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
        self.wake_at = next;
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
                self.colors = None;
                h.on_input(IslandInput::Dormant, now);
            }
            Raw::Timer(TIMER_FRAME) => self.animating = true,
            Raw::Timer(TIMER_POINTER) => {
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_POINTER) };
                self.gliding = true;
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
                // On its way out there is nothing left to press.
                if self.scene.is_some() {
                    let hit = self.hit(x, y);
                    h.on_input(hit.map_or(IslandInput::ClickBody, IslandInput::Control), at);
                }
            }
            Raw::Wheel(delta) => self.scroll_by(-delta as f32 / 120.0 * WHEEL_STEP, h),
            Raw::Moved { x, y } => {
                let hot = self.hit(x, y);
                if hot != self.hot {
                    let last = std::mem::replace(&mut self.hot, hot);
                    self.animating = true;
                    self.open_why(last, h);
                }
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
                    self.open_steps(h);
                }
            }
            Raw::Left => {
                self.tracking_mouse = false;
                let last = self.hot.take();
                self.animating |= self.visible;
                h.on_input(IslandInput::Pointer(false), now);
                self.open_why(last, h);
                self.open_steps(h);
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
                self.draw(h, false, false);
            }
            Raw::ScreenTaken => h.on_input(IslandInput::ScreenTaken, now),
            Raw::Page(raw) => {
                if let Some(input) = self.page.on_raw(raw) {
                    h.on_input(IslandInput::Page(input), now);
                }
            }
            Raw::Quit => {}
        }
        false
    }

    fn on_cmd(&mut self, cmd: Cmd, h: &mut dyn IslandHandler) {
        match cmd {
            Cmd::Show(..) | Cmd::Outlines(_) | Cmd::Point(_) if self.withheld => {}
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
                self.anchor = anchor;
                self.shared.update(&scene, new_state);
                self.scene = Some(scene);
                self.shown_at = Some(sent);
                // SAFETY: the window belongs to this thread.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_DORMANT) };
                self.draw(h, new_state || new_text, true);
            }
            Cmd::Hide => {
                self.scene = None;
                self.viewed = None;
                self.hot = None;
                self.ringed = None;
                self.shared.update(&Scene::default(), false);
                self.old = Some((std::mem::take(&mut self.layout), self.scroll));
                self.stage.leave(Instant::now());
                self.frame(h);
            }
            Cmd::Withhold(on) => {
                self.withheld = on;
                if on {
                    self.vanish();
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
            Cmd::Outlines(around) => {
                self.outlines.show(&around);
                match around.last() {
                    // The newest one: its lower right, where the arrow hides the least of it.
                    Some(r) => self.point(
                        Point {
                            x: r.x + r.w * 3 / 4,
                            y: r.y + r.h * 3 / 4,
                        },
                        true,
                    ),
                    None => {
                        self.pointer.let_go();
                        self.gliding = true;
                    }
                }
            }
            Cmd::Point(to) => self.point(to, false),
            Cmd::Page(page, raise) => self.page.show(page, raise),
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

    fn monitor_dpi(&self) -> u32 {
        let (mut x, mut y) = (96, 96);
        // SAFETY: both out-pointers are valid; on failure they stay at the default.
        let _ = unsafe { GetDpiForMonitor(self.monitor(), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
        x
    }

    /// The window's top-left corner in pixels: the middle of the top edge of the monitor's work area.
    fn origin(&self, width: i32) -> (i32, i32) {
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
        (work.left + (work.right - work.left - width) / 2, work.top)
    }

    /// The control at a point of the window, in pixels.
    fn hit(&self, x: i32, y: i32) -> Option<ControlId> {
        let scale = self.dpi as f32 / 96.0;
        let left = (CANVAS_W - self.layout.width) / 2.0;
        self.layout
            .hit(x as f32 / scale - left, y as f32 / scale, self.scroll)
    }

    /// A running task is one line until the pointer is on it.
    fn open_steps(&mut self, h: &mut dyn IslandHandler) {
        if matches!(
            self.scene.as_ref().map(|s| &s.view),
            Some(View::Progress { .. })
        ) {
            self.draw(h, true, false);
        }
    }

    /// What is off normal is a few words until the pointer is on them.
    fn open_why(&mut self, last: Option<ControlId>, h: &mut dyn IslandHandler) {
        let trouble = self.scene.as_ref().and_then(|s| s.trouble.as_ref());
        let on = trouble.map(|t| t.line.id);
        if on.is_some() && last != self.hot && (last == on || self.hot == on) {
            self.draw(h, false, false);
        }
    }

    /// Lays out the current scene and starts towards it. `fresh`: it is another view, so it starts at
    /// its top and fades in where the old one fades out. `reassert` also puts the island back on top.
    fn draw(&mut self, h: &mut dyn IslandHandler, fresh: bool, reassert: bool) {
        let Some(scene) = self.scene.as_ref() else {
            return;
        };
        if self.text.is_none() {
            self.text = Type::new().ok();
        }
        let Some(text) = self.text.as_mut() else {
            return;
        };
        let next = layout::layout(scene, self.tracking_mouse, self.hot, text);
        // The first words said bring a header with them.
        let fresh = fresh || next.header.is_empty() != self.layout.header.is_empty();
        let last = std::mem::replace(&mut self.layout, next);
        if fresh {
            if last.width > 0.0 {
                self.old = Some((last, self.scroll));
            }
            self.scroll = 0.0;
            self.seen = Seen::default();
        }
        let ring = scene.focus;
        if ring != self.ringed {
            self.ringed = ring;
            if let Some(id) = ring {
                self.scroll = self.layout.reveal(id, self.scroll);
            }
        }
        if self.layout.follow_end {
            self.scroll = self.layout.max_scroll();
            self.seen.scrolled(&self.layout, 0.0, self.scroll);
        }
        self.scroll = self.scroll.clamp(0.0, self.layout.max_scroll());
        self.dpi = self.monitor_dpi();
        let (w, height) = self.canvas();
        let (x, y) = self.origin(w);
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
        self.load_look();
        self.stage.aim(&self.layout, fresh, Instant::now());
        self.frame(h);
    }

    /// The window's size in pixels: room for the largest island, which moves inside it.
    fn canvas(&self) -> (i32, i32) {
        let scale = self.dpi as f32 / 96.0;
        (
            (CANVAS_W * scale).ceil() as i32,
            (CANVAS_H * scale).ceil() as i32,
        )
    }

    fn load_look(&mut self) -> Palette {
        if self.colors.is_none() {
            self.stage.set_reduced(draw::reduced_motion());
            self.stage.set_on_battery(waveform::on_battery());
        }
        *self.colors.get_or_insert_with(draw::palette)
    }

    /// Moves everything on to now, presents it and says when the next frame is due. Only a frame that
    /// shows the whole view tells the app it was seen.
    fn frame(&mut self, h: &mut dyn IslandHandler) {
        let now = Instant::now();
        self.framed = now;
        self.animating = false;
        self.due = now;
        self.stage.hear(self.overlay.meter.get());
        self.stage.step(now);
        if self.stage.gone(now) {
            self.went_away();
            return;
        }
        if self.stage.old_gone(now) {
            self.old = None;
        }
        if !self.present(now) {
            // A lost device: the next thing to show makes a new one.
            self.gfx = None;
            return;
        }
        match self.stage.next(now) {
            Next::Now => self.animating = true,
            Next::From(at) => {
                self.animating = true;
                self.due = at;
            }
            Next::At(at) => {
                let ms = at.saturating_duration_since(now).as_millis() as u32;
                // SAFETY: the window belongs to this thread; no callback, so WM_TIMER is posted.
                unsafe { SetTimer(Some(self.hwnd), TIMER_FRAME, ms.max(1), None) };
                self.frame_timer = true;
            }
            Next::Never => self.stop_frames(),
        }
        let Some(version) = self.scene.as_ref().map(|s| s.version) else {
            return;
        };
        if !self.stage.readable(now) {
            return;
        }
        self.seen.drawn(&self.layout, self.scroll);
        let seen = (version, self.seen.at_end(&self.layout, self.scroll));
        if self.viewed != Some(seen) {
            self.viewed = Some(seen);
            let (version, at_end) = seen;
            h.on_input(IslandInput::Viewed { version, at_end }, Instant::now());
        }
    }

    /// The next frame of the pointer and the outlines, if one is due.
    fn marks(&mut self) {
        let now = Instant::now();
        self.outlines.step(now);
        if !self.gliding {
            return;
        }
        self.gliding = false;
        match self.pointer.step(now) {
            pointer::Need::Frame => self.gliding = true,
            pointer::Need::At(at) => {
                let ms = at.saturating_duration_since(now).as_millis() as u32;
                // SAFETY: the window belongs to this thread; no callback, so WM_TIMER is posted.
                unsafe { SetTimer(Some(self.hwnd), TIMER_POINTER, ms.max(1), None) };
            }
            pointer::Need::Nothing => {}
        }
    }

    /// Where the pointer sets out from: the island, or the user's own pointer while that is hidden.
    fn set_out(&self) -> Point {
        let mut r = RECT::default();
        let mut p = POINT::default();
        // SAFETY: both out-pointers are valid for the calls.
        unsafe {
            if self.visible && GetWindowRect(self.hwnd, &mut r).is_ok() {
                return Point {
                    x: r.left.midpoint(r.right),
                    y: r.top,
                };
            }
            let _ = GetCursorPos(&mut p);
        }
        Point { x: p.x, y: p.y }
    }

    fn point(&mut self, to: Point, hold: bool) {
        let from = self.set_out();
        self.pointer.go(to, from, hold, draw::reduced_motion());
        self.gliding = true;
    }

    fn stop_frames(&mut self) {
        if self.frame_timer {
            self.frame_timer = false;
            // SAFETY: the window belongs to this thread.
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_FRAME) };
        }
    }

    /// Takes everything off the screen at once.
    fn vanish(&mut self) {
        self.scene = None;
        self.viewed = None;
        self.hot = None;
        self.shared.update(&Scene::default(), false);
        self.layout = Layout::default();
        self.animating = false;
        self.stage.vanish(Instant::now());
        self.outlines.show(&[]);
        self.pointer = pointer::Pointer::default();
        if self.visible {
            self.went_away();
        }
    }

    fn went_away(&mut self) {
        self.stop_frames();
        self.old = None;
        self.visible = false;
        // No `Left` comes for a window that is hidden, and the next pointer over it counts as new.
        self.tracking_mouse = false;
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

    /// Whether a frame for `now` is on the window.
    fn present(&mut self, now: Instant) -> bool {
        let colors = self.load_look();
        let pose = self.stage.pose(now);
        if self.gfx.as_ref().is_some_and(|g| g.dpi != self.dpi) {
            self.gfx = None;
        }
        if self.gfx.is_none() {
            let (w, height) = self.canvas();
            self.gfx = Gfx::new(self.hwnd, w as u32, height as u32, self.dpi).ok();
        }
        let (Some(g), Some(t)) = (self.gfx.as_ref(), self.text.as_ref()) else {
            return false;
        };
        let frame = Frame {
            now: Content {
                layout: &self.layout,
                scroll: self.scroll,
            },
            old: self.old.as_ref().map(|(layout, scroll)| Content {
                layout,
                scroll: *scroll,
            }),
            pose: &pose,
            hot: self.hot,
            ring: self.ringed,
        };
        if g.frame(
            (CANVAS_W / 2.0, pose.width / 2.0 + 1.0, pose.height + 1.0),
            |dc| draw::paint(dc, t, &frame, &colors),
        )
        .is_err()
        {
            return false;
        }
        self.overlay.frames.fetch_add(1, Ordering::Relaxed);
        self.set_region(pose.width, pose.height);
        if !self.visible {
            self.visible = true;
            // Up only now: before its frame the window would show the last card that was on it.
            // SAFETY: the window belongs to this thread, and this show cannot activate it.
            let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
        }
        if let Some(sent) = self.shown_at.take() {
            self.overlay
                .last_frame_us
                .store(sent.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        true
    }

    /// Cuts the window down to the island, so a click beside it reaches what is there: as large as it
    /// is now or is going to be.
    fn set_region(&mut self, width: f32, height: f32) {
        let scale = self.dpi as f32 / 96.0;
        let (w, h) = (
            width.max(self.layout.width).min(CANVAS_W),
            height.max(self.layout.height).min(CANVAS_H),
        );
        let left = (CANVAS_W - w) / 2.0;
        let region = [
            (left * scale).floor() as i32,
            0,
            ((left + w) * scale).ceil() as i32,
            (h * scale).ceil() as i32,
        ];
        if region == self.region {
            return;
        }
        let [l, t, r, b] = region;
        // SAFETY: the window belongs to this thread. It owns the region once set, and a region it did
        // not take is still this function's to free.
        unsafe {
            let shape = CreateRectRgn(l, t, r, b);
            if SetWindowRgn(self.hwnd, Some(shape), false) == 0 {
                let _ = DeleteObject(shape.into());
            } else {
                self.region = region;
            }
        }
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
            self.seen.scrolled(&self.layout, self.scroll, to);
            self.scroll = to;
            self.frame(h);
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

fn dispatch(msg: &MSG) {
    if page::takes(msg) {
        return;
    }
    // SAFETY: `msg` came from this thread's own queue.
    unsafe {
        let _ = TranslateMessage(msg);
        DispatchMessageW(msg);
    }
}

fn kind_changed(a: &View, b: &View) -> bool {
    std::mem::discriminant(a) != std::mem::discriminant(b)
}

/// Whether the cards say something else. An icon that arrives late changes no words, so what the user
/// is reading stays where it is.
fn cards_changed(a: &View, b: &View) -> bool {
    let (View::Cards { cards: x, .. }, View::Cards { cards: y, .. }) = (a, b) else {
        return false;
    };
    let same = |(x, y): (&CardView, &CardView)| {
        let icon = y.icon.clone();
        CardView { icon, ..x.clone() } == *y
    };
    x.len() != y.len() || !x.iter().zip(y).all(same)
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
    const ALT_M: u16 = b'M' as u16;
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
        ALT_M => Key::Char('m'),
        v if v == VK_OEM_COMMA.0 => Key::Char(','),
        0x30..=0x39 => Key::Char(char::from(vk as u8)),
        v if (VK_NUMPAD0.0..=VK_NUMPAD9.0).contains(&v) => {
            Key::Char(char::from(b'0' + (v - VK_NUMPAD0.0) as u8))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use cay_platform::Icon;

    use super::*;

    #[test]
    fn an_input_that_waited_in_the_queue_keeps_its_own_time() {
        // Unattended for a day first, so that subtracting 300 ms from `now` cannot underflow.
        let now = Instant::now() + Duration::from_secs(86_400);
        assert_eq!(time_of(1000, 1300, now), now - Duration::from_millis(300));
        assert_eq!(time_of(1300, 1300, now), now);
    }

    #[test]
    fn a_late_icon_is_not_another_card() {
        let cards = |title: &str, icon: Icon| View::Cards {
            header: None,
            cards: vec![CardView {
                title: title.into(),
                icon,
                ..CardView::default()
            }],
            note: None,
            reply_line: None,
        };
        let pixels = Icon::Pixels {
            size: 1,
            bgra: Arc::new([0; 4]),
        };
        let letter = cards("Open it", Icon::Letter('O'));
        assert!(!cards_changed(&letter, &cards("Open it", pixels.clone())));
        assert!(cards_changed(&letter, &cards("Close it", pixels)));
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
