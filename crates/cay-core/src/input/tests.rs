use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A machine and a clock that starts at `t0`; `at(n)` is `n` ms after it.
struct Rig {
    m: HotkeyMachine,
    t0: Instant,
}

impl Rig {
    fn new() -> Self {
        Rig {
            m: HotkeyMachine::new(SESSION_SILENCE_DEFAULT),
            t0: Instant::now(),
        }
    }

    fn at(&mut self, n: u64, input: Input) -> Vec<Output> {
        self.m.step(self.t0 + ms(n), input)
    }

    fn phase(&self) -> Phase {
        self.m.phase()
    }
}

/// The first press's utterance, as push-to-talk and as a session.
const PTT: Utterance = ptt(1);
const SESSION: Utterance = Utterance {
    utt: 1,
    mode: InputMode::Session,
    clarification: false,
};

const fn ptt(utt: u64) -> Utterance {
    Utterance {
        utt,
        mode: InputMode::Ptt,
        clarification: false,
    }
}

fn start(utt: u64) -> Output {
    Output::StartCapture { warm: true, utt }
}

// ---- Every transition of the diagram ----

#[test]
fn idle_key_down_starts_capture_and_warming() {
    let mut r = Rig::new();
    assert_eq!(r.at(0, Input::HotkeyDown), vec![start(1)]);
    assert_eq!(r.phase(), Phase::Pressed);
}

#[test]
fn pressed_becomes_holding_when_still_down_at_the_hold_threshold() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(250, Input::Tick), vec![]);
    assert_eq!(r.phase(), Phase::Holding);
}

#[test]
fn holding_key_up_finalises_push_to_talk() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(300, Input::Tick);
    assert_eq!(r.at(900, Input::HotkeyUp), vec![Output::Finalise(PTT)]);
    assert_eq!(r.phase(), Phase::Finalising);
}

#[test]
fn pressed_key_up_before_threshold_taps_and_opens_the_text_box() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(100, Input::HotkeyUp), vec![Output::OpenTextBox]);
    assert_eq!(r.phase(), Phase::Tapped);
}

#[test]
fn tapped_second_key_down_within_window_starts_a_session() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    assert_eq!(r.at(250, Input::HotkeyDown), vec![Output::StartSession]);
    assert_eq!(r.phase(), Phase::Session);
}

#[test]
fn tapped_window_elapsed_stops_capture_and_types() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    assert_eq!(r.at(400, Input::Tick), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Typing);
}

fn session(r: &mut Rig) {
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    r.at(200, Input::HotkeyDown);
    r.at(260, Input::HotkeyUp);
    assert_eq!(r.phase(), Phase::Session);
}

#[test]
fn session_ends_on_done() {
    let mut r = Rig::new();
    session(&mut r);
    assert_eq!(
        r.at(5_000, Input::SessionDone),
        vec![Output::Finalise(SESSION)]
    );
    assert_eq!(r.phase(), Phase::Finalising);
}

#[test]
fn session_ends_on_key_down() {
    let mut r = Rig::new();
    session(&mut r);
    assert_eq!(
        r.at(5_000, Input::HotkeyDown),
        vec![Output::Finalise(SESSION)]
    );
    assert_eq!(r.phase(), Phase::Finalising);
    // The release of the press that ended it does nothing.
    assert_eq!(r.at(5_100, Input::HotkeyUp), vec![]);
    assert_eq!(r.phase(), Phase::Finalising);
}

#[test]
fn session_ends_after_the_silence_limit_counted_from_the_last_speech() {
    let mut r = Rig::new();
    session(&mut r);
    r.at(10_000, Input::Speech);
    assert_eq!(r.at(29_999, Input::Tick), vec![]);
    assert_eq!(r.phase(), Phase::Session);
    assert_eq!(r.at(30_000, Input::Tick), vec![Output::Finalise(SESSION)]);
}

#[test]
fn session_silence_counts_from_the_session_start_without_speech() {
    let mut r = Rig::new();
    session(&mut r);
    assert_eq!(r.at(20_199, Input::Tick), vec![]);
    assert_eq!(r.at(20_200, Input::Tick), vec![Output::Finalise(SESSION)]);
}

