//! The hotkey state machine: what a press, a hold, a tap, a double tap and the stop hotkey mean.
//! Pure and clock-injected: the caller passes the monotonic time with every input and acts on the
//! outputs; nothing here touches the OS. docs/architecture.md, "Hotkey", describes it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::memory::InputMode;

/// A press held this long is push-to-talk; a shorter one is a tap.
pub const HOLD_THRESHOLD: Duration = Duration::from_millis(250);
/// A second press this soon after a tap's release starts a voice session.
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(300);
/// The default of the session's silence setting: a session with no speech this long ends.
pub const SESSION_SILENCE_DEFAULT: Duration = Duration::from_secs(20);

/// What the machine is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The main hotkey went down.
    HotkeyDown,
    /// The main hotkey came up.
    HotkeyUp,
    /// The emergency-stop hotkey went down.
    StopDown,
    /// Time passed; sent at [`HotkeyMachine::next_wake`].
    Tick,
    /// Speech was heard in a session; restarts its silence limit.
    Speech,
    /// "done", "bas" or "that's all" ended a session.
    SessionDone,
    /// The final transcript of the utterance with this id is ready. Utterances are routed in
    /// press order, so one whose final comes early waits for the earlier finals. Send one for
    /// every [`Output::Finalise`], even when nothing was said or the decode failed, or the
    /// machine keeps waiting for it; one for an utterance it no longer awaits, such as one
    /// finalised before an [`Output::StopAll`], is ignored.
    FinalTranscript(u64),
    /// Enter in the text box.
    Enter,
    /// Esc in the focused text box, or while the listening pill shows (Esc is registered through
    /// the `Hotkeys` trait only while the pill is listening): closes the text box, or cancels a
    /// capture.
    Esc,
    /// The text box lost focus.
    FocusLost,
    /// Whether the island shows a card waiting for an answer.
    CardPending(bool),
    /// Whether the island has a question open (a question is also a card).
    QuestionOpen(bool),
    /// Whether a fullscreen game is in front.
    GameFront(bool),
}

/// One spoken utterance, from its press to its route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Utterance {
    /// Its id, from [`Output::StartCapture`]; the speech worker's `utt`.
    pub utt: u64,
    /// [`InputMode::Ptt`] or [`InputMode::Session`]; typed text is [`Output::RouteTyped`].
    pub mode: InputMode,
    /// Pressed while a question was open: routed as the answer to that question.
    pub clarification: bool,
}

/// What the caller does. No output for an input means the input is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Start capturing the mic and show "listening", for the utterance `utt` (each press gets
    /// the next id); `warm` is false while a game is in front.
    StartCapture { warm: bool, utt: u64 },
    /// Stop capturing and drop the buffered audio.
    StopCapture,
    /// Open the island's text box with focus.
    OpenTextBox,
    /// Give the island focus so the keyboard can answer its card.
    FocusIsland,
    /// The capture becomes a voice session: close the text box, show the waveform.
    StartSession,
    /// End of the utterance: stop capturing and decode its final transcript.
    Finalise(Utterance),
    /// Route this utterance's final transcript.
    Route(Utterance),
    /// Route the text box's text.
    RouteTyped,
    /// Emergency stop: stop every task and capture.
    StopAll,
}

/// The machine's state, without its timers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Pressed,
    Holding,
    Tapped,
    Session,
    Typing,
    /// Waiting for final transcripts, with the hotkey up.
    Finalising,
}

/// What a tap does once released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapThen {
    TextBox,
    FocusIsland,
    /// A game is in front: typing needs the island, so the tap does nothing.
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Pressed {
        since: Instant,
        clarification: bool,
    },
    Holding {
        clarification: bool,
    },
    Tapped {
        at: Instant,
        then: TapThen,
        clarification: bool,
    },
    Session {
        last_speech: Instant,
        clarification: bool,
    },
    Typing,
    Finalising,
}

/// The hotkey state machine. Feed it every [`Input`] with the current time.
#[derive(Debug)]
pub struct HotkeyMachine {
    state: State,
    /// Finalised utterances not yet routed, oldest first, each with whether its final came.
    decoding: VecDeque<(Utterance, bool)>,
    /// The id of the latest press's utterance.
    utt: u64,
    card: bool,
    question: bool,
    game: bool,
    silence: Duration,
}

impl HotkeyMachine {
    /// `silence` is the session's silence setting ([`SESSION_SILENCE_DEFAULT`] by default).
    pub fn new(silence: Duration) -> Self {
        HotkeyMachine {
            state: State::Idle,
            decoding: VecDeque::new(),
            utt: 0,
            card: false,
            question: false,
            game: false,
            silence,
        }
    }

    pub fn phase(&self) -> Phase {
        match self.state {
            State::Idle => Phase::Idle,
            State::Pressed { .. } => Phase::Pressed,
            State::Holding { .. } => Phase::Holding,
            State::Tapped { .. } => Phase::Tapped,
            State::Session { .. } => Phase::Session,
            State::Typing => Phase::Typing,
            State::Finalising => Phase::Finalising,
        }
    }

