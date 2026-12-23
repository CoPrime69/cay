//! The real island window, kept off screen: it opens without taking focus, grows with its content,
//! draws, and answers an accessibility client. No test sends real input.

#![cfg(windows)]

use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{
    Anchor, CardView, Control, ControlId, IslandHandler, IslandInput, Overlay, Scene, View,
};
use cay_platform_windows::island::layout::{HEIGHT_MAX, ROW};
use cay_platform_windows::island::{UiLoop, UiOptions, UiWaker, WinOverlay};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::GetWindowRgnBox;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, IUIAutomationValuePattern,
    TreeScope_Subtree, UIA_ButtonControlTypeId, UIA_EditControlTypeId, UIA_InvokePatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, PostMessageW,
    WM_MOUSEWHEEL, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::core::{BSTR, w};

const OFF_SCREEN: (i32, i32) = (-20_000, -20_000);
const LIMIT: Duration = Duration::from_secs(20);

/// Runs a script of steps on the UI thread as frames and inputs arrive, then ends the loop.
type Until = Box<dyn FnMut(&[IslandInput]) -> bool>;

struct Script {
    inputs: Vec<IslandInput>,
    /// Called on every wake with what has arrived; true ends the loop.
    until: Until,
    finished: bool,
    started: Instant,
    keep_alive: Instant,
}

impl IslandHandler for Script {
    fn on_input(&mut self, input: IslandInput, _: Instant) {
        self.inputs.push(input);
        self.finished |= (self.until)(&self.inputs);
    }
    fn on_wake(&mut self, now: Instant) {
        self.finished |= (self.until)(&self.inputs);
        assert!(now < self.started + LIMIT, "the script timed out");
        self.keep_alive = now + Duration::from_millis(20);
    }
    fn next_wake(&self) -> Option<Instant> {
        Some(self.keep_alive)
    }
    fn done(&self) -> bool {
        self.finished
    }
}

fn run(set_up: impl FnOnce(&WinOverlay, HWND, &UiWaker) -> Until) -> Vec<IslandInput> {
    let (ui, overlay, _tray, waker) = UiLoop::new(UiOptions {
        fixed_origin: Some(OFF_SCREEN),
    })
    .unwrap();
    let hwnd = HWND(ui.window_ids()[0].0 as *mut _);
    let until = set_up(&overlay, hwnd, &waker);
    let now = Instant::now();
    let mut script = Script {
        inputs: Vec::new(),
        until,
        finished: false,
        started: now,
        keep_alive: now,
    };
    ui.run(&mut script);
    script.inputs
}

fn typing(version: u64, text: &str) -> Scene {
    Scene {
        version,
        view: View::Typing {
            text: text.into(),
            caret: text.len(),
            placeholder: "Type a command".into(),
            send: Control {
                id: ControlId(1),
                label: "Send".into(),
                primary: true,
            },
            mic: Control {
                id: ControlId(6),
                label: "Mic".into(),
                primary: false,
            },
        },
        ..Scene::default()
    }
}

fn viewed(inputs: &[IslandInput], version: u64) -> Option<bool> {
    inputs.iter().rev().find_map(|i| match i {
        IslandInput::Viewed { version: v, at_end } if *v == version => Some(*at_end),
        _ => None,
    })
}

/// The part of the window that shows and takes clicks.
fn rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: `r` is valid for writing.
    let kind = unsafe { GetWindowRgnBox(hwnd, &mut r) };
    assert!(kind.0 > 0, "the window has a region");
    r
}

#[test]
fn it_shows_without_taking_the_foreground_and_with_the_styles_the_spec_names() {
    // SAFETY: only reads.
    let before = unsafe { GetForegroundWindow() };
    run(|overlay, hwnd, _| {
        overlay.show(Anchor::Primary, typing(1, "")).unwrap();
        Box::new(move |inputs| {
            if viewed(inputs, 1).is_none() {
                return false;
            }
            // SAFETY: both only read.
            let (style, visible, front) = unsafe {
                (
                    GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
                    IsWindowVisible(hwnd).as_bool(),
                    GetForegroundWindow(),
                )
            };
            assert!(visible);
            assert_ne!(front, hwnd, "the island took the foreground");
            for flag in [
                WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW,
                WS_EX_TOPMOST,
                WS_EX_NOREDIRECTIONBITMAP,
            ] {
                assert_ne!(style & flag.0, 0, "{flag:?}");
            }
            true
        })
    });
    // SAFETY: only reads.
    let after = unsafe { GetForegroundWindow() };
    // The user may switch windows during the test; the island must simply not be the one in front.
    let _ = (before, after);
}

