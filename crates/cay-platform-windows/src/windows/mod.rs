//! `Windows` on Win32 (docs/architecture.md, "Windows backend").

mod list;
mod place;
mod tracker;

use std::fmt;
use std::mem::{size_of, zeroed};
use std::ptr;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cay_platform::{
    Monitor, Placement, PlatformError, Point, ProcInfo, Receiver, Rect, Result, WindowEvent,
    WindowId, WindowInfo, Windows,
};
use crossbeam_channel::{Sender, bounded, unbounded};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_WINDOW_HANDLE, GetLastError, HWND, RECT, SetLastError,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, DispatchMessageW, EVENT_OBJECT_LOCATIONCHANGE,
    EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetForegroundWindow, GetMessageW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, KillTimer,
    MSG, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, SW_RESTORE,
    SetForegroundWindow, SetTimer, ShowWindowAsync, WINEVENT_OUTOFCONTEXT, WM_APP, WM_CLOSE,
    WM_QUIT, WM_TIMER, WindowFromPoint,
};

use crate::error::{INVALID, last_error};
use tracker::{Tracker, covers};

/// Posted by the hook when the foreground window changed.
const WM_FOCUS: u32 = WM_APP;
/// Posted by the hook when the foreground window's rectangle changed.
const WM_MOVED: u32 = WM_APP + 1;
/// Posted when requests are waiting.
const WM_REQUEST: u32 = WM_APP + 2;
/// `AllowSetForegroundWindow`'s "any process" value, which `u32::MAX` would otherwise be.
const ASFW_ANY: u32 = u32::MAX;
/// How often a window being dragged or resized is looked at.
const MOVE_EVERY: Duration = Duration::from_secs(1);
/// The thread only pumps messages, but other software's window hooks can run on it.
const STACK: usize = 256 * 1024;
/// What a call returns once the window thread has gone, which only a bug or a hostile `WM_QUIT` causes.
const GONE: PlatformError = PlatformError::Os(ERROR_INVALID_WINDOW_HANDLE as i64);

enum Request {
    BringForward(WindowId, Sender<Result<()>>),
    Change(WindowId, place::Change, Sender<Result<()>>),
    Quit,
}

/// [`Windows`] on `SetWinEventHook`.
///
/// One thread owns the hooks and makes every change to a window, so task workers never touch a window: they
/// wait on a channel for the answer. A hook callback only posts a message to that thread, which
/// then reads the OS's own state, so a forged post can cause a look and nothing more. Foreground
/// changes are hooked everywhere, rectangle changes only in the foreground process, and those
/// are looked at no more than once a second. `foreground` and `title` only read.
/// Dropping the value unhooks, ends the thread and disconnects the receivers.
#[derive(Debug)]
pub struct WinWindows {
    requests: Sender<Request>,
    events: Receiver<WindowEvent>,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BringForward(..) => "BringForward",
            Self::Change(..) => "Change",
            Self::Quit => "Quit",
        })
    }
}

