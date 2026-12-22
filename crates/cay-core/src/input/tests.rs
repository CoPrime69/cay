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
            m: HotkeyMachine::default(),
            t0: Instant::now(),
        }
    }

    fn at(&mut self, n: u64, input: Input) -> Vec<Output> {
        self.m.step(self.t0 + ms(n), input)
    }

    fn phase(&self) -> Phase {
        self.m.phase()
    }

    /// A press at `n` and its release 50 ms on.
    fn press(&mut self, n: u64) -> Vec<Output> {
        let out = self.at(n, Input::HotkeyDown);
        assert_eq!(self.at(n + 50, Input::HotkeyUp), vec![]);
        out
    }
}

const fn said(utt: u64) -> Utterance {
    Utterance {
        utt,
        clarification: false,
    }
}

fn start(utt: u64) -> Output {
    Output::StartCapture {
        warm: true,
        utt,
        session: false,
    }
}

// ---- One press ----

#[test]
fn a_press_starts_listening_and_its_release_means_nothing() {
    let mut r = Rig::new();
    assert_eq!(r.at(0, Input::HotkeyDown), vec![start(1)]);
    assert_eq!(r.phase(), Phase::Listening);
    for release in [10, 249, 5_000] {
        let mut r = Rig::new();
        r.at(0, Input::HotkeyDown);
        assert_eq!(r.at(release, Input::HotkeyUp), vec![], "up at {release}");
        assert_eq!(r.phase(), Phase::Listening, "up at {release}");
    }
}

#[test]
fn a_second_press_stops_and_sends() {
    let mut r = Rig::new();
    r.press(0);
    assert_eq!(
        r.at(1_000, Input::HotkeyDown),
        vec![Output::Finalise(said(1))]
    );
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_100, Input::FinalTranscript(1)),
        vec![Output::Route(said(1))]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn the_capture_ending_by_itself_sends() {
    let mut r = Rig::new();
    r.press(0);
    assert_eq!(
        r.at(4_000, Input::EndOfSpeech),
        vec![Output::Finalise(said(1))]
    );
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(r.at(4_001, Input::EndOfSpeech), vec![]);
    assert_eq!(r.at(4_002, Input::HotkeyDown), vec![start(2)]);
}

#[test]
fn a_key_repeat_does_not_flip_state() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    // Auto-repeat: downs with no up, however late.
    for n in [30, 500, 5_000] {
        assert_eq!(r.at(n, Input::HotkeyDown), vec![], "repeat at {n}");
        assert_eq!(r.phase(), Phase::Listening);
    }
    // After the release the next down counts.
    r.at(5_001, Input::HotkeyUp);
    assert_eq!(
        r.at(5_500, Input::HotkeyDown),
        vec![Output::Finalise(said(1))]
    );
}

#[test]
fn a_repeat_reported_as_up_and_down_is_the_same_press() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(30, Input::HotkeyUp);
    assert_eq!(r.at(30, Input::HotkeyDown), vec![]);
    assert_eq!(r.phase(), Phase::Listening);
    r.at(40, Input::HotkeyUp);
    assert_eq!(r.at(199, Input::HotkeyDown), vec![]);
    r.at(199, Input::HotkeyUp);
    assert_eq!(
        r.at(200, Input::HotkeyDown),
        vec![Output::Finalise(said(1))]
    );
}

