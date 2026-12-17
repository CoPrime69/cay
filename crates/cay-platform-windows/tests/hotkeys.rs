//! `WinHotkeys` on the real OS. Each test uses its own Ctrl+Alt+Shift+F13..F18 chord, which no
//! app types with. A second registrant is this test binary run again with `CAY_TEST_HELPER`
//! set (see `helper`); in a normal run `helper` does nothing.
//!
//! The tests that press keys with `SendInput` need an interactive desktop, because synthetic
//! keys reach `RegisterHotKey` only on the input desktop, so they are ignored by default:
//! `cargo test -p cay-platform-windows --test hotkeys -- --ignored`.

#![cfg(windows)]

use std::fs::File;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::{env, thread};

use cay_platform::{Chord, HotkeyEvent, Hotkeys, Key, Mods, PlatformError, Receiver};
use cay_platform_windows::WinHotkeys;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_F1, VK_MENU, VK_SHIFT,
};

/// Set to `n`, the helper registers Ctrl+Alt+Shift+F`n`.
const MODE: &str = "CAY_TEST_HELPER";
/// Arguments that make libtest run only `helper`.
const HELPER_ARGS: [&str; 3] = ["--exact", "helper", "--nocapture"];
/// The helper's exit codes.
const REGISTERED: i32 = 0;
const BUSY: i32 = 3;
/// How long the pressing tests hold a chord.
const HOLD: Duration = Duration::from_millis(200);
/// The longest wait for an event that should come.
const WAIT: Duration = Duration::from_secs(1);
/// Keys are global, so one pressing test runs at a time.
static KEYBOARD: Mutex<()> = Mutex::new(());

/// Registers Ctrl+Alt+Shift+F`n` from `CAY_TEST_HELPER` and exits with how it went.
#[test]
fn helper() {
    let Some(n) = env::var(MODE).ok().and_then(|v| v.parse().ok()) else {
        return;
    };
    let code = match WinHotkeys::new().and_then(|h| h.register(chord(n))) {
        Ok(_) => REGISTERED,
        Err(PlatformError::Busy) => BUSY,
        Err(_) => 4,
    };
    std::process::exit(code);
}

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

fn chord(n: u8) -> Chord {
    // The helper runs in its parent's turn.
    if env::var_os(MODE).is_none() {
        my_turn();
    }
    Chord {
        mods: Mods {
            ctrl: true,
            alt: true,
            shift: true,
            win: false,
        },
        key: Key::F(n),
    }
}

/// What another process gets when it registers Ctrl+Alt+Shift+F`n`.
fn register_elsewhere(n: u8) -> i32 {
    Command::new(env::current_exe().unwrap())
        .args(HELPER_ARGS)
        .env(MODE, n.to_string())
        .status()
        .unwrap()
        .code()
        .unwrap()
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                ..Default::default()
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: `inputs` is a valid slice of initialised INPUT values of the size passed.
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<INPUT>() as i32,
        )
    };
    assert_eq!(sent as usize, inputs.len(), "SendInput was blocked");
}

/// Ctrl+Alt+Shift+F`n` held down; released, main key first, when dropped, even on a panic.
struct Pressed(Vec<VIRTUAL_KEY>);

impl Pressed {
    fn new(n: u8) -> Self {
        let keys = vec![
            VK_CONTROL,
            VK_MENU,
            VK_SHIFT,
            VK_F1 + VIRTUAL_KEY::from(n - 1),
        ];
        let down: Vec<_> = keys.iter().map(|&vk| key(vk, false)).collect();
        send(&down);
        Self(keys)
    }
}

impl Drop for Pressed {
    fn drop(&mut self) {
        let up: Vec<_> = self.0.iter().rev().map(|&vk| key(vk, true)).collect();
        send(&up);
    }
}

/// Presses the chord for `HOLD`.
fn tap(n: u8) {
    let _pressed = Pressed::new(n);
    thread::sleep(HOLD);
}

fn next(events: &Receiver<HotkeyEvent>) -> HotkeyEvent {
    events.recv_timeout(WAIT).expect("no hotkey event")
}

