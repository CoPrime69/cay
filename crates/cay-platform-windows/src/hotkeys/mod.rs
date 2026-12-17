//! `Hotkeys` on Win32 (docs/architecture.md, "Windows backend").

pub(crate) mod keys;

use std::collections::HashMap;
use std::ptr;
use std::thread::{self, JoinHandle};

use cay_platform::{Chord, HotkeyEvent, HotkeyId, Hotkeys, PlatformError, Receiver, Result};
use crossbeam_channel::{Sender, bounded, unbounded};
use windows_sys::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, ERROR_HOTKEY_ALREADY_REGISTERED, ERROR_INVALID_WINDOW_HANDLE,
    GetLastError, HWND,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VIRTUAL_KEY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetCoalescableTimer,
    TIMERV_NO_COALESCING, WM_APP, WM_HOTKEY, WM_TIMER, WNDCLASSW,
};

use crate::error::{INVALID, from_win32, last_error};
use keys::{Held, Keys};

/// The release poll's period while a chord is down.
const POLL_MS: u32 = 10;
/// The poll timer's id on the window.
const POLL_TIMER: usize = 1;
/// The highest hotkey id `RegisterHotKey` accepts from an application.
const MAX_ID: u32 = 0xBFFF;
/// Posted to the window when requests are waiting.
const WM_REQUEST: u32 = WM_APP;
/// The thread only pumps messages, but other software's window hooks can run on it.
const STACK: usize = 256 * 1024;
/// What a call returns once the hotkey thread has gone, which only a bug causes.
const GONE: PlatformError = PlatformError::Os(ERROR_INVALID_WINDOW_HANDLE as i64);

/// [`Hotkeys`] on Win32, without a keyboard hook.
///
/// One thread owns a message-only window and its message loop; `register` and `unregister`
/// run there, because a `RegisterHotKey` registration belongs to the thread that made it. Every
/// chord is registered with `MOD_NOREPEAT`, so a held key gives one `Down`. Windows reports no
/// release, so while any chord is down the thread polls `GetAsyncKeyState` every 10 ms (fired on
/// the system timer tick) and sends `Up` once the main key or any of the chord's modifiers is up;
/// with nothing down it is parked in `GetMessageW` and never wakes. A chord registered twice, here
/// or by another app, is `Busy`; a key no virtual-key code names is `Os(ERROR_INVALID_PARAMETER)`.
/// `unregister` returns after the chord is freed: a chord that was down gets its `Up` first, and
/// no new event follows, but events already queued can still be read after it returns. Dropping
/// the value frees every chord and ends the thread, which disconnects the receivers.
#[derive(Debug)]
pub struct WinHotkeys {
    requests: Sender<Request>,
    events: Receiver<HotkeyEvent>,
    /// The thread's window, kept as an integer so the value is `Send` and `Sync`.
    window: usize,
    thread: Option<JoinHandle<()>>,
}

#[derive(Debug)]
enum Request {
    Register(Keys, Sender<Result<HotkeyId>>),
    Unregister(HotkeyId, Sender<()>),
    Quit,
}

