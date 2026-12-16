//! The batching, held-key and idle-clock rules against a fake sender; nothing here reaches the OS.

use std::collections::VecDeque;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use cay_platform::{Button, HeldLocks, Key, Lock, Mods, PlatformError, Point, Rect};
use proptest::prelude::*;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_NOT_ENOUGH_MEMORY};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN, VK_SHIFT,
};

use super::engine::{BATCH, Engine, Event, FIRST_BATCH_CHARS, Os, Press, Sent, normal};
use crate::error::INVALID;

struct World {
    /// Every `send`, as asked.
    sent: Vec<Vec<Event>>,
    /// What the next sends return, by events inserted and error code; empty means all of them.
    script: VecDeque<(usize, u32)>,
    /// Time one event takes to send.
    per_event: Duration,
    elapsed: Duration,
    tick: u32,
    /// The OS's last input tick; a send moves it to the tick after the send, as real input does.
    last_input: u32,
    swapped: bool,
    /// A send that has put its input in waits here twice, so a test can read while it is in flight.
    in_flight: Option<Arc<Barrier>>,
    modifier: bool,
}

struct FakeOs {
    start: Instant,
    world: Mutex<World>,
}

impl Os for FakeOs {
    fn send(&self, events: &[Event]) -> Sent {
        let gate = self.world.lock().unwrap().in_flight.clone();
        if let Some(gate) = gate {
            let mut w = self.world.lock().unwrap();
            w.last_input = w.tick;
            drop(w);
            gate.wait();
            gate.wait();
        }
        let mut w = self.world.lock().unwrap();
        w.sent.push(events.to_vec());
        let (count, error) = w.script.pop_front().unwrap_or((events.len(), 0));
        let cost = w.per_event * events.len() as u32;
        w.elapsed += cost;
        w.tick = w.tick.wrapping_add(cost.as_millis() as u32);
        if count > 0 {
            w.last_input = w.tick;
        }
        Sent { count, error }
    }
    fn last_input_tick(&self) -> u32 {
        self.world.lock().unwrap().last_input
    }
    fn tick(&self) -> u32 {
        self.world.lock().unwrap().tick
    }
    fn instant(&self) -> Instant {
        self.start + self.world.lock().unwrap().elapsed
    }
    fn desktop(&self) -> Rect {
        Rect {
            x: -1000,
            y: 0,
            w: 3000,
            h: 1000,
        }
    }
    fn buttons_swapped(&self) -> bool {
        self.world.lock().unwrap().swapped
    }
    fn modifier_down(&self) -> bool {
        self.world.lock().unwrap().modifier
    }
}

fn engine_at(tick: u32) -> Engine<FakeOs> {
    Engine::new(FakeOs {
        start: Instant::now(),
        world: Mutex::new(World {
            sent: Vec::new(),
            script: VecDeque::new(),
            per_event: Duration::ZERO,
            elapsed: Duration::ZERO,
            tick,
            last_input: tick,
            swapped: false,
            in_flight: None,
            modifier: false,
        }),
    })
}

fn engine() -> Engine<FakeOs> {
    engine_at(100_000)
}

fn world(e: &Engine<FakeOs>) -> std::sync::MutexGuard<'_, World> {
    e.os().world.lock().unwrap()
}

fn locks() -> HeldLocks {
    HeldLocks::scheduler_grant(vec![Lock::Input])
}

fn key(vk: u16, extended: bool) -> Press {
    Press::Key { vk, extended }
}

/// The UTF-16 units a batch types, checking each is pressed then released straight away.
fn typed(batch: &[Event]) -> Vec<u16> {
    batch
        .chunks(2)
        .map(|pair| match pair {
            [Event::Down(Press::Unit(a)), Event::Up(Press::Unit(b))] if a == b => *a,
            _ => panic!("not a press and release of one unit"),
        })
        .collect()
}

// --- the lock ---

#[test]
fn without_the_input_lock_nothing_is_sent() {
    let e = engine();
    let other = HeldLocks::scheduler_grant(vec![Lock::Console]);
    let mut called = false;
    let r = e.type_text(&other, "hi", &mut || {
        called = true;
        Ok(())
    });
    assert_eq!(r, Err(PlatformError::NoLock));
    assert!(!called);
    assert_eq!(
        e.key(&other, Key::Enter, Mods::default()),
        Err(PlatformError::NoLock)
    );
    assert_eq!(
        e.click(&other, Point { x: 0, y: 0 }, Button::Left),
        Err(PlatformError::NoLock)
    );
    assert!(world(&e).sent.is_empty());
}