    /// When to send the next [`Input::Tick`]: the next timer. `None` when nothing is timed, so
    /// an idle machine causes no wakeups; the release is an input, never polled for here.
    pub fn next_wake(&self) -> Option<Instant> {
        match self.state {
            State::Pressed { since, .. } => Some(since + HOLD_THRESHOLD),
            State::Tapped { at, .. } => Some(at + DOUBLE_TAP_WINDOW),
            State::Session { last_speech, .. } => Some(last_speech + self.silence),
            State::Idle | State::Holding { .. } | State::Typing | State::Finalising => None,
        }
    }

    /// Applies one input at `now` (monotonic, never earlier than the last call).
    pub fn step(&mut self, now: Instant, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        if input == Input::StopDown {
            self.state = State::Idle;
            self.decoding.clear();
            out.push(Output::StopAll);
            return out;
        }
        self.expire(now, &mut out);
        match (self.state, input) {
            (State::Idle | State::Typing | State::Finalising, Input::HotkeyDown) => {
                self.state = State::Pressed {
                    since: now,
                    clarification: self.question,
                };
                self.utt += 1;
                out.push(Output::StartCapture {
                    warm: !self.game,
                    utt: self.utt,
                });
            }
            (State::Pressed { clarification, .. }, Input::HotkeyUp) => {
                let then = if self.game {
                    TapThen::Nothing
                } else if self.card || self.question {
                    out.push(Output::FocusIsland);
                    TapThen::FocusIsland
                } else {
                    out.push(Output::OpenTextBox);
                    TapThen::TextBox
                };
                self.state = State::Tapped {
                    at: now,
                    then,
                    clarification,
                };
            }
            (State::Holding { clarification }, Input::HotkeyUp) => {
                self.finalise(InputMode::Ptt, clarification, &mut out);
            }
            (State::Tapped { clarification, .. }, Input::HotkeyDown) => {
                self.state = State::Session {
                    last_speech: now,
                    clarification,
                };
                out.push(Output::StartSession);
            }
            (State::Session { clarification, .. }, Input::Speech) => {
                self.state = State::Session {
                    last_speech: now,
                    clarification,
                };
            }
            (State::Session { clarification, .. }, Input::HotkeyDown | Input::SessionDone) => {
                self.finalise(InputMode::Session, clarification, &mut out);
            }
            (
                State::Pressed { .. }
                | State::Holding { .. }
                | State::Tapped { .. }
                | State::Session { .. },
                Input::Esc,
            ) => {
                self.state = self.rest();
                out.push(Output::StopCapture);
            }
            (State::Typing, Input::Enter) => {
                self.state = self.rest();
                out.push(Output::RouteTyped);
            }
            (State::Typing, Input::Esc | Input::FocusLost) => self.state = self.rest(),
            (_, Input::FinalTranscript(utt)) => {
                if let Some(d) = self.decoding.iter_mut().find(|(u, _)| u.utt == utt) {
                    d.1 = true;
                }
                while let Some(&(u, true)) = self.decoding.front() {
                    self.decoding.pop_front();
                    out.push(Output::Route(u));
                }
                if self.state == State::Finalising {
                    self.state = self.rest();
                }
            }
            (_, Input::CardPending(on)) => self.card = on,
            (_, Input::QuestionOpen(on)) => self.question = on,
            (_, Input::GameFront(on)) => self.game = on,
            _ => {}
        }
        out
    }

    /// Fires the timers that ran out by `now`.
    fn expire(&mut self, now: Instant, out: &mut Vec<Output>) {
        match self.state {
            State::Pressed {
                since,
                clarification,
            } if now >= since + HOLD_THRESHOLD => {
                self.state = State::Holding { clarification };
            }
            State::Tapped { at, then, .. } if now >= at + DOUBLE_TAP_WINDOW => {
                out.push(Output::StopCapture);
                self.state = match then {
                    TapThen::TextBox => State::Typing,
                    TapThen::FocusIsland | TapThen::Nothing => self.rest(),
                };
            }
            State::Session {
                last_speech,
                clarification,
            } if now >= last_speech + self.silence => {
                self.finalise(InputMode::Session, clarification, out);
            }
            _ => {}
        }
    }

    fn finalise(&mut self, mode: InputMode, clarification: bool, out: &mut Vec<Output>) {
        let u = Utterance {
            utt: self.utt,
            mode,
            clarification,
        };
        self.decoding.push_back((u, false));
        self.state = State::Finalising;
        out.push(Output::Finalise(u));
    }

    /// Where the machine rests with the hotkey up and nothing captured.
    fn rest(&self) -> State {
        if self.decoding.is_empty() {
            State::Idle
        } else {
            State::Finalising
        }
    }
}

#[cfg(test)]
mod tests;