impl WinHotkeys {
    /// Starts the hotkey thread and its window.
    pub fn new() -> Result<Self> {
        let (requests, inbox) = unbounded();
        let (sender, events) = unbounded();
        let (ready_tx, ready) = bounded(1);
        let thread = thread::Builder::new()
            .name("cay-hotkeys".into())
            .stack_size(STACK)
            .spawn(move || match create_window() {
                Ok(window) => {
                    let _ = ready_tx.send(Ok(window as usize));
                    Pump::new(window, sender).run(inbox);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.raw_os_error().map_or(GONE, |c| from_win32(c as u32)))?;
        let window = match ready.recv().unwrap_or(Err(GONE)) {
            Ok(window) => window,
            Err(e) => {
                let _ = thread.join();
                return Err(e);
            }
        };
        Ok(Self {
            requests,
            events,
            window,
            thread: Some(thread),
        })
    }

    /// Queues a request and wakes the thread.
    fn ask(&self, request: Request) -> Result<()> {
        // Fails only once the thread has stopped taking requests.
        self.requests.send(request).map_err(|_| GONE)?;
        // SAFETY: PostMessageW takes any window handle and fails on one that is gone.
        if unsafe { PostMessageW(self.window as HWND, WM_REQUEST, 0, 0) } == 0 {
            return Err(last_error());
        }
        Ok(())
    }
}

impl Hotkeys for WinHotkeys {
    fn register(&self, chord: Chord) -> Result<HotkeyId> {
        let keys = Keys::of(chord).ok_or(INVALID)?;
        let (reply, answer) = bounded(1);
        self.ask(Request::Register(keys, reply))?;
        answer.recv().unwrap_or(Err(GONE))
    }

    fn unregister(&self, id: HotkeyId) {
        let (reply, done) = bounded(1);
        if self.ask(Request::Unregister(id, reply)).is_ok() {
            let _ = done.recv();
        }
    }

    fn events(&self) -> Receiver<HotkeyEvent> {
        self.events.clone()
    }
}

impl Drop for WinHotkeys {
    fn drop(&mut self) {
        // Without the wake-up the thread would never see the request, so do not wait for it.
        if self.ask(Request::Quit).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

/// Maps `RegisterHotKey`'s error.
fn register_error(code: u32) -> PlatformError {
    match code {
        ERROR_HOTKEY_ALREADY_REGISTERED => PlatformError::Busy,
        other => from_win32(other),
    }
}

/// Creates the calling thread's message-only window. Its window procedure is `DefWindowProcW`:
/// the loop handles every message Cay posts before dispatch, so no code of Cay's runs as a
/// window callback.
fn create_window() -> Result<HWND> {
    let class: Vec<u16> = "CayHotkeys".encode_utf16().chain([0]).collect();
    // SAFETY: a null name asks for the executable's own module, which needs no release.
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: instance,
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialised and its class name is NUL-terminated and outlives the call.
    if unsafe { RegisterClassW(&wc) } == 0 {
        // SAFETY: GetLastError only reads this thread's error, set by RegisterClassW.
        match unsafe { GetLastError() } {
            // Another `WinHotkeys` in this process registered it; the class is never unregistered.
            ERROR_CLASS_ALREADY_EXISTS => {}
            code => return Err(from_win32(code)),
        }
    }
    // SAFETY: the class is registered and its name outlives the call; HWND_MESSAGE as the parent
    // makes a message-only window, which is never shown and gets no broadcasts.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if window.is_null() {
        return Err(last_error());
    }
    Ok(window)
}

/// Whether a key is down right now, as the keyboard reports it.
pub(crate) fn key_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: GetAsyncKeyState only reads key state; the high bit means down.
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    state < 0
}

/// The hotkey thread's state; lives only on that thread.
struct Pump {
    window: HWND,
    registered: HashMap<u32, Keys>,
    held: Held,
    next_id: u32,
    events: Sender<HotkeyEvent>,
}

impl Pump {
    fn new(window: HWND, events: Sender<HotkeyEvent>) -> Self {
        Self {
            window,
            registered: HashMap::new(),
            held: Held::default(),
            next_id: 1,
            events,
        }
    }

    /// The message loop. Ends on `Quit`, then frees every chord and the window.
    fn run(mut self, inbox: Receiver<Request>) {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid out-pointer; a null window takes this thread's every message.
        while unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) } > 0 {
            match msg.message {
                WM_HOTKEY => self.pressed(msg.wParam as u32),
                WM_TIMER if msg.wParam == POLL_TIMER => self.poll(),
                WM_REQUEST => inbox.try_iter().for_each(|r| self.serve(r)),
                _ => {
                    // SAFETY: `msg` came from GetMessageW on this thread.
                    unsafe { DispatchMessageW(&msg) };
                }
            }
        }
        // Later calls fail at `send` instead of posting to a window that is about to go.
        drop(inbox);
        for &id in self.registered.keys() {
            // SAFETY: this thread registered `id` on its own window.
            unsafe { UnregisterHotKey(self.window, id as i32) };
        }
        // SAFETY: the window belongs to this thread; destroying it also kills its timer.
        unsafe { DestroyWindow(self.window) };
    }

    fn serve(&mut self, request: Request) {
        match request {
            Request::Register(keys, reply) => {
                let _ = reply.send(self.register(keys));
            }
            Request::Unregister(id, reply) => {
                self.unregister(id);
                let _ = reply.send(());
            }
            Request::Quit => {
                // SAFETY: no preconditions; GetMessageW returns 0 once it reaches the quit.
                unsafe { PostQuitMessage(0) };
            }
        }
    }