#[test]
fn session_silence_limit_is_the_setting() {
    let mut r = Rig {
        m: HotkeyMachine::new(ms(5_000)),
        t0: Instant::now(),
    };
    session(&mut r);
    assert_eq!(r.at(5_200, Input::Tick), vec![Output::Finalise(SESSION)]);
}

fn typing(r: &mut Rig) {
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    r.at(400, Input::Tick);
    assert_eq!(r.phase(), Phase::Typing);
}

#[test]
fn typing_enter_routes_typed_text() {
    let mut r = Rig::new();
    typing(&mut r);
    assert_eq!(r.at(3_000, Input::Enter), vec![Output::RouteTyped]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn typing_esc_and_focus_lost_go_idle() {
    for input in [Input::Esc, Input::FocusLost] {
        let mut r = Rig::new();
        typing(&mut r);
        assert_eq!(r.at(3_000, input), vec![]);
        assert_eq!(r.phase(), Phase::Idle);
    }
}

#[test]
fn finalising_final_transcript_routes_and_goes_idle() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    assert_eq!(
        r.at(700, Input::FinalTranscript(1)),
        vec![Output::Route(PTT)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_session_routes_its_last_utterance_after_ending() {
    let mut r = Rig::new();
    session(&mut r);
    r.at(5_000, Input::SessionDone);
    assert_eq!(
        r.at(5_100, Input::FinalTranscript(1)),
        vec![Output::Route(SESSION)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Table rows beyond the diagram ----

#[test]
fn tap_while_a_card_shows_focuses_the_island() {
    let mut r = Rig::new();
    r.at(0, Input::CardPending(true));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(100, Input::HotkeyUp), vec![Output::FocusIsland]);
    // No text box: the window ends in Idle, not Typing.
    assert_eq!(r.at(400, Input::Tick), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn double_tap_while_a_card_shows_still_starts_a_session() {
    let mut r = Rig::new();
    r.at(0, Input::CardPending(true));
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    assert_eq!(r.at(200, Input::HotkeyDown), vec![Output::StartSession]);
}

#[test]
fn a_card_cleared_before_the_tap_opens_the_text_box() {
    let mut r = Rig::new();
    r.at(0, Input::CardPending(true));
    r.at(0, Input::CardPending(false));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(100, Input::HotkeyUp), vec![Output::OpenTextBox]);
}

#[test]
fn hold_while_a_card_shows_is_still_push_to_talk() {
    let mut r = Rig::new();
    r.at(0, Input::CardPending(true));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(600, Input::HotkeyUp), vec![Output::Finalise(PTT)]);
}

#[test]
fn hotkey_while_a_question_is_open_marks_the_utterance_as_a_clarification() {
    let mut r = Rig::new();
    r.at(0, Input::QuestionOpen(true));
    r.at(0, Input::HotkeyDown);
    let clar = Utterance {
        clarification: true,
        ..PTT
    };
    assert_eq!(r.at(600, Input::HotkeyUp), vec![Output::Finalise(clar)]);
    // The answer closes the question; the clarification is still routed as one.
    r.at(650, Input::QuestionOpen(false));
    assert_eq!(
        r.at(700, Input::FinalTranscript(1)),
        vec![Output::Route(clar)]
    );
}

#[test]
fn a_session_started_while_a_question_is_open_is_a_clarification() {
    let mut r = Rig::new();
    r.at(0, Input::QuestionOpen(true));
    session(&mut r);
    let clar = Utterance {
        clarification: true,
        ..SESSION
    };
    assert_eq!(
        r.at(1_000, Input::SessionDone),
        vec![Output::Finalise(clar)]
    );
}

#[test]
fn a_question_also_counts_as_a_card_for_a_tap() {
    let mut r = Rig::new();
    r.at(0, Input::QuestionOpen(true));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(100, Input::HotkeyUp), vec![Output::FocusIsland]);
}

#[test]
fn utterances_after_the_question_closes_are_commands() {
    let mut r = Rig::new();
    r.at(0, Input::QuestionOpen(true));
    r.at(0, Input::QuestionOpen(false));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(600, Input::HotkeyUp), vec![Output::Finalise(PTT)]);
}

// ---- Fast re-press ----

#[test]
fn fast_re_press_starts_a_new_window_and_routes_in_order() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    // Re-pressed while the first final is still decoding.
    assert_eq!(r.at(650, Input::HotkeyDown), vec![start(2)]);
    assert_eq!(r.phase(), Phase::Pressed);
    r.at(700, Input::QuestionOpen(true));
    // The first final lands mid-hold: it is routed, the hold carries on.
    assert_eq!(
        r.at(950, Input::FinalTranscript(1)),
        vec![Output::Route(PTT)]
    );
    assert_eq!(r.phase(), Phase::Holding);
    assert_eq!(r.at(1_400, Input::HotkeyUp), vec![Output::Finalise(ptt(2))]);
    assert_eq!(
        r.at(1_500, Input::FinalTranscript(2)),
        vec![Output::Route(ptt(2))]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn finals_route_in_press_order() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    r.at(610, Input::QuestionOpen(true));
    r.at(620, Input::HotkeyDown);
    r.at(1_200, Input::HotkeyUp);
    let clar = Utterance {
        clarification: true,
        ..ptt(2)
    };
    assert_eq!(
        r.at(1_300, Input::FinalTranscript(1)),
        vec![Output::Route(PTT)]
    );
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_400, Input::FinalTranscript(2)),
        vec![Output::Route(clar)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_tap_while_a_final_decodes_ends_in_finalising_not_idle() {
    let mut r = Rig::new();
    r.at(0, Input::CardPending(true));
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    r.at(650, Input::HotkeyDown);
    r.at(700, Input::HotkeyUp);
    assert_eq!(r.at(1_000, Input::Tick), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_100, Input::FinalTranscript(1)),
        vec![Output::Route(PTT)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_stray_final_transcript_is_ignored() {
    let mut r = Rig::new();
    assert_eq!(r.at(0, Input::FinalTranscript(1)), vec![]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn an_early_final_waits_and_finals_route_in_press_order() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    r.at(610, Input::QuestionOpen(true));
    r.at(620, Input::HotkeyDown);
    r.at(1_200, Input::HotkeyUp);
    let clar = Utterance {
        clarification: true,
        ..ptt(2)
    };
    // The second final comes first: it waits until the first utterance's final arrives.
    assert_eq!(r.at(1_300, Input::FinalTranscript(2)), vec![]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_400, Input::FinalTranscript(1)),
        vec![Output::Route(PTT), Output::Route(clar)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_final_from_before_a_stop_routes_nothing() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    r.at(700, Input::StopDown);
    r.at(800, Input::HotkeyDown);
    r.at(1_400, Input::HotkeyUp);
    // The first utterance's final was already on its way when the stop came.
    assert_eq!(r.at(1_500, Input::FinalTranscript(1)), vec![]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_600, Input::FinalTranscript(2)),
        vec![Output::Route(ptt(2))]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_final_for_a_cancelled_capture_routes_nothing() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::Esc);
    assert_eq!(r.at(200, Input::FinalTranscript(1)), vec![]);
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Typing and a new press ----

#[test]
fn leaving_typing_with_a_final_still_decoding_waits_for_it() {
    for input in [Input::Enter, Input::Esc, Input::FocusLost] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        r.at(600, Input::HotkeyUp);
        r.at(650, Input::HotkeyDown);
        r.at(700, Input::HotkeyUp);
        r.at(1_000, Input::Tick);
        assert_eq!(r.phase(), Phase::Typing);
        r.at(1_100, input);
        assert_eq!(r.phase(), Phase::Finalising, "{input:?}");
        assert_eq!(
            r.at(1_200, Input::FinalTranscript(1)),
            vec![Output::Route(PTT)]
        );
        assert_eq!(r.phase(), Phase::Idle);
    }
}

#[test]
fn hotkey_down_while_typing_starts_a_new_press() {
    let mut r = Rig::new();
    typing(&mut r);
    assert_eq!(r.at(2_000, Input::HotkeyDown), vec![start(2)]);
    assert_eq!(r.phase(), Phase::Pressed);
}

// ---- Game in front ----

#[test]
fn in_front_of_a_game_a_tap_opens_nothing_and_starts_no_warming() {
    let mut r = Rig::new();
    r.at(0, Input::GameFront(true));
    r.at(0, Input::CardPending(true));
    assert_eq!(
        r.at(0, Input::HotkeyDown),
        vec![Output::StartCapture {
            warm: false,
            utt: 1
        }]
    );
    assert_eq!(r.at(100, Input::HotkeyUp), vec![]);
    assert_eq!(r.at(400, Input::Tick), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn in_front_of_a_game_commands_are_spoken() {
    let mut r = Rig::new();
    r.at(0, Input::GameFront(true));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(600, Input::HotkeyUp), vec![Output::Finalise(PTT)]);
    r.at(700, Input::FinalTranscript(1));
    session(&mut r);
}

#[test]
fn after_the_game_leaves_a_tap_types_again() {
    let mut r = Rig::new();
    r.at(0, Input::GameFront(true));
    r.at(0, Input::GameFront(false));
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.at(100, Input::HotkeyUp), vec![Output::OpenTextBox]);
}

// ---- Boundary timings ----

#[test]
fn key_up_at_249_ms_is_a_tap_and_at_250_or_251_a_hold() {
    for (up, tap) in [(249, true), (250, false), (251, false)] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        let out = r.at(up, Input::HotkeyUp);
        if tap {
            assert_eq!(out, vec![Output::OpenTextBox], "up at {up}");
        } else {
            assert_eq!(out, vec![Output::Finalise(PTT)], "up at {up}");
        }
    }
}

#[test]
fn tick_at_249_ms_stays_pressed_and_at_250_or_251_holds() {
    for (t, phase) in [
        (249, Phase::Pressed),
        (250, Phase::Holding),
        (251, Phase::Holding),
    ] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        r.at(t, Input::Tick);
        assert_eq!(r.phase(), phase, "tick at {t}");
    }
}

#[test]
fn second_down_at_299_ms_is_a_session_and_at_300_or_301_a_new_press() {
    for (gap, session) in [(299, true), (300, false), (301, false)] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        r.at(100, Input::HotkeyUp);
        let out = r.at(100 + gap, Input::HotkeyDown);
        if session {
            assert_eq!(out, vec![Output::StartSession], "gap {gap}");
            assert_eq!(r.phase(), Phase::Session);
        } else {
            assert_eq!(out, vec![Output::StopCapture, start(2)], "gap {gap}");
            assert_eq!(r.phase(), Phase::Pressed);
        }
    }
}

#[test]
fn tick_at_299_ms_after_the_tap_stays_tapped_and_at_300_or_301_types() {
    for (gap, phase) in [
        (299, Phase::Tapped),
        (300, Phase::Typing),
        (301, Phase::Typing),
    ] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        r.at(100, Input::HotkeyUp);
        r.at(100 + gap, Input::Tick);
        assert_eq!(r.phase(), phase, "gap {gap}");
    }
}

#[test]
fn double_tap_window_counts_from_the_release_not_the_press() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(240, Input::HotkeyUp);
    assert_eq!(r.at(500, Input::HotkeyDown), vec![Output::StartSession]);
}

// ---- Wakeups ----

#[test]
fn idle_and_typing_need_no_wakeup() {
    let mut r = Rig::new();
    assert_eq!(r.m.next_wake(), None);
    typing(&mut r);
    assert_eq!(r.m.next_wake(), None);
}

#[test]
fn a_held_key_wakes_only_at_the_hold_threshold() {
    // The backend reports the release; the machine never polls for it.
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    assert_eq!(r.m.next_wake(), Some(r.t0 + HOLD_THRESHOLD));
    r.at(300, Input::Tick);
    assert_eq!(r.m.next_wake(), None);
    r.at(400, Input::HotkeyUp);
    assert_eq!(r.m.next_wake(), None);
}

#[test]
fn tapped_and_session_wake_at_their_deadlines() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    assert_eq!(r.m.next_wake(), Some(r.t0 + ms(100) + DOUBLE_TAP_WINDOW));
    r.at(200, Input::HotkeyDown);
    assert_eq!(
        r.m.next_wake(),
        Some(r.t0 + ms(200) + SESSION_SILENCE_DEFAULT)
    );
}

// ---- Emergency stop from every state ----

/// Drives a fresh rig into each phase.
fn in_each_phase() -> Vec<(Phase, Rig)> {
    let mut out = Vec::new();
    out.push((Phase::Idle, Rig::new()));
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    out.push((Phase::Pressed, r));
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(300, Input::Tick);
    out.push((Phase::Holding, r));
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(100, Input::HotkeyUp);
    out.push((Phase::Tapped, r));
    let mut r = Rig::new();
    session(&mut r);
    out.push((Phase::Session, r));
    let mut r = Rig::new();
    typing(&mut r);
    out.push((Phase::Typing, r));
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    out.push((Phase::Finalising, r));
    out
}

/// 1 ms after the last setup step of [`in_each_phase`], inside every timer.
fn inside(phase: Phase) -> u64 {
    match phase {
        Phase::Idle => 0,
        Phase::Pressed => 1,
        Phase::Holding => 301,
        Phase::Tapped => 101,
        Phase::Session => 261,
        Phase::Typing => 401,
        Phase::Finalising => 601,
    }
}

#[test]
fn emergency_stop_from_every_state_stops_everything_and_goes_idle() {
    let phases = in_each_phase();
    assert_eq!(phases.len(), 7);
    for (phase, mut r) in phases {
        assert_eq!(r.phase(), phase);
        assert_eq!(
            r.at(30_000, Input::StopDown),
            vec![Output::StopAll],
            "from {phase:?}"
        );
        assert_eq!(r.phase(), Phase::Idle, "from {phase:?}");
        assert_eq!(r.m.next_wake(), None, "from {phase:?}");
        // Nothing decoding survives the stop.
        assert_eq!(
            r.at(30_100, Input::FinalTranscript(1)),
            vec![],
            "from {phase:?}"
        );
    }
}

#[test]
fn stop_while_held_ignores_the_later_release() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(300, Input::Tick);
    r.at(400, Input::StopDown);
    assert_eq!(r.at(500, Input::HotkeyUp), vec![]);
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Esc while listening ----

#[test]
fn esc_while_capturing_cancels_without_finalising() {
    for phase in [
        Phase::Pressed,
        Phase::Holding,
        Phase::Tapped,
        Phase::Session,
    ] {
        let (_, mut r) = in_each_phase()
            .into_iter()
            .find(|(p, _)| *p == phase)
            .unwrap();
        let t = inside(phase);
        // No timer is due yet, so Esc meets the phase itself.
        assert!(
            r.m.next_wake().is_none_or(|w| w > r.t0 + ms(t)),
            "{phase:?}"
        );
        assert_eq!(r.at(t, Input::Esc), vec![Output::StopCapture], "{phase:?}");
        assert_eq!(r.phase(), Phase::Idle, "{phase:?}");
        assert_eq!(r.m.next_wake(), None, "{phase:?}");
        // The release of the cancelled press and any later timer do nothing.
        assert_eq!(r.at(t + 5, Input::HotkeyUp), vec![], "{phase:?}");
        assert_eq!(r.at(30_000, Input::Tick), vec![], "{phase:?}");
    }
}

#[test]
fn esc_while_capturing_keeps_an_earlier_decode() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(600, Input::HotkeyUp);
    r.at(650, Input::HotkeyDown);
    assert_eq!(r.at(700, Input::Esc), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(800, Input::FinalTranscript(1)),
        vec![Output::Route(PTT)]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Inputs that do not apply are ignored ----

#[test]
fn inputs_outside_their_state_are_ignored() {
    let ignored: [(Phase, Input); 8] = [
        (Phase::Idle, Input::HotkeyUp),
        (Phase::Idle, Input::Enter),
        (Phase::Idle, Input::SessionDone),
        (Phase::Pressed, Input::HotkeyDown),
        (Phase::Holding, Input::HotkeyDown),
        (Phase::Tapped, Input::HotkeyUp),
        (Phase::Session, Input::Enter),
        (Phase::Typing, Input::SessionDone),
    ];
    for (phase, input) in ignored {
        let (_, mut r) = in_each_phase()
            .into_iter()
            .find(|(p, _)| *p == phase)
            .unwrap();
        let now = inside(phase);
        assert_eq!(r.at(now, input), vec![], "{input:?} in {phase:?}");
        assert_eq!(r.phase(), phase, "{input:?} in {phase:?}");
    }
}

// ---- Properties over generated key sequences ----

/// A small deterministic generator (xorshift64*), so a failure replays from its seed.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[(self.next() % xs.len() as u64) as usize]
    }
}

const INPUTS: [Input; 18] = [
    Input::HotkeyDown,
    Input::HotkeyUp,
    Input::HotkeyDown,
    Input::HotkeyUp,
    Input::StopDown,
    Input::Tick,
    Input::Speech,
    Input::SessionDone,
    // The utterance is picked when the input is sent.
    Input::FinalTranscript(0),
    Input::Enter,
    Input::Esc,
    Input::FocusLost,
    Input::CardPending(true),
    Input::CardPending(false),
    Input::QuestionOpen(true),
    Input::QuestionOpen(false),
    Input::GameFront(true),
    Input::GameFront(false),
];

/// Clock steps around every boundary, plus the silence limit.
const STEPS_MS: [u64; 10] = [0, 1, 100, 249, 250, 251, 299, 300, 301, 20_000];

/// What the outputs so far allow, checked against each new output.
#[derive(Default)]
struct Ledger {
    capturing: bool,
    session: bool,
    /// The utterance of the latest capture.
    utt: u64,
    /// Finalised utterances not yet routed, oldest first, each with whether its final came.
    finalised: VecDeque<(Utterance, bool)>,
}

impl Ledger {
    fn check(&mut self, out: Output, ctx: &str) {
        match out {
            Output::StartCapture { utt, .. } => {
                assert!(!self.capturing, "capture started twice: {ctx}");
                assert_eq!(utt, self.utt + 1, "utterance ids not in press order: {ctx}");
                self.capturing = true;
                self.utt = utt;
            }
            Output::StopCapture => {
                assert!(self.capturing, "stop without capture: {ctx}");
                self.capturing = false;
                self.session = false;
            }
            Output::StartSession => {
                assert!(
                    self.capturing && !self.session,
                    "session without capture: {ctx}"
                );
                self.session = true;
            }
            Output::Finalise(u) => {
                assert!(self.capturing, "finalise without capture: {ctx}");
                assert_eq!(
                    u.mode == InputMode::Session,
                    self.session,
                    "finalise mode: {ctx}"
                );
                assert_eq!(u.utt, self.utt, "finalised another capture: {ctx}");
                self.capturing = false;
                self.session = false;
                self.finalised.push_back((u, false));
            }
            Output::Route(u) => {
                assert_eq!(
                    self.finalised.pop_front(),
                    Some((u, true)),
                    "route out of press order or before its final: {ctx}"
                );
            }
            Output::OpenTextBox | Output::FocusIsland => {
                assert!(
                    self.capturing && !self.session,
                    "tap without capture: {ctx}"
                );
            }
            Output::RouteTyped => assert!(!self.capturing, "typed while capturing: {ctx}"),
            Output::StopAll => {
                *self = Ledger {
                    utt: self.utt,
                    ..Ledger::default()
                }
            }
        }
    }
}

/// Runs one generated sequence, checking every output and the state after every step.
fn run(seed: u64, len: usize) -> (Rig, Instant, Ledger) {
    // Odd and distinct for every seed: xorshift needs a non-zero state.
    let mut g = Gen(seed * 2 + 1);
    let mut r = Rig::new();
    let mut now = r.t0;
    let mut ledger = Ledger::default();
    for i in 0..len {
        now += ms(g.pick(&STEPS_MS));
        let mut input = g.pick(&INPUTS);
        if let Input::FinalTranscript(_) = input {
            // Any utterance so far or the next one: awaited, routed, stopped, cancelled or
            // never pressed.
            input = Input::FinalTranscript(g.next() % (ledger.utt + 2));
        }
        let ctx = format!("seed {seed} step {i} {input:?}");
        let out = r.m.step(now, input);
        let routes: Vec<Output> = out
            .iter()
            .filter(|o| matches!(o, Output::Route(_)))
            .copied()
            .collect();
        assert!(
            out.len() - routes.len() <= 2,
            "too many outputs: {ctx} {out:?}"
        );
        // A final marks the utterance it names, while it is awaited (a timer that ran out
        // first may have just finalised it); every utterance whose final came, and whose
        // elders' finals all came, routes, oldest first.
        let mut awaited = ledger.finalised.clone();
        for o in &out {
            if let Output::Finalise(u) = *o {
                awaited.push_back((u, false));
            }
        }
        let came = |d: &mut VecDeque<(Utterance, bool)>| {
            if let Input::FinalTranscript(utt) = input
                && let Some(a) = d.iter_mut().find(|(u, _)| u.utt == utt)
            {
                a.1 = true;
            }
        };
        came(&mut awaited);
        let ready: Vec<Output> = awaited
            .iter()
            .take_while(|(_, came)| *came)
            .map(|(u, _)| Output::Route(*u))
            .collect();
        assert_eq!(routes, ready, "{ctx}");
        // The machine finalises (a timer) before it takes the final, then routes.
        for o in &out {
            if !matches!(o, Output::Route(_)) {
                ledger.check(*o, &ctx);
            }
        }
        came(&mut ledger.finalised);
        for o in routes {
            ledger.check(o, &ctx);
        }
        let phase = r.phase();
        // The machine's phase agrees with the capture the outputs describe.
        let capturing = matches!(
            phase,
            Phase::Pressed | Phase::Holding | Phase::Tapped | Phase::Session
        );
        assert_eq!(ledger.capturing, capturing, "capture vs {phase:?}: {ctx}");
        assert_eq!(
            ledger.session,
            phase == Phase::Session,
            "session vs {phase:?}: {ctx}"
        );
        // Finalising means a final is awaited; Idle means none is.
        if phase == Phase::Finalising {
            assert!(
                !ledger.finalised.is_empty(),
                "finalising with nothing to decode: {ctx}"
            );
        }
        if phase == Phase::Idle {
            assert!(
                ledger.finalised.is_empty(),
                "idle with a decode pending: {ctx}"
            );
            assert_eq!(r.m.next_wake(), None, "idle wakeup: {ctx}");
        }
        if let Some(w) = r.m.next_wake() {
            assert!(w > now, "wake not in the future: {ctx}");
        }
    }
    (r, now, ledger)
}

#[test]
fn any_sequence_keeps_outputs_consistent_with_the_state() {
    for seed in 0..3_000 {
        run(seed, 60);
    }
}

#[test]
fn stop_after_any_sequence_reaches_idle() {
    for seed in 3_000..4_000 {
        let (mut r, now, mut ledger) = run(seed, 40);
        let out = r.m.step(now, Input::StopDown);
        assert_eq!(out, vec![Output::StopAll], "seed {seed}");
        ledger.check(Output::StopAll, "stop");
        assert!(ledger.finalised.is_empty(), "seed {seed}");
        assert_eq!(r.phase(), Phase::Idle, "seed {seed}");
        assert_eq!(r.m.next_wake(), None, "seed {seed}");
    }
}

#[test]
fn any_sequence_settles_once_the_key_is_released_and_finals_arrive() {
    for seed in 4_000..5_000 {
        let (mut r, mut now, mut ledger) = run(seed, 40);
        // Release, let every timer run out, end a session, deliver every final, leave typing.
        let settle = [
            Input::HotkeyUp,
            Input::Tick,
            Input::SessionDone,
            Input::FinalTranscript(0),
            Input::FinalTranscript(0),
            Input::FinalTranscript(0),
            Input::Esc,
        ];
        for mut input in settle {
            now += ms(30_000);
            if let Input::FinalTranscript(_) = input {
                input = Input::FinalTranscript(ledger.finalised.front().map_or(0, |(u, _)| u.utt));
                if let Some(f) = ledger.finalised.front_mut() {
                    f.1 = true;
                }
            }
            for o in r.m.step(now, input) {
                ledger.check(o, &format!("settle seed {seed}"));
            }
        }
        for _ in 0..10 {
            let oldest = ledger.finalised.front().map_or(0, |(u, _)| u.utt);
            if let Some(f) = ledger.finalised.front_mut() {
                f.1 = true;
            }
            for o in r.m.step(now, Input::FinalTranscript(oldest)) {
                ledger.check(o, &format!("drain seed {seed}"));
            }
        }
        assert!(ledger.finalised.is_empty(), "seed {seed}");
        assert_eq!(r.phase(), Phase::Idle, "seed {seed}");
        assert_eq!(r.m.next_wake(), None, "seed {seed}");
    }
}