/// Makes this process per-monitor DPI aware, so accessibility boxes and `Input`'s points are the same
/// physical pixels. It works only before the process's first window; after that it does nothing.
pub fn set_dpi_aware() {
    // SAFETY: takes a constant; a second call just fails.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// The windows of one process a person can see now. A Store app's window counts as the app's, not as
/// the host's that draws its frame.
pub fn top_windows_of(pid: u32) -> Vec<WindowId> {
    list::visible()
        .into_iter()
        .filter(|w| w.app.pid == pid && w.on_screen)
        .map(|w| w.window)
        .collect()
}

impl WinWindows {
    /// Starts the window thread and its foreground hook.
    pub fn new() -> Result<Self> {
        Self::start(true)
    }

    /// Without the rectangle hook, whose callback wakes this thread for every cursor and caret move
    /// in the foreground process. For a Cay with nothing that reads `Fullscreen` or `Resized`, so
    /// that idle costs no wakeups.
    pub fn focus_only() -> Result<Self> {
        Self::start(false)
    }

    fn start(track_moves: bool) -> Result<Self> {
        let (requests, inbox) = unbounded();
        let (sender, events) = unbounded();
        let (ready_tx, ready) = bounded(1);
        let thread = thread::Builder::new()
            .name("cay-windows".into())
            .stack_size(STACK)
            .spawn(move || run(&inbox, &sender, &ready_tx, track_moves))
            .map_err(|e| crate::error::from_io(&e))?;
        let thread_id = ready.recv().map_err(|_| GONE)??;
        Ok(Self {
            requests,
            events,
            thread_id,
            thread: Some(thread),
        })
    }

    /// Has the window thread do one thing and waits for its answer.
    fn ask(&self, request: impl FnOnce(Sender<Result<()>>) -> Request) -> Result<()> {
        let (reply, answer) = bounded(1);
        self.requests.send(request(reply)).map_err(|_| GONE)?;
        self.wake();
        answer.recv().map_err(|_| GONE)?
    }

    fn wake(&self) {
        // SAFETY: posting to a thread id takes no pointers; a thread that has gone just fails.
        unsafe { PostThreadMessageW(self.thread_id, WM_REQUEST, 0, 0) };
    }
}

impl Windows for WinWindows {
    fn foreground(&self) -> Option<WindowId> {
        // SAFETY: GetForegroundWindow only reads.
        let w = unsafe { GetForegroundWindow() };
        (!w.is_null()).then(|| id(w))
    }

    fn window_at(&self, p: Point) -> Option<WindowId> {
        let at = POINT { x: p.x, y: p.y };
        // SAFETY: both only read, and a null or dead handle gives null.
        let top = unsafe { GetAncestor(WindowFromPoint(at), GA_ROOT) };
        (!top.is_null()).then(|| id(top))
    }

    fn list(&self) -> Result<Vec<WindowInfo>> {
        Ok(list::visible())
    }

    fn fullscreen(&self, w: WindowId) -> Result<bool> {
        let (r, monitor) = rects(hwnd(w)).ok_or(PlatformError::NotFound)?;
        Ok(covers(r, monitor))
    }

    fn events(&self) -> Receiver<WindowEvent> {
        self.events.clone()
    }

    fn allow_set_foreground(&self, pid: u32) -> Result<()> {
        if pid == ASFW_ANY {
            return Err(INVALID);
        }
        // SAFETY: takes only a process id.
        if unsafe { AllowSetForegroundWindow(pid) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }

    fn bring_forward(&self, w: WindowId) -> Result<()> {
        self.ask(|reply| Request::BringForward(w, reply))
    }

    fn close(&self, w: WindowId) -> Result<()> {
        // SAFETY: both take the handle by value and fail on a dead one. A posted message is not waited
        // for, so a hung app cannot block this.
        unsafe {
            if IsWindow(hwnd(w)) == 0 {
                return Err(PlatformError::NotFound);
            }
            if PostMessageW(hwnd(w), WM_CLOSE, 0, 0) == 0 {
                return Err(last_error());
            }
        }
        Ok(())
    }

    fn process(&self, w: WindowId) -> Result<ProcInfo> {
        list::process(hwnd(w)).ok_or(PlatformError::NotFound)
    }

    fn monitors(&self) -> Result<Vec<Monitor>> {
        place::monitors()
    }

    fn placement(&self, w: WindowId) -> Result<Placement> {
        place::placement(hwnd(w))
    }

    fn place(&self, w: WindowId, to: Rect) -> Result<()> {
        place::place(hwnd(w), to, |c| {
            self.ask(|reply| Request::Change(w, c, reply))
        })
    }

    fn put_back(&self, w: WindowId, p: &Placement) -> Result<()> {
        place::put_back(hwnd(w), p, |c| {
            self.ask(|reply| Request::Change(w, c, reply))
        })
    }

    fn title(&self, w: WindowId) -> Result<String> {
        let h = hwnd(w);
        // SAFETY: both only read, and a dead handle fails. `buf` is valid for the length given.
        // Another process's title is read without a message to it, so a hung app cannot block this.
        unsafe {
            if IsWindow(h) == 0 {
                return Err(PlatformError::NotFound);
            }
            let mut buf = vec![0u16; GetWindowTextLengthW(h) as usize + 1];
            SetLastError(0);
            let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
            if n == 0 && GetLastError() != 0 {
                return Err(last_error());
            }
            Ok(String::from_utf16_lossy(&buf[..n as usize]))
        }
    }
}

impl Drop for WinWindows {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Quit);
        self.wake();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn id(w: HWND) -> WindowId {
    WindowId(w as usize as u64)
}

fn hwnd(w: WindowId) -> HWND {
    w.0 as usize as HWND
}

/// Only posts: this runs inside the message loop and must return at once.
unsafe extern "system" fn hook(
    _: HWINEVENTHOOK,
    event: u32,
    window: HWND,
    object: i32,
    child: i32,
    _: u32,
    _: u32,
) {
    let message = match event {
        EVENT_SYSTEM_FOREGROUND => WM_FOCUS,
        // The window's own rectangle, of the foreground window: not the caret, the cursor or a child.
        EVENT_OBJECT_LOCATIONCHANGE
            if object == OBJID_WINDOW && child == 0 && window == front() =>
        {
            WM_MOVED
        }
        _ => return,
    };
    // SAFETY: both take no pointers.
    unsafe { PostThreadMessageW(GetCurrentThreadId(), message, 0, 0) };
}

/// Hooks `event`; `pid` 0 is every process. Out of context, so the callback runs on this thread.
fn set_hook(event: u32, pid: u32) -> HWINEVENTHOOK {
    // SAFETY: `hook` is a valid callback for the life of the process.
    unsafe {
        SetWinEventHook(
            event,
            event,
            ptr::null_mut(),
            Some(hook),
            pid,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    }
}

fn unhook(h: HWINEVENTHOOK) {
    if !h.is_null() {
        // SAFETY: `h` came from SetWinEventHook on this thread and is unhooked once.
        unsafe { UnhookWinEvent(h) };
    }
}

/// A window's rectangle and that of its monitor.
fn rects(w: HWND) -> Option<(Rect, Rect)> {
    // SAFETY: `info` is live, sized and written by the call; a dead window fails it.
    unsafe {
        let r = list::bounds(w)?;
        let mut info: MONITORINFO = zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        let monitor = MonitorFromWindow(w, MONITOR_DEFAULTTONULL);
        let m = if GetMonitorInfoW(monitor, &mut info) != 0 {
            info.rcMonitor
        } else {
            zeroed()
        };
        Some((rect(r), rect(m)))
    }
}

fn rect(r: RECT) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

fn bring_forward(w: WindowId) -> Result<()> {
    let h = hwnd(w);
    // SAFETY: all take the handle by value and fail on a dead one.
    unsafe {
        if IsWindow(h) == 0 {
            return Err(PlatformError::NotFound);
        }
        // Not ShowWindow: it waits for the window's thread, so a hung app would stall this thread
        // and the worker holding `input` behind it.
        if IsIconic(h) != 0 {
            ShowWindowAsync(h, SW_RESTORE);
        }
        // Windows may refuse without saying so, so what counts is what is in front afterwards.
        if SetForegroundWindow(h) == 0 || GetForegroundWindow() != h {
            return Err(PlatformError::Denied);
        }
    }
    Ok(())
}

fn run(
    inbox: &Receiver<Request>,
    events: &Sender<WindowEvent>,
    ready: &Sender<Result<u32>>,
    track_moves: bool,
) {
    // SAFETY: creates this thread's message queue before its id is handed out; `msg` is live.
    let thread_id = unsafe {
        let mut msg: MSG = zeroed();
        PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    let focus_hook = set_hook(EVENT_SYSTEM_FOREGROUND, 0);
    if focus_hook.is_null() {
        let _ = ready.send(Err(PlatformError::Unsupported));
        return;
    }
    let _ = ready.send(Ok(thread_id));

    let mut tracker = Tracker::default();
    let mut move_hook: HWINEVENTHOOK = ptr::null_mut();
    let mut hooked_pid = 0;
    let mut last_look: Option<Instant> = None;
    let mut timer = 0;

    let mut look_focus = |tracker: &mut Tracker| {
        // SAFETY: GetForegroundWindow only reads; `pid` is live for the call.
        let (w, pid) = unsafe {
            let w = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(w, &mut pid);
            (w, pid)
        };
        // During a switch there can be no foreground window; the switch's own event follows.
        if w.is_null() {
            return;
        }
        if track_moves && needs_rehook(pid, hooked_pid) {
            unhook(move_hook);
            move_hook = set_hook(EVENT_OBJECT_LOCATIONCHANGE, pid);
            hooked_pid = pid;
        }
        if let Some((r, m)) = rects(w) {
            for e in tracker.focus(id(w), r, m) {
                let _ = events.send(e);
            }
        }
    };
    look_focus(&mut tracker);

    // SAFETY: MSG is plain data, for which all zeroes is valid.
    let mut msg: MSG = unsafe { zeroed() };
    while next_message(&mut msg) {
        match msg.message {
            WM_FOCUS => look_focus(&mut tracker),
            WM_MOVED | WM_TIMER => {
                let wait = wait_for(last_look, Instant::now());
                if msg.message == WM_TIMER {
                    // SAFETY: a thread timer is killed by its id, and a stale id just fails.
                    unsafe { KillTimer(ptr::null_mut(), timer) };
                    timer = 0;
                }
                if wait.is_zero() {
                    last_look = Some(Instant::now());
                    // SAFETY: GetForegroundWindow only reads.
                    let w = unsafe { GetForegroundWindow() };
                    if let Some((r, m)) = rects(w) {
                        for e in tracker.moved(id(w), r, m) {
                            let _ = events.send(e);
                        }
                    }
                } else if timer == 0 {
                    // One timer, so the last change of a burst is still looked at.
                    // SAFETY: a null window and callback make a thread timer that posts WM_TIMER.
                    timer = unsafe { SetTimer(ptr::null_mut(), 0, wait.as_millis() as u32, None) };
                }
            }
            WM_REQUEST => {
                for request in inbox.try_iter() {
                    match request {
                        Request::BringForward(w, reply) => {
                            let _ = reply.send(bring_forward(w));
                        }
                        Request::Change(w, change, reply) => {
                            let _ = reply.send(place::apply(hwnd(w), change));
                        }
                        Request::Quit => {
                            // SAFETY: ends this thread's own loop.
                            unsafe { PostThreadMessageW(thread_id, WM_QUIT, 0, 0) };
                        }
                    }
                }
            }
            // SAFETY: `msg` came from GetMessageW; a timer without a callback does nothing here.
            _ => unsafe {
                DispatchMessageW(&msg);
            },
        }
    }
    unhook(move_hook);
    unhook(focus_hook);
}

/// Whether the rectangle hook must move to `pid`. Pid 0 is a window that died just now, and to
/// `SetWinEventHook` it would mean every process.
fn needs_rehook(pid: u32, hooked: u32) -> bool {
    pid != 0 && pid != hooked
}

fn next_message(msg: &mut MSG) -> bool {
    // SAFETY: `msg` is a live MSG the call writes.
    unsafe { GetMessageW(msg, ptr::null_mut(), 0, 0) > 0 }
}

fn front() -> HWND {
    // SAFETY: GetForegroundWindow only reads.
    unsafe { GetForegroundWindow() }
}

/// How long until the rectangle may be looked at again.
fn wait_for(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |l| {
        MOVE_EVERY.saturating_sub(now.saturating_duration_since(l))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangle_looks_are_at_most_once_a_second() {
        let now = Instant::now();
        assert_eq!(wait_for(None, now), Duration::ZERO);
        assert_eq!(wait_for(Some(now), now), MOVE_EVERY);
        let later = now + Duration::from_millis(400);
        assert_eq!(wait_for(Some(now), later), Duration::from_millis(600));
        assert_eq!(wait_for(Some(now), now + MOVE_EVERY), Duration::ZERO);
    }

    #[test]
    fn the_rectangle_hook_never_widens_to_every_process() {
        assert!(!needs_rehook(0, 7));
        assert!(!needs_rehook(7, 7));
        assert!(needs_rehook(8, 7));
    }

    #[test]
    fn a_window_id_round_trips_through_a_handle() {
        assert_eq!(id(hwnd(WindowId(0x1234))), WindowId(0x1234));
    }
}