    fn register(&mut self, keys: Keys) -> Result<HotkeyId> {
        // Counts on from the last id and wraps after MAX_ID, skipping ids in use, so a freed id
        // comes back only after every other one, and registering Esc per listen never runs out.
        let Some(id) = (0..MAX_ID)
            .map(|i| (self.next_id - 1 + i) % MAX_ID + 1)
            .find(|id| !self.registered.contains_key(id))
        else {
            return Err(PlatformError::Busy);
        };
        // SAFETY: the window belongs to this thread, as RegisterHotKey requires; `id` is in range.
        let ok = unsafe {
            RegisterHotKey(
                self.window,
                id as i32,
                keys.mods | MOD_NOREPEAT,
                keys.vk.into(),
            )
        };
        if ok == 0 {
            // SAFETY: GetLastError only reads this thread's error, set by RegisterHotKey.
            return Err(register_error(unsafe { GetLastError() }));
        }
        self.next_id = id % MAX_ID + 1;
        self.registered.insert(id, keys);
        Ok(HotkeyId(id))
    }

    fn unregister(&mut self, id: HotkeyId) {
        if self.registered.remove(&id.0).is_none() {
            return;
        }
        // SAFETY: this thread registered `id` on its own window.
        unsafe { UnregisterHotKey(self.window, id.0 as i32) };
        if self.held.remove(id) {
            self.send(HotkeyEvent::Up(id));
            self.stop_polling_if_idle();
        }
    }

    fn pressed(&mut self, id: u32) {
        // A press queued just before its chord was unregistered.
        let Some(&keys) = self.registered.get(&id) else {
            return;
        };
        let id = HotkeyId(id);
        let was_idle = self.held.is_empty();
        if self.held.press(id, keys) {
            self.send(HotkeyEvent::Up(id));
        }
        self.send(HotkeyEvent::Down(id));
        if was_idle {
            // SAFETY: the window belongs to this thread; no callback, so WM_TIMER is posted.
            let started = unsafe {
                SetCoalescableTimer(self.window, POLL_TIMER, POLL_MS, None, TIMERV_NO_COALESCING)
            };
            if started == 0 {
                // No timer means no release would ever be seen: release at once.
                for id in self.held.drain() {
                    self.send(HotkeyEvent::Up(id));
                }
            }
        }
    }

    fn poll(&mut self) {
        for id in self.held.poll(&key_down) {
            self.send(HotkeyEvent::Up(id));
        }
        self.stop_polling_if_idle();
    }

    fn stop_polling_if_idle(&self) {
        if self.held.is_empty() {
            // SAFETY: the window belongs to this thread; killing a timer that is not set is harmless.
            unsafe { KillTimer(self.window, POLL_TIMER) };
        }
    }

    fn send(&self, event: HotkeyEvent) {
        // Cannot fail: `WinHotkeys` holds a receiver for as long as the thread runs.
        let _ = self.events.send(event);
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use cay_platform::{Key, Mods};
    use crossbeam_channel::RecvTimeoutError;
    use windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PM_REMOVE, PeekMessageW, WM_QUIT};

    use super::*;

    const ALL_MODS: Mods = Mods {
        ctrl: true,
        alt: true,
        shift: true,
        win: false,
    };

    /// Waits until no other run of these tests has the chords, then keeps them until this process ends.
    /// Windows gives a chord to one program at a time, and several checkouts may be tested at once.
    fn my_turn() {
        static TURN: OnceLock<File> = OnceLock::new();
        TURN.get_or_init(|| {
            let file = File::create(env::temp_dir().join("cay-hotkey-tests.lock")).unwrap();
            file.lock().unwrap();
            file
        });
    }

    /// Ctrl+Alt+Shift+F`n`: unused by other software, and never typed by these tests.
    fn chord(n: u8) -> Chord {
        my_turn();
        Chord {
            mods: ALL_MODS,
            key: Key::F(n),
        }
    }

    /// Ctrl+Alt+F`n`, for tests that need more chords than [`chord`] leaves free.
    fn ctrl_alt(n: u8) -> Chord {
        my_turn();
        Chord {
            mods: Mods {
                shift: false,
                ..ALL_MODS
            },
            key: Key::F(n),
        }
    }

    /// CPU cycles the hotkey thread has used so far.
    fn cycles(h: &WinHotkeys) -> u64 {
        let mut n = 0;
        let thread = h.thread.as_ref().unwrap().as_raw_handle();
        // SAFETY: the join handle keeps the thread handle open; `n` is a valid out-pointer.
        assert_ne!(unsafe { QueryThreadCycleTime(thread, &mut n) }, 0);
        n
    }