#[test]
fn a_press_while_a_final_decodes_starts_the_next_and_they_route_in_order() {
    let mut r = Rig::new();
    r.press(0);
    r.press(500);
    assert_eq!(r.press(1_000), vec![start(2)]);
    assert_eq!(r.phase(), Phase::Listening);
    r.press(1_500);
    // The second's final comes first and waits for the first's.
    assert_eq!(r.at(1_600, Input::FinalTranscript(2)), vec![]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_700, Input::FinalTranscript(1)),
        vec![Output::Route(said(1)), Output::Route(said(2))]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_stray_final_transcript_is_ignored() {
    let mut r = Rig::new();
    assert_eq!(r.at(0, Input::FinalTranscript(9)), vec![]);
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Typing ----

fn typing(r: &mut Rig) {
    r.press(0);
    assert_eq!(
        r.at(100, Input::Esc),
        vec![Output::OpenTextBox, Output::StopCapture]
    );
    assert_eq!(r.phase(), Phase::Typing);
}

#[test]
fn esc_while_listening_goes_to_typing_and_routes_nothing() {
    let mut r = Rig::new();
    typing(&mut r);
    assert_eq!(r.at(30_000, Input::EndOfSpeech), vec![]);
    assert_eq!(r.at(30_000, Input::FinalTranscript(1)), vec![]);
    assert_eq!(r.phase(), Phase::Typing);
}

#[test]
fn typing_enter_routes_typed_text() {
    let mut r = Rig::new();
    typing(&mut r);
    assert_eq!(r.at(200, Input::Enter), vec![Output::RouteTyped]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn typing_esc_and_focus_lost_go_idle() {
    for input in [Input::Esc, Input::FocusLost] {
        let mut r = Rig::new();
        typing(&mut r);
        assert_eq!(r.at(200, input), vec![]);
        assert_eq!(r.phase(), Phase::Idle);
    }
}

#[test]
fn a_press_while_typing_listens() {
    let mut r = Rig::new();
    typing(&mut r);
    assert_eq!(r.at(500, Input::HotkeyDown), vec![start(2)]);
    assert_eq!(r.phase(), Phase::Listening);
}

#[test]
fn leaving_typing_with_a_final_still_decoding_waits_for_it() {
    let mut r = Rig::new();
    r.press(0);
    r.press(500);
    r.press(1_000);
    assert_eq!(
        r.at(1_100, Input::Esc),
        vec![Output::OpenTextBox, Output::StopCapture]
    );
    assert_eq!(r.at(1_200, Input::Esc), vec![]);
    assert_eq!(r.phase(), Phase::Finalising);
    assert_eq!(
        r.at(1_300, Input::FinalTranscript(1)),
        vec![Output::Route(said(1))]
    );
    assert_eq!(r.phase(), Phase::Idle);
}

// ---- Cards, questions and games ----

#[test]
fn a_press_over_a_card_listens_and_gives_it_focus_and_esc_opens_no_text_box() {
    for input in [Input::CardPending(true), Input::QuestionOpen(true)] {
        let mut r = Rig::new();
        r.at(0, input);
        assert_eq!(
            r.at(10, Input::HotkeyDown),
            vec![start(1), Output::FocusIsland]
        );
        assert_eq!(r.at(100, Input::Esc), vec![Output::StopCapture]);
        assert_eq!(r.phase(), Phase::Idle);
    }
}

#[test]
fn hotkey_while_a_question_is_open_marks_the_utterance_as_a_clarification() {
    let mut r = Rig::new();
    r.at(0, Input::QuestionOpen(true));
    r.at(10, Input::HotkeyDown);
    // Even if the question closes before the transcript is ready.
    r.at(20, Input::QuestionOpen(false));
    let u = Utterance {
        utt: 1,
        clarification: true,
    };
    assert_eq!(r.at(30, Input::EndOfSpeech), vec![Output::Finalise(u)]);
    assert_eq!(r.at(40, Input::FinalTranscript(1)), vec![Output::Route(u)]);
    // The next is a command again.
    r.at(300, Input::HotkeyUp);
    r.at(400, Input::HotkeyDown);
    assert_eq!(
        r.at(500, Input::EndOfSpeech),
        vec![Output::Finalise(said(2))]
    );
}

#[test]
fn in_front_of_a_game_a_press_starts_no_warming_and_esc_opens_nothing() {
    let mut r = Rig::new();
    r.at(0, Input::GameFront(true));
    assert_eq!(
        r.at(10, Input::HotkeyDown),
        vec![Output::StartCapture {
            warm: false,
            utt: 1,
            session: false,
        }]
    );
    assert_eq!(r.at(100, Input::Esc), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Idle);
    // After the game leaves, Esc types again.
    r.at(200, Input::GameFront(false));
    r.at(210, Input::HotkeyUp);
    r.at(300, Input::HotkeyDown);
    assert_eq!(
        r.at(400, Input::Esc),
        vec![Output::OpenTextBox, Output::StopCapture]
    );
}

// ---- The emergency stop, from each phase ----

fn in_each_phase() -> Vec<(Phase, Rig)> {
    let mut out = vec![(Phase::Idle, Rig::new())];
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    out.push((Phase::Listening, r));
    let mut r = Rig::new();
    typing(&mut r);
    out.push((Phase::Typing, r));
    let mut r = Rig::new();
    r.press(0);
    r.press(500);
    out.push((Phase::Finalising, r));
    out
}

#[test]
fn emergency_stop_from_every_state_stops_everything_and_goes_idle() {
    let phases = in_each_phase();
    assert_eq!(phases.len(), 4);
    for (phase, mut r) in phases {
        assert_eq!(r.phase(), phase);
        assert_eq!(
            r.at(30_000, Input::StopDown),
            vec![Output::StopAll],
            "from {phase:?}"
        );
        assert_eq!(r.phase(), Phase::Idle, "from {phase:?}");
        // Nothing decoding survives the stop.
        assert_eq!(
            r.at(30_100, Input::FinalTranscript(1)),
            vec![],
            "from {phase:?}"
        );
    }
}

#[test]
fn a_stop_with_the_key_down_ignores_its_release_and_its_repeats() {
    let mut r = Rig::new();
    r.at(0, Input::HotkeyDown);
    r.at(400, Input::StopDown);
    assert_eq!(r.at(450, Input::HotkeyDown), vec![]);
    assert_eq!(r.at(500, Input::HotkeyUp), vec![]);
    assert_eq!(r.phase(), Phase::Idle);
    assert_eq!(r.at(900, Input::HotkeyDown), vec![start(2)]);
}

#[test]
fn inputs_outside_their_state_are_ignored() {
    let ignored = [
        (Phase::Idle, Input::HotkeyUp),
        (Phase::Idle, Input::Enter),
        (Phase::Idle, Input::Esc),
        (Phase::Idle, Input::EndOfSpeech),
        (Phase::Listening, Input::Enter),
        (Phase::Listening, Input::FocusLost),
        (Phase::Typing, Input::EndOfSpeech),
        (Phase::Finalising, Input::Esc),
        (Phase::Finalising, Input::EndOfSpeech),
    ];
    for (phase, input) in ignored {
        let (_, mut r) = in_each_phase()
            .into_iter()
            .find(|(p, _)| *p == phase)
            .unwrap();
        assert_eq!(r.at(1_000, input), vec![], "{input:?} in {phase:?}");
        assert_eq!(r.phase(), phase, "{input:?} in {phase:?}");
    }
}

// ---- Voice sessions ----

/// A rig with a session under way, begun at 0.
fn session() -> Rig {
    let mut r = Rig::new();
    r.at(0, Input::Sessions(true));
    let out = r.press(0);
    assert_eq!(
        out,
        vec![Output::StartCapture {
            warm: true,
            utt: 1,
            session: true,
        }]
    );
    r
}

#[test]
fn a_session_goes_on_listening_after_each_command() {
    let mut r = session();
    assert!(r.m.in_session());
    let next = |utt| vec![Output::Next(said(utt))];
    assert_eq!(r.at(3_000, Input::EndOfSpeech), next(1));
    assert_eq!(r.at(6_000, Input::EndOfSpeech), next(2));
    assert_eq!(r.phase(), Phase::Listening);
    let routed = r.at(6_500, Input::FinalTranscript(1));
    assert_eq!(routed, vec![Output::Route(said(1))]);
    assert!(r.m.in_session());
}

#[test]
fn a_press_ends_a_session_and_sends_what_was_being_said() {
    let mut r = session();
    r.at(3_000, Input::EndOfSpeech);
    assert_eq!(r.press(5_000), vec![Output::Finalise(said(2))]);
    assert!(!r.m.in_session());
    r.at(5_100, Input::FinalTranscript(1));
    r.at(5_200, Input::FinalTranscript(2));
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_session_ends_when_told_and_what_was_said_before_still_routes() {
    let mut r = session();
    r.at(3_000, Input::EndOfSpeech);
    assert_eq!(r.at(3_100, Input::EndSession), vec![Output::StopCapture]);
    assert_eq!(r.phase(), Phase::Finalising);
    let routed = r.at(3_200, Input::FinalTranscript(1));
    assert_eq!(routed, vec![Output::Route(said(1))]);
    assert_eq!(r.phase(), Phase::Idle);
}

#[test]
fn a_game_ends_a_session_and_a_press_over_it_starts_none() {
    let mut r = session();
    assert_eq!(
        r.at(1_000, Input::GameFront(true)),
        vec![Output::StopCapture]
    );
    let out = r.press(2_000);
    assert_eq!(
        out,
        vec![Output::StartCapture {
            warm: false,
            utt: 2,
            session: false,
        }]
    );
    assert!(!r.m.in_session());
}

#[test]
fn what_is_said_after_a_question_shows_is_the_answer_to_it() {
    let mut r = session();
    r.at(3_000, Input::EndOfSpeech);
    r.at(3_500, Input::QuestionOpen(true));
    let answer = Utterance {
        utt: 2,
        clarification: true,
    };
    assert_eq!(r.at(6_000, Input::EndOfSpeech), vec![Output::Next(answer)]);
}

#[test]
fn without_a_session_ending_one_means_nothing() {
    let mut r = Rig::new();
    r.press(0);
    assert_eq!(r.at(100, Input::EndSession), vec![]);
    assert_eq!(r.phase(), Phase::Listening);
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

const INPUTS: [Input; 19] = [
    Input::HotkeyDown,
    Input::HotkeyUp,
    Input::HotkeyDown,
    Input::HotkeyUp,
    Input::StopDown,
    Input::EndOfSpeech,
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
    Input::Sessions(true),
    Input::Sessions(false),
    Input::EndSession,
];

/// Clock steps around the guard.
const STEPS_MS: [u64; 7] = [0, 1, 100, 199, 200, 201, 20_000];

/// What the outputs so far allow, checked against each new output.
#[derive(Default)]
struct Ledger {
    capturing: bool,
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
            }
            Output::Finalise(u) => {
                assert!(self.capturing, "finalise without capture: {ctx}");
                assert_eq!(u.utt, self.utt, "finalised another capture: {ctx}");
                self.capturing = false;
                self.finalised.push_back((u, false));
            }
            Output::Next(u) => {
                assert!(self.capturing, "next without capture: {ctx}");
                assert_eq!(u.utt, self.utt, "ended another utterance: {ctx}");
                self.utt += 1;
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
                assert!(self.capturing, "no capture to leave: {ctx}");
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
    let mut key_down = false;
    for i in 0..len {
        now += ms(g.pick(&STEPS_MS));
        let mut input = g.pick(&INPUTS);
        if let Input::FinalTranscript(_) = input {
            // Any utterance so far or the next one: awaited, routed, stopped, cancelled or
            // never pressed.
            input = Input::FinalTranscript(g.next() % (ledger.utt + 2));
        }
        let ctx = format!("seed {seed} step {i} {input:?}");
        let before = r.phase();
        let out = r.m.step(now, input);
        if input == Input::HotkeyDown {
            // A press never opens the text box, and a repeat does nothing at all.
            assert!(!out.contains(&Output::OpenTextBox), "{ctx}");
            if key_down {
                assert_eq!(out, vec![], "repeat: {ctx}");
                assert_eq!(r.phase(), before, "repeat: {ctx}");
            }
            key_down = true;
        } else if input == Input::HotkeyUp {
            assert_eq!(out, vec![], "release: {ctx}");
            assert_eq!(r.phase(), before, "release: {ctx}");
            key_down = false;
        }
        // A final marks the utterance it names, while it is awaited; every utterance whose final
        // came, and whose elders' finals all came, routes, oldest first.
        if let Input::FinalTranscript(utt) = input
            && let Some(a) = ledger.finalised.iter_mut().find(|(u, _)| u.utt == utt)
        {
            a.1 = true;
        }
        let ready: Vec<Output> = ledger
            .finalised
            .iter()
            .take_while(|(_, came)| *came)
            .map(|(u, _)| Output::Route(*u))
            .collect();
        let routes: Vec<Output> = out
            .iter()
            .filter(|o| matches!(o, Output::Route(_)))
            .copied()
            .collect();
        assert_eq!(routes, ready, "{ctx}");
        for o in &out {
            ledger.check(*o, &ctx);
        }
        let phase = r.phase();
        // The machine's phase agrees with the capture the outputs describe.
        assert_eq!(
            ledger.capturing,
            phase == Phase::Listening,
            "capture vs {phase:?}: {ctx}"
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
    }
}

#[test]
fn any_sequence_settles_once_the_capture_ends_and_finals_arrive() {
    for seed in 4_000..5_000 {
        let (mut r, mut now, mut ledger) = run(seed, 40);
        for input in [
            Input::HotkeyUp,
            Input::EndOfSpeech,
            Input::EndSession,
            Input::Esc,
        ] {
            now += ms(30_000);
            for o in r.m.step(now, input) {
                ledger.check(o, &format!("settle seed {seed}"));
            }
        }
        while let Some(f) = ledger.finalised.front_mut() {
            f.1 = true;
            let oldest = f.0.utt;
            for o in r.m.step(now, Input::FinalTranscript(oldest)) {
                ledger.check(o, &format!("drain seed {seed}"));
            }
        }
        assert_eq!(r.phase(), Phase::Idle, "seed {seed}");
    }
}