#[test]
fn hiding_hides_the_window_and_a_show_brings_it_back() {
    run(|overlay, hwnd, waker| {
        overlay.show(Anchor::Primary, typing(1, "")).unwrap();
        let (overlay, waker) = (overlay.clone(), waker.clone());
        let mut stage = 0;
        Box::new(move |inputs| {
            // SAFETY: only reads.
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
            match stage {
                0 if viewed(inputs, 1).is_some() => {
                    overlay.hide();
                    waker.wake();
                    stage = 1;
                }
                1 if !visible => {
                    overlay.show(Anchor::Primary, typing(2, "x")).unwrap();
                    stage = 2;
                }
                2 if viewed(inputs, 2).is_some() => return visible,
                _ => {}
            }
            false
        })
    });
}

#[test]
fn the_height_grows_with_the_text_stops_at_the_maximum_and_the_width_stays() {
    run(|overlay, hwnd, _| {
        overlay.show(Anchor::Primary, typing(1, "short")).unwrap();
        let overlay = overlay.clone();
        let mut heights = Vec::new();
        Box::new(move |inputs| {
            let v = heights.len() as u64 + 1;
            if viewed(inputs, v).is_none() {
                return false;
            }
            let r = rect(hwnd);
            heights.push((r.bottom - r.top, r.right - r.left));
            match heights.len() {
                1 => overlay
                    .show(Anchor::Primary, typing(2, &"words ".repeat(50)))
                    .unwrap(),
                2 => overlay
                    .show(Anchor::Primary, typing(3, &"words ".repeat(5000)))
                    .unwrap(),
                _ => {
                    let (h1, w1) = heights[0];
                    let (h2, w2) = heights[1];
                    let (h3, w3) = heights[2];
                    assert!(h1 < h2 && h2 < h3, "{heights:?}");
                    // Each is read once it is in view, when it may still be a pixel or two from its size.
                    assert!((w1 - w2).abs() <= 3 && (w2 - w3).abs() <= 3, "{heights:?}");
                    // SAFETY: no preconditions; the window is this test's own.
                    let scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
                    let near = |h: i32, full: f32| (h as f32 - full * scale).abs() <= 3.0;
                    assert!(near(h1, ROW) && near(h3, HEIGHT_MAX), "{heights:?}");
                    return true;
                }
            }
            false
        })
    });
}

#[test]
fn a_long_card_reports_its_end_as_not_yet_seen() {
    let inputs = run(|overlay, _, _| {
        let card = CardView {
            title: "WhatsApp → Mom".into(),
            body: "word ".repeat(5000),
            ..CardView::default()
        };
        overlay
            .show(
                Anchor::Primary,
                Scene {
                    version: 1,
                    view: View::Cards {
                        header: None,
                        cards: vec![card],
                        note: None,
                        reply_line: None,
                    },
                    ..Scene::default()
                },
            )
            .unwrap();
        Box::new(|inputs| viewed(inputs, 1).is_some())
    });
    assert_eq!(viewed(&inputs, 1), Some(false));
}

fn long_card(version: u64, word: &str) -> Scene {
    Scene {
        version,
        view: View::Cards {
            header: None,
            cards: vec![CardView {
                title: "WhatsApp → Mom".into(),
                body: word.repeat(5000),
                ..CardView::default()
            }],
            note: None,
            reply_line: None,
        },
        ..Scene::default()
    }
}

/// What was scrolled through was the last card's text, so the next card starts at its top.
#[test]
fn another_long_card_starts_at_the_top_after_the_last_was_scrolled_to_its_end() {
    let inputs = run(|overlay, hwnd, _| {
        overlay
            .show(Anchor::Primary, long_card(1, "word "))
            .unwrap();
        let overlay = overlay.clone();
        let mut stage = 0;
        Box::new(move |inputs| {
            match stage {
                0 if viewed(inputs, 1).is_some() => {
                    // A wheel turn down, far past the end. Posted to this test's own window.
                    let down = (-32_000i16 as u16 as usize) << 16;
                    // SAFETY: posting takes no pointers.
                    unsafe { PostMessageW(Some(hwnd), WM_MOUSEWHEEL, WPARAM(down), LPARAM(0)) }
                        .unwrap();
                    stage = 1;
                }
                1 if viewed(inputs, 1) == Some(true) => {
                    overlay.show(Anchor::Primary, long_card(2, "hi ")).unwrap();
                    stage = 2;
                }
                2 if viewed(inputs, 2).is_some() => return true,
                _ => {}
            }
            false
        })
    });
    assert_eq!(viewed(&inputs, 1), Some(true), "the wheel reached the end");
    assert_eq!(viewed(&inputs, 2), Some(false));
}