// --- typing ---

#[test]
fn between_runs_after_each_batch_with_the_batch_already_sent() {
    let e = engine();
    let text = "x".repeat(FIRST_BATCH_CHARS * 2 + 1);
    let mut seen = Vec::new();
    e.type_text(&locks(), &text, &mut || {
        seen.push(world(&e).sent.len());
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, [1, 2, 3]);
}

#[test]
fn an_error_from_between_stops_typing_and_is_returned() {
    let e = engine();
    let text = "x".repeat(FIRST_BATCH_CHARS * 3);
    for err in [PlatformError::Cancelled, PlatformError::Busy] {
        world(&e).sent.clear();
        assert_eq!(e.type_text(&locks(), &text, &mut || Err(err)), Err(err));
        assert_eq!(world(&e).sent.len(), 1);
    }
}

#[test]
fn empty_text_sends_nothing_and_never_calls_between() {
    let e = engine();
    e.type_text(&locks(), "", &mut || panic!("no batch ran"))
        .unwrap();
    assert!(world(&e).sent.is_empty());
}

#[test]
fn a_control_character_refuses_the_whole_text_before_anything_is_typed() {
    let e = engine();
    for text in ["hello\r", "\nx", "a\tb", "a\0b", "a\u{85}b"] {
        assert_eq!(
            e.type_text(&locks(), text, &mut || panic!("no batch ran")),
            Err(INVALID),
            "{}",
            text.len()
        );
    }
    assert!(world(&e).sent.is_empty());
}

#[test]
fn a_slow_machine_shrinks_later_batches_to_fit_the_budget() {
    let e = engine();
    // 2 ms per event, as a slow low-level hook in another app could make it.
    world(&e).per_event = Duration::from_millis(2);
    let text = "x".repeat(FIRST_BATCH_CHARS * 5);
    e.type_text(&locks(), &text, &mut || Ok(())).unwrap();
    let w = world(&e);
    let (first, later) = w.sent.split_first().unwrap();
    assert_eq!(
        first.len(),
        FIRST_BATCH_CHARS * 2,
        "the first batch measures"
    );
    for batch in later {
        let took = w.per_event * batch.len() as u32;
        assert!(took <= BATCH, "{took:?}");
    }
    let units: usize = w.sent.iter().map(|b| typed(b).len()).sum();
    assert_eq!(units, text.len());
}

#[test]
fn a_very_slow_machine_still_types_one_character_at_a_time() {
    let e = engine();
    world(&e).per_event = Duration::from_millis(100);
    e.type_text(&locks(), &"x".repeat(FIRST_BATCH_CHARS + 2), &mut || Ok(()))
        .unwrap();
    assert_eq!(world(&e).sent.len(), 3);
}

proptest! {
    /// Any text comes out whole and in order, in batches that fit, each balanced, and no batch
    /// ends inside a surrogate pair.
    #[test]
    fn typing_partitions_the_text(text in "[^\\p{Cc}]{0,120}", micros in 0u64..3000) {
        let e = engine();
        world(&e).per_event = Duration::from_micros(micros);
        let mut calls = 0;
        e.type_text(&locks(), &text, &mut || { calls += 1; Ok(()) }).unwrap();
        let w = world(&e);
        prop_assert_eq!(calls, w.sent.len());
        let mut all = Vec::new();
        for batch in &w.sent {
            let units = typed(batch);
            prop_assert!(char::decode_utf16(units.iter().copied()).all(|c| c.is_ok()));
            prop_assert!(units.len() <= FIRST_BATCH_CHARS * 2);
            all.extend(units);
        }
        prop_assert_eq!(all, text.encode_utf16().collect::<Vec<_>>());
    }
}

// --- key ---

#[test]
fn key_wraps_the_press_in_its_modifiers_in_one_send() {
    let e = engine();
    let mods = Mods {
        ctrl: true,
        alt: true,
        shift: true,
        win: true,
    };
    e.key(&locks(), Key::Enter, mods).unwrap();
    let (c, a, s, w_, k) = (
        key(VK_CONTROL, false),
        key(VK_MENU, false),
        key(VK_SHIFT, false),
        key(VK_LWIN, true),
        key(VK_RETURN, false),
    );
    assert_eq!(
        world(&e).sent,
        [vec![
            Event::Down(c),
            Event::Down(a),
            Event::Down(s),
            Event::Down(w_),
            Event::Down(k),
            Event::Up(k),
            Event::Up(w_),
            Event::Up(s),
            Event::Up(a),
            Event::Up(c),
        ]]
    );
}

#[test]
fn navigation_keys_are_extended_and_a_letter_is_its_virtual_key() {
    let e = engine();
    e.key(&locks(), Key::Left, Mods::default()).unwrap();
    e.key(&locks(), Key::Char('f'), Mods::default()).unwrap();
    let w = world(&e);
    assert_eq!(w.sent[0][0], Event::Down(key(VK_LEFT, true)));
    assert_eq!(w.sent[1][0], Event::Down(key(u16::from(b'F'), false)));
}

#[test]
fn a_key_no_virtual_key_names_is_refused() {
    let e = engine();
    assert_eq!(
        e.key(&locks(), Key::Char('!'), Mods::default()),
        Err(INVALID)
    );
    assert!(world(&e).sent.is_empty());
}

// --- click ---

#[test]
fn click_moves_presses_and_releases_in_one_send() {
    let e = engine();
    e.click(&locks(), Point { x: 500, y: 250 }, Button::Right)
        .unwrap();
    let w = world(&e);
    assert_eq!(w.sent.len(), 1);
    let b = Press::Button(Button::Right);
    assert_eq!(w.sent[0][1..], [Event::Down(b), Event::Up(b)]);
    let Event::MoveTo { x, y } = w.sent[0][0] else {
        panic!("no move first");
    };
    // The fake desktop starts at x = -1000 and is 3000 wide.
    assert_eq!(x as i64 * 3000 / 65536 - 1000, 500);
    assert_eq!(y as i64 * 1000 / 65536, 250);
}

#[test]
fn scroll_moves_over_the_point_and_turns_the_wheel_in_one_send() {
    let e = engine();
    e.scroll(&locks(), Point { x: 500, y: 250 }, -3).unwrap();
    let w = world(&e);
    assert_eq!(w.sent.len(), 1);
    assert!(matches!(
        w.sent[0][..],
        [Event::MoveTo { .. }, Event::Wheel(-3)]
    ));
}

#[test]
fn scroll_needs_the_lock_and_a_point_on_the_desktop() {
    let e = engine();
    let on = Point { x: 0, y: 0 };
    assert_eq!(
        e.scroll(&HeldLocks::none(), on, 1),
        Err(PlatformError::NoLock)
    );
    assert!(e.scroll(&locks(), Point { x: 9000, y: 0 }, 1).is_err());
    assert!(world(&e).sent.is_empty());
}

#[test]
fn swapped_buttons_send_the_other_physical_button() {
    let e = engine();
    world(&e).swapped = true;
    e.click(&locks(), Point { x: 0, y: 0 }, Button::Left)
        .unwrap();
    e.click(&locks(), Point { x: 0, y: 0 }, Button::Middle)
        .unwrap();
    let w = world(&e);
    assert_eq!(w.sent[0][1], Event::Down(Press::Button(Button::Right)));
    assert_eq!(w.sent[1][1], Event::Down(Press::Button(Button::Middle)));
}

#[test]
fn a_point_off_the_desktop_is_refused_rather_than_clamped_to_an_edge() {
    let e = engine();
    for (x, y) in [(-1001, 0), (2000, 0), (0, -1), (0, 1000)] {
        assert_eq!(
            e.click(&locks(), Point { x, y }, Button::Left),
            Err(INVALID),
            "{x},{y}"
        );
    }
    assert!(world(&e).sent.is_empty());
}

#[test]
fn an_empty_desktop_has_no_valid_point() {
    assert_eq!(normal(0, 0, 0), None);
}

proptest! {
    /// Windows maps a normalized coordinate to `n * size / 65536`: every pixel comes back as itself
    /// up to 32768 pixels across, where a pixel is still two normalized units wide.
    #[test]
    fn normal_round_trips_every_pixel(
        origin in -20_000i32..20_000,
        (size, offset) in (1i32..=32_768).prop_flat_map(|s| (Just(s), 0..s)),
    ) {
        let n = normal(origin + offset, origin, size).unwrap();
        prop_assert!((0..=65535).contains(&n));
        prop_assert_eq!(i64::from(n) * i64::from(size) / 65536, i64::from(offset));
    }
}

// --- refusal and release ---

#[test]
fn a_refused_send_is_denied_with_or_without_an_error_code() {
    for code in [ERROR_ACCESS_DENIED, 0] {
        let e = engine();
        world(&e).script.push_back((0, code));
        assert_eq!(
            e.key(&locks(), Key::Enter, Mods::default()),
            Err(PlatformError::Denied),
            "{code}"
        );
        // Nothing went in, so nothing is held and no key-up follows.
        assert_eq!(world(&e).sent.len(), 1);
    }
}

#[test]
fn another_error_code_keeps_its_mapping() {
    let e = engine();
    world(&e).script.push_back((0, ERROR_NOT_ENOUGH_MEMORY));
    assert_eq!(
        e.key(&locks(), Key::Enter, Mods::default()),
        Err(PlatformError::Os(i64::from(ERROR_NOT_ENOUGH_MEMORY)))
    );
}

#[test]
fn a_partial_send_releases_what_went_in_newest_first() {
    let e = engine();
    let ctrl_shift = Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    // Ctrl and Shift go in, the rest is refused.
    world(&e).script.push_back((2, ERROR_ACCESS_DENIED));
    assert_eq!(
        e.key(&locks(), Key::Enter, ctrl_shift),
        Err(PlatformError::Denied)
    );
    let (c, s) = (key(VK_CONTROL, false), key(VK_SHIFT, false));
    assert_eq!(world(&e).sent[1], [Event::Up(s), Event::Up(c)]);
    // They are gone, so a stop has nothing left to send.
    e.release_all();
    assert_eq!(world(&e).sent.len(), 2);
}

#[test]
fn release_all_with_nothing_held_sends_nothing() {
    let e = engine();
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    e.click(&locks(), Point { x: 0, y: 0 }, Button::Left)
        .unwrap();
    e.type_text(&locks(), "hi", &mut || Ok(())).unwrap();
    let before = world(&e).sent.len();
    e.release_all();
    assert_eq!(world(&e).sent.len(), before);
}

#[test]
fn a_failed_release_stays_held_until_release_all_gets_it_out() {
    let e = engine();
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let c = key(VK_CONTROL, false);
    {
        let mut w = world(&e);
        w.script.push_back((1, ERROR_ACCESS_DENIED)); // Ctrl down goes in.
        w.script.push_back((0, ERROR_ACCESS_DENIED)); // Its release does not.
        w.script.push_back((0, ERROR_ACCESS_DENIED)); // Nor the first stop's.
    }
    assert!(e.key(&locks(), Key::Enter, ctrl).is_err());
    e.release_all();
    e.release_all();
    assert_eq!(world(&e).sent[3], [Event::Up(c)]);
    let sends = world(&e).sent.len();
    e.release_all();
    assert_eq!(world(&e).sent.len(), sends, "the last one went through");
}

#[test]
fn a_click_cut_short_after_the_press_releases_the_button() {
    let e = engine();
    world(&e).script.push_back((2, ERROR_ACCESS_DENIED));
    assert!(
        e.click(&locks(), Point { x: 0, y: 0 }, Button::Left)
            .is_err()
    );
    let b = Press::Button(Button::Left);
    assert_eq!(world(&e).sent[1], [Event::Up(b)]);
}

#[test]
fn a_typed_character_cut_in_half_is_released() {
    let e = engine();
    world(&e).script.push_back((1, ERROR_ACCESS_DENIED));
    assert!(e.type_text(&locks(), "é", &mut || Ok(())).is_err());
    assert_eq!(world(&e).sent[1], [Event::Up(Press::Unit(0xE9))]);
}

proptest! {
    /// However far a send gets, afterwards every press that went in has been released, once,
    /// newest first.
    #[test]
    fn a_cut_at_any_point_leaves_nothing_held(cut in 0usize..10) {
        let e = engine();
        world(&e).script.push_back((cut, ERROR_ACCESS_DENIED));
        let all = Mods { ctrl: true, alt: true, shift: true, win: true };
        let _ = e.key(&locks(), Key::Enter, all);
        let w = world(&e);
        let mut down = Vec::new();
        for ev in &w.sent[0][..cut] {
            match ev {
                Event::Down(p) => down.push(*p),
                Event::Up(p) => down.retain(|h| h != p),
                Event::MoveTo { .. } | Event::Wheel(_) => {}
            }
        }
        if down.is_empty() {
            prop_assert_eq!(w.sent.len(), 1);
        } else {
            let ups: Vec<Event> = down.iter().rev().map(|p| Event::Up(*p)).collect();
            prop_assert_eq!(&w.sent[1], &ups);
        }
    }
}

#[test]
fn a_press_still_stuck_is_released_before_the_next_send() {
    let e = engine();
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    world(&e)
        .script
        .extend([(1, ERROR_ACCESS_DENIED), (0, ERROR_ACCESS_DENIED)]);
    assert!(e.key(&locks(), Key::Enter, ctrl).is_err());
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    let c = key(VK_CONTROL, false);
    let enter = key(VK_RETURN, false);
    let w = world(&e);
    assert_eq!(w.sent[2], [Event::Up(c)]);
    assert_eq!(w.sent[3], [Event::Down(enter), Event::Up(enter)]);
}

#[test]
fn nothing_is_sent_over_a_press_that_will_not_release() {
    let e = engine();
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    world(&e).script.extend([
        (1, ERROR_ACCESS_DENIED),
        (0, ERROR_ACCESS_DENIED),
        (0, ERROR_ACCESS_DENIED),
    ]);
    assert!(e.key(&locks(), Key::Enter, ctrl).is_err());
    assert_eq!(
        e.key(&locks(), Key::Enter, Mods::default()),
        Err(PlatformError::Denied)
    );
    let c = key(VK_CONTROL, false);
    let w = world(&e);
    assert_eq!(w.sent.len(), 3, "only the failed release went out");
    assert_eq!(w.sent[2], [Event::Up(c)]);
}

// --- keys the user holds ---

#[test]
fn a_held_modifier_refuses_every_send() {
    let e = engine();
    world(&e).modifier = true;
    assert_eq!(
        e.key(&locks(), Key::Enter, Mods::default()),
        Err(PlatformError::Busy)
    );
    assert_eq!(
        e.click(&locks(), Point { x: 0, y: 0 }, Button::Left),
        Err(PlatformError::Busy)
    );
    assert_eq!(
        e.type_text(&locks(), "hi", &mut || panic!("no batch ran")),
        Err(PlatformError::Busy)
    );
    assert!(world(&e).sent.is_empty());
}

#[test]
fn a_modifier_pressed_during_typing_stops_the_next_batch() {
    let e = engine();
    let text = "x".repeat(FIRST_BATCH_CHARS * 2);
    let r = e.type_text(&locks(), &text, &mut || {
        world(&e).modifier = true;
        Ok(())
    });
    assert_eq!(r, Err(PlatformError::Busy));
    assert_eq!(world(&e).sent.len(), 1);
}

#[test]
fn a_held_modifier_never_stops_a_release() {
    let e = engine();
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    world(&e)
        .script
        .extend([(1, ERROR_ACCESS_DENIED), (0, ERROR_ACCESS_DENIED)]);
    assert!(e.key(&locks(), Key::Enter, ctrl).is_err());
    world(&e).modifier = true;
    e.release_all();
    assert_eq!(world(&e).sent[2], [Event::Up(key(VK_CONTROL, false))]);
}

// --- the idle clock ---

const MS: Duration = Duration::from_millis(1);

fn advance(e: &Engine<FakeOs>, ms: u32) {
    let mut w = world(e);
    w.tick = w.tick.wrapping_add(ms);
}

fn user_input(e: &Engine<FakeOs>) {
    let mut w = world(e);
    w.last_input = w.tick;
}

#[test]
fn age_counts_from_the_users_last_input() {
    let e = engine();
    advance(&e, 700);
    assert_eq!(e.last_input_age(), 700 * MS);
    user_input(&e);
    advance(&e, 300);
    assert_eq!(e.last_input_age(), 300 * MS);
}

#[test]
fn cays_own_input_does_not_reset_the_age() {
    let e = engine();
    advance(&e, 2000);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    advance(&e, 10);
    assert_eq!(e.last_input_age(), 2010 * MS);
    // Still the user's age long after the send: the tick stays Cay's.
    advance(&e, 5000);
    assert_eq!(e.last_input_age(), 7010 * MS);
}

#[test]
fn typing_with_a_slow_send_stays_cays_own() {
    let e = engine();
    world(&e).per_event = Duration::from_millis(1);
    advance(&e, 2000);
    e.type_text(&locks(), &"x".repeat(FIRST_BATCH_CHARS), &mut || Ok(()))
        .unwrap();
    let took = (FIRST_BATCH_CHARS * 2) as u32;
    assert_eq!(e.last_input_age(), (2000 + took) * MS);
}

#[test]
fn a_send_that_outlasts_the_tolerance_stays_cays_own() {
    let e = engine();
    advance(&e, 2000);
    world(&e).per_event = Duration::from_millis(40);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    assert_eq!(e.last_input_age(), 2080 * MS);
}

#[test]
fn a_read_during_a_send_does_not_take_it_for_the_user() {
    let e = engine();
    advance(&e, 2000);
    let gate = Arc::new(Barrier::new(2));
    world(&e).in_flight = Some(gate.clone());
    let age = std::thread::scope(|scope| {
        scope.spawn(|| e.key(&locks(), Key::Enter, Mods::default()).unwrap());
        gate.wait();
        let age = e.last_input_age();
        gate.wait();
        age
    });
    assert_eq!(age, 2000 * MS);
}

#[test]
fn user_input_just_before_a_send_is_still_the_users() {
    let e = engine();
    advance(&e, 2000);
    user_input(&e);
    advance(&e, 10);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    advance(&e, 100);
    assert_eq!(e.last_input_age(), 110 * MS);
}

#[test]
fn input_at_about_50_ms_from_a_send_splits_cays_from_the_users() {
    let e = engine();
    advance(&e, 2000);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    advance(&e, 50);
    user_input(&e);
    assert_eq!(e.last_input_age(), 2050 * MS, "50 ms after is still Cay's");

    let e = engine();
    advance(&e, 2000);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    advance(&e, 51);
    user_input(&e);
    assert_eq!(
        e.last_input_age(),
        Duration::ZERO,
        "51 ms after is the user's"
    );
}

#[test]
fn the_age_survives_the_tick_wrapping() {
    let e = engine_at(u32::MAX - 100);
    advance(&e, 300);
    assert_eq!(e.last_input_age(), 300 * MS);
    e.key(&locks(), Key::Enter, Mods::default()).unwrap();
    advance(&e, 10);
    assert_eq!(e.last_input_age(), 310 * MS);
}

#[test]
fn an_input_tick_just_ahead_of_the_clock_reads_as_no_age() {
    let e = engine();
    world(&e).last_input = 100_005;
    assert_eq!(e.last_input_age(), Duration::ZERO);
}

// --- nothing typed in Debug ---

#[test]
fn debug_output_never_holds_a_typed_character() {
    let unit = u16::from(b'q');
    assert_eq!(format!("{:?}", Press::Unit(unit)), "Unit(..)");
    assert!(!format!("{:?}", Event::Down(Press::Unit(unit))).contains("113"));
    let e = engine();
    // A character cut in half whose release also fails stays in the held list.
    world(&e)
        .script
        .extend([(1, ERROR_ACCESS_DENIED), (0, ERROR_ACCESS_DENIED)]);
    assert!(e.type_text(&locks(), "q", &mut || Ok(())).is_err());
    assert!(!format!("{e:?}").contains("113"));
}

// --- what reaches SendInput ---

#[test]
fn events_become_the_inputs_windows_expects() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let unit = super::to_input(&Event::Up(Press::Unit(0xE9)));
    assert_eq!(unit.r#type, INPUT_KEYBOARD);
    // SAFETY: the type just checked says which union field is set.
    let ki = unsafe { unit.Anonymous.ki };
    assert_eq!((ki.wVk, ki.wScan), (0, 0xE9));
    assert_eq!(ki.dwFlags, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);

    let left = super::to_input(&Event::Down(key(VK_LEFT, true)));
    // SAFETY: as above, a key event.
    let ki = unsafe { left.Anonymous.ki };
    assert_eq!(ki.wVk, VK_LEFT);
    assert_eq!(ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
    assert_ne!(ki.wScan, 0, "pages read the scan code");

    let moved = super::to_input(&Event::MoveTo { x: 7, y: 9 });
    assert_eq!(moved.r#type, INPUT_MOUSE);
    // SAFETY: the type just checked says which union field is set.
    let mi = unsafe { moved.Anonymous.mi };
    assert_eq!((mi.dx, mi.dy), (7, 9));
    assert_eq!(
        mi.dwFlags,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
    );

    let wheel = super::to_input(&Event::Wheel(-2));
    // SAFETY: a wheel event is a mouse event.
    let mi = unsafe { wheel.Anonymous.mi };
    assert_eq!(
        (mi.dx, mi.mouseData.cast_signed(), mi.dwFlags),
        (0, -240, MOUSEEVENTF_WHEEL)
    );

    for (b, down, up) in [
        (Button::Left, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        (Button::Right, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        (Button::Middle, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    ] {
        assert_eq!(super::button_flag(b, false), down);
        assert_eq!(super::button_flag(b, true), up);
    }
}