    /// Whether the hotkey thread used no CPU over a whole `span`. A few spans are tried, so the
    /// tail of earlier work or one wake by other software is not counted; a poll that keeps
    /// running never leaves a span quiet.
    fn parks(h: &WinHotkeys, span: Duration) -> bool {
        (0..3).any(|_| {
            let before = cycles(h);
            thread::sleep(span);
            cycles(h) == before
        })
    }

    /// Whether a poll tick reached this thread's `window` within about 50 ms. Windows marks the
    /// tick on its own timer, so load on this thread cannot hold it back: a 10 ms timer fires
    /// within 10 ms plus one system timer tick (at most 15.6 ms), and a sleep that runs long only
    /// gives it more time. A period of 50 ms or more fails the check unless the sleep runs long.
    fn ticked(window: HWND) -> bool {
        thread::sleep(Duration::from_millis(50));
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid out-pointer; the window belongs to this thread.
        unsafe { PeekMessageW(&mut msg, window, WM_TIMER, WM_TIMER, PM_REMOVE) != 0 }
    }

    /// Whether no more ticks come. Stopping the timer leaves one that was already marked, so that one
    /// is taken first.
    fn stopped(window: HWND) -> bool {
        ticked(window);
        !ticked(window)
    }

    /// Posts what Windows posts when a chord goes down, without touching the keyboard.
    fn fake_press(h: &WinHotkeys, id: HotkeyId) {
        // SAFETY: the window is alive while `h` is.
        let posted = unsafe { PostMessageW(h.window as HWND, WM_HOTKEY, id.0 as usize, 0) };
        assert_ne!(posted, 0);
    }

    #[test]
    fn already_registered_is_busy() {
        assert_eq!(
            register_error(ERROR_HOTKEY_ALREADY_REGISTERED),
            PlatformError::Busy
        );
        assert_eq!(register_error(5), PlatformError::Denied);
        assert_eq!(register_error(1400), PlatformError::Os(1400));
    }

    #[test]
    fn a_chord_registered_twice_here_is_busy() {
        let h = WinHotkeys::new().unwrap();
        let id = h.register(chord(19)).unwrap();
        assert_eq!(h.register(chord(19)), Err(PlatformError::Busy));
        h.unregister(id);
        let again = h.register(chord(19)).unwrap();
        assert_ne!(again, id, "ids are not reused");
    }

    #[test]
    fn a_key_without_a_code_is_invalid() {
        let h = WinHotkeys::new().unwrap();
        let bad = Chord {
            mods: ALL_MODS,
            key: Key::F(25),
        };
        assert_eq!(h.register(bad), Err(INVALID));
    }

    #[test]
    fn idle_thread_never_wakes() {
        let h = WinHotkeys::new().unwrap();
        let _id = h.register(chord(20)).unwrap();
        assert!(
            parks(&h, Duration::from_millis(500)),
            "the hotkey thread ran while nothing was down"
        );
    }