/// A frame loads no vendor's GPU driver, which on a hybrid laptop would wake the discrete GPU.
#[test]
fn no_gpu_driver_is_loaded_for_a_frame() {
    run(|overlay, _, _| {
        overlay.show(Anchor::Primary, typing(1, "a")).unwrap();
        Box::new(|inputs| viewed(inputs, 1).is_some())
    });
    for driver in [
        w!("nvldumdx.dll"),
        w!("nvwgf2umx.dll"),
        w!("aticfx64.dll"),
        w!("atidxx64.dll"),
        w!("igd10iumd64.dll"),
    ] {
        // SAFETY: the name is static; this only looks for a module already loaded.
        let loaded = unsafe { GetModuleHandleW(driver) };
        assert!(loaded.is_err(), "a GPU driver is loaded");
    }
}

#[test]
fn a_frame_is_presented_and_timed() {
    let frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let keep = frames.clone();
    run(move |overlay, _, _| {
        overlay.show(Anchor::Primary, typing(1, "a")).unwrap();
        let overlay = overlay.clone();
        Box::new(move |inputs| {
            let mut seen = keep.lock().unwrap();
            let n = seen.len() as u64 + 1;
            if viewed(inputs, n).is_none() {
                return false;
            }
            seen.push(overlay.last_frame_us());
            if n == 6 {
                return true;
            }
            overlay.show(Anchor::Primary, typing(n + 1, "a b")).unwrap();
            false
        })
    });
    let f = frames.lock().unwrap();
    println!("first frame {} us, later frames {:?} us", f[0], &f[1..]);
    assert!(f.iter().all(|us| *us > 0));
}

#[test]
fn the_waveform_keeps_drawing_while_it_listens_and_nothing_does_once_it_is_over() {
    let counted = std::sync::Arc::new(std::sync::Mutex::new((0, 0)));
    let keep = counted.clone();
    let longest = std::sync::Arc::new(std::sync::Mutex::new(0));
    let gap = longest.clone();
    run(move |overlay, _, _| {
        let listening = Scene {
            version: 1,
            view: View::Listening {
                session: false,
                transcript: String::new(),
            },
            ..Scene::default()
        };
        overlay.show(Anchor::Primary, listening).unwrap();
        let overlay = overlay.clone();
        let start = Instant::now();
        let (mut settled, mut heard, mut after) = (None, None, None);
        let mut woke = 0;
        Box::new(move |_| {
            let (t, n) = (start.elapsed().as_millis(), overlay.frames());
            // Its own first frames may wait for the other tests' windows.
            if t > 1000 {
                let mut longest = gap.lock().unwrap();
                *longest = (*longest).max(t - woke);
            }
            woke = t;
            // Grown to its size by now, so only the waveform asks for frames.
            if t > 1500 && settled.is_none() {
                settled = Some(n);
            }
            if t > 2500 && heard.is_none() {
                heard = Some(n);
                overlay.hide();
            }
            if t > 4000 && after.is_none() {
                after = Some(n);
            }
            if t > 4500 {
                let (a, b, c) = (settled.unwrap(), heard.unwrap(), after.unwrap());
                *keep.lock().unwrap() = (b - a, n - c);
                return true;
            }
            false
        })
    });
    let longest = *longest.lock().unwrap();
    assert!(longest < 300, "{longest} ms without a wake while it drew");
    let (listening, over) = *counted.lock().unwrap();
    println!("{listening} frames in a second of listening");
    assert!((5..=70).contains(&listening), "{listening}");
    assert_eq!(over, 0);
}