#[test]
fn register_unregister_round_trip() {
    let h = WinHotkeys::new().unwrap();
    let id = h.register(chord(16)).unwrap();
    assert_eq!(
        register_elsewhere(16),
        BUSY,
        "another app could take a held chord"
    );
    h.unregister(id);
    assert_eq!(
        register_elsewhere(16),
        REGISTERED,
        "unregister did not free the chord"
    );
    // Unregistering again is harmless.
    h.unregister(id);
}

#[test]
fn a_chord_another_app_holds_is_busy() {
    let h = WinHotkeys::new().unwrap();
    h.register(chord(15)).unwrap();
    let other = WinHotkeys::new().unwrap();
    // Another thread of this process counts as another registrant too.
    assert_eq!(other.register(chord(15)), Err(PlatformError::Busy));
    assert_eq!(register_elsewhere(15), BUSY);
}

#[test]
fn drop_frees_every_chord_and_returns_promptly() {
    let h = WinHotkeys::new().unwrap();
    h.register(chord(17)).unwrap();
    h.register(chord(18)).unwrap();
    let start = Instant::now();
    drop(h);
    let took = start.elapsed();
    assert!(took < Duration::from_millis(100), "drop took {took:?}");
    assert_eq!(register_elsewhere(17), REGISTERED);
    assert_eq!(register_elsewhere(18), REGISTERED);
}

#[test]
#[ignore = "needs an interactive desktop: SendInput keys reach RegisterHotKey only there"]
fn a_held_chord_gives_down_then_up_after_the_hold() {
    let _keyboard = KEYBOARD.lock().unwrap();
    let h = WinHotkeys::new().unwrap();
    let events = h.events();
    let id = h.register(chord(13)).unwrap();
    let (mut helds, mut lags) = (Vec::new(), Vec::new());
    for _ in 0..5 {
        let pressed = Pressed::new(13);
        assert_eq!(next(&events), HotkeyEvent::Down(id));
        let down = Instant::now();
        thread::sleep(HOLD);
        assert!(events.is_empty(), "Up while the chord was still held");
        drop(pressed);
        let released = Instant::now();
        assert_eq!(next(&events), HotkeyEvent::Up(id));
        let up = Instant::now();
        let held = up - down;
        assert!(held >= HOLD, "held {held:?}");
        helds.push(held);
        lags.push(up - released);
    }
    lags.sort();
    println!("hold {HOLD:?}: Down to Up {helds:?}; release to Up {lags:?}");
    // The poll runs every 10 ms; allow for a coarse system timer and a busy machine.
    assert!(
        lags[lags.len() / 2] < Duration::from_millis(40),
        "median lag {lags:?}"
    );
    assert!(events.is_empty());
}

#[test]
#[ignore = "needs an interactive desktop: SendInput keys reach RegisterHotKey only there"]
fn no_events_after_unregister() {
    let _keyboard = KEYBOARD.lock().unwrap();
    let h = WinHotkeys::new().unwrap();
    let events = h.events();
    let id = h.register(chord(14)).unwrap();
    // The chord works before it is unregistered.
    tap(14);
    assert_eq!(next(&events), HotkeyEvent::Down(id));
    assert_eq!(next(&events), HotkeyEvent::Up(id));
    h.unregister(id);
    tap(14);
    assert!(
        events.recv_timeout(Duration::from_millis(300)).is_err(),
        "an event after unregister"
    );
}

#[test]
#[ignore = "needs an interactive desktop: SendInput keys reach RegisterHotKey only there"]
fn each_chord_reports_its_own_id() {
    let _keyboard = KEYBOARD.lock().unwrap();
    let h = WinHotkeys::new().unwrap();
    let events = h.events();
    let a = h.register(chord(13)).unwrap();
    let b = h.register(chord(14)).unwrap();
    for (n, id) in [(13, a), (14, b)] {
        tap(n);
        assert_eq!(next(&events), HotkeyEvent::Down(id));
        assert_eq!(next(&events), HotkeyEvent::Up(id));
    }
}