    #[test]
    fn a_press_gives_down_and_only_the_poll_gives_up() {
        // The pump on this thread, with no loop running, so nothing happens between the steps.
        let window = create_window().unwrap();
        let (sender, events) = unbounded();
        let mut pump = Pump::new(window, sender);
        let id = pump.register(Keys::of(chord(24)).unwrap()).unwrap();
        pump.pressed(id.0);
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [HotkeyEvent::Down(id)]
        );
        assert!(ticked(window), "no poll timer while the chord is down");
        // The chord's keys are not down, so the poll sees the release and stops the timer.
        pump.poll();
        assert_eq!(events.try_iter().collect::<Vec<_>>(), [HotkeyEvent::Up(id)]);
        assert!(stopped(window), "the poll timer outlived the release");
        pump.unregister(id);
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(window) };
    }

    #[test]
    fn unregistering_one_held_chord_keeps_polling_the_other() {
        let window = create_window().unwrap();
        let (sender, events) = unbounded();
        let mut pump = Pump::new(window, sender);
        let a = pump.register(Keys::of(ctrl_alt(13)).unwrap()).unwrap();
        let b = pump.register(Keys::of(ctrl_alt(14)).unwrap()).unwrap();
        pump.pressed(a.0);
        pump.pressed(b.0);
        pump.unregister(a);
        assert_eq!(
            events.try_iter().collect::<Vec<_>>(),
            [
                HotkeyEvent::Down(a),
                HotkeyEvent::Down(b),
                HotkeyEvent::Up(a)
            ]
        );
        assert!(ticked(window), "the poll stopped while a chord was down");
        pump.poll();
        assert_eq!(events.try_iter().collect::<Vec<_>>(), [HotkeyEvent::Up(b)]);
        assert!(stopped(window), "the poll timer outlived the release");
        pump.unregister(b);
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(window) };
    }

    #[test]
    fn ids_wrap_after_the_highest_and_skip_those_in_use() {
        let window = create_window().unwrap();
        let (sender, _events) = unbounded();
        let mut pump = Pump::new(window, sender);
        let first = pump.register(Keys::of(ctrl_alt(15)).unwrap()).unwrap();
        assert_eq!(first, HotkeyId(1));
        pump.next_id = MAX_ID;
        let last = pump.register(Keys::of(ctrl_alt(16)).unwrap()).unwrap();
        assert_eq!(last, HotkeyId(MAX_ID));
        // Id 1 is still in use, so the count wraps to 2.
        let wrapped = pump.register(Keys::of(ctrl_alt(17)).unwrap()).unwrap();
        assert_eq!(wrapped, HotkeyId(2));
        for id in [first, last, wrapped] {
            pump.unregister(id);
        }
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(window) };
    }

    #[test]
    fn the_last_free_id_is_found_and_a_full_table_is_busy() {
        let window = create_window().unwrap();
        let (sender, _events) = unbounded();
        let mut pump = Pump::new(window, sender);
        let keys = Keys::of(ctrl_alt(18)).unwrap();
        // Every id but the one just before `next_id`, the last the search reaches.
        pump.registered
            .extend((1..=MAX_ID).filter(|&id| id != MAX_ID).map(|id| (id, keys)));
        pump.next_id = 1;
        let id = pump.register(keys).unwrap();
        assert_eq!(id, HotkeyId(MAX_ID));
        assert_eq!(pump.register(keys), Err(PlatformError::Busy));
        pump.unregister(id);
        pump.registered.clear();
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(window) };
    }

    #[test]
    fn a_stopped_thread_gives_errors_not_hangs() {
        let h = WinHotkeys::new().unwrap();
        let events = h.events();
        let id = h.register(ctrl_alt(18)).unwrap();
        // What other software could post; the loop ends as it does on `Quit`.
        // SAFETY: the window is alive while `h` is.
        assert_ne!(unsafe { PostMessageW(h.window as HWND, WM_QUIT, 0, 0) }, 0);
        let start = Instant::now();
        while !h.thread.as_ref().unwrap().is_finished() {
            assert!(start.elapsed() < Duration::from_secs(1), "the loop ran on");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(h.register(ctrl_alt(19)), Err(GONE));
        h.unregister(id);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)),
            Err(RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_press_is_polled_until_release_and_then_the_poll_stops() {
        let h = WinHotkeys::new().unwrap();
        let events = h.events();
        let id = h.register(chord(21)).unwrap();
        // The chord's keys are not down, so the first poll sees the release. How soon it comes is
        // checked without a running loop in `a_press_gives_down_and_only_the_poll_gives_up`,
        // since a busy machine can delay this thread by any amount.
        fake_press(&h, id);
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)),
            Ok(HotkeyEvent::Down(id))
        );
        assert_eq!(
            events.recv_timeout(Duration::from_secs(1)),
            Ok(HotkeyEvent::Up(id))
        );
        assert!(
            parks(&h, Duration::from_millis(300)),
            "the poll kept running after the release"
        );
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn unregister_ends_a_held_chord_and_ignores_later_presses() {
        let h = WinHotkeys::new().unwrap();
        let events = h.events();
        let id = h.register(chord(22)).unwrap();
        // Two presses: the second finds the first still down or the poll has released it;
        // either way each Down gets its Up.
        fake_press(&h, id);
        fake_press(&h, id);
        h.unregister(id);
        let got: Vec<_> = events.try_iter().collect();
        assert_eq!(
            got,
            [
                HotkeyEvent::Down(id),
                HotkeyEvent::Up(id),
                HotkeyEvent::Down(id),
                HotkeyEvent::Up(id)
            ]
        );
        fake_press(&h, id);
        thread::sleep(Duration::from_millis(50));
        assert!(events.try_recv().is_err(), "an event after unregister");
    }

    #[test]
    fn drop_disconnects_the_receivers() {
        let h = WinHotkeys::new().unwrap();
        let events = h.events();
        h.register(chord(23)).unwrap();
        drop(h);
        assert!(events.recv_timeout(Duration::from_secs(1)).is_err());
        assert!(events.is_empty());
    }
}