#[test]
fn an_accessibility_client_reads_fills_and_presses_the_field() {
    let client = std::sync::Arc::new(std::sync::Mutex::new(None));
    let keep = client.clone();
    let inputs = run(|overlay, hwnd, _| {
        overlay.show(Anchor::Primary, typing(1, "old")).unwrap();
        let raw = hwnd.0 as usize;
        // UI Automation must not run on the thread that owns the window.
        let handle = thread::spawn(move || {
            // SAFETY: this thread starts its own apartment, and each call takes live interfaces.
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
                let uia: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
                let root = uia.ElementFromHandle(HWND(raw as *mut _)).unwrap();
                assert_eq!(root.CurrentName().unwrap().to_string(), "Cay");
                let all = root
                    .FindAll(TreeScope_Subtree, &uia.CreateTrueCondition().unwrap())
                    .unwrap();
                let mut edit = None;
                let mut button = None;
                for i in 0..all.Length().unwrap() {
                    let e = all.GetElement(i).unwrap();
                    let kind = e.CurrentControlType().unwrap();
                    if kind == UIA_EditControlTypeId {
                        edit = Some(e);
                    } else if kind == UIA_ButtonControlTypeId {
                        button = Some(e);
                    }
                }
                let edit = edit.expect("the text field is an Edit");
                let value: IUIAutomationValuePattern =
                    edit.GetCurrentPatternAs(UIA_ValuePatternId).unwrap();
                assert_eq!(value.CurrentValue().unwrap().to_string(), "old");
                value.SetValue(&BSTR::from("open notepad")).unwrap();
                let invoke: IUIAutomationInvokePattern = button
                    .expect("send is a Button")
                    .GetCurrentPatternAs(UIA_InvokePatternId)
                    .unwrap();
                invoke.Invoke().unwrap();
            }
        });
        *keep.lock().unwrap() = Some(handle);
        Box::new(|inputs| {
            inputs
                .iter()
                .any(|i| matches!(i, IslandInput::Control(ControlId(1))))
        })
    });
    // The client must finish with COM before the process can end around it.
    client.lock().unwrap().take().unwrap().join().unwrap();
    assert!(inputs.contains(&IslandInput::SetText("open notepad".into())));
}

#[test]
fn withheld_it_goes_at_once_and_draws_nothing_until_it_is_given_back() {
    run(|overlay, hwnd, waker| {
        overlay.show(Anchor::Primary, typing(1, "")).unwrap();
        let (overlay, waker) = (overlay.clone(), waker.clone());
        let mut stage = 0;
        let mut asked = Instant::now();
        Box::new(move |inputs| {
            // SAFETY: only reads.
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
            match stage {
                0 if viewed(inputs, 1).is_some() => {
                    overlay.withhold(true);
                    overlay.show(Anchor::Primary, typing(2, "x")).unwrap();
                    asked = Instant::now();
                    waker.wake();
                    stage = 1;
                }
                1 if asked.elapsed() > Duration::from_millis(100) => {
                    assert!(!visible, "still there");
                    assert!(viewed(inputs, 2).is_none());
                    overlay.withhold(false);
                    overlay.show(Anchor::Primary, typing(3, "y")).unwrap();
                    stage = 2;
                }
                2 if viewed(inputs, 3).is_some() => return visible,
                _ => {}
            }
            false
        })
    });
}

/// The names of the elements that say they have the keyboard, asked as another program would: never
/// on the thread that owns the window.
fn with_the_keyboard(hwnd: usize) -> Vec<String> {
    // SAFETY: the calling thread starts its own apartment, and each call takes live interfaces.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        let uia: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).unwrap();
        let root = uia.ElementFromHandle(HWND(hwnd as *mut _)).unwrap();
        let all = root
            .FindAll(TreeScope_Subtree, &uia.CreateTrueCondition().unwrap())
            .unwrap();
        (0..all.Length().unwrap())
            .map(|i| all.GetElement(i).unwrap())
            .filter(|e| e.CurrentHasKeyboardFocus().unwrap().as_bool())
            .map(|e| e.CurrentName().unwrap().to_string())
            .collect()
    }
}

/// A frame with a ring is drawn, and a client sees the keyboard on that control.
#[test]
fn an_accessibility_client_sees_the_keyboard_where_the_ring_is() {
    run(|overlay, hwnd, _| {
        let ringed = Scene {
            focus: Some(ControlId(1)),
            ..typing(1, "mute")
        };
        overlay.show(Anchor::Primary, ringed).unwrap();
        let raw = hwnd.0 as usize;
        let mut client: Option<thread::JoinHandle<Vec<String>>> = None;
        Box::new(move |inputs| {
            if client.is_none() && viewed(inputs, 1).is_some() {
                client = Some(thread::spawn(move || with_the_keyboard(raw)));
            }
            let Some(asked) = client.take_if(|c| c.is_finished()) else {
                return false;
            };
            assert_eq!(asked.join().unwrap(), ["Send"]);
            true
        })
    });
}
