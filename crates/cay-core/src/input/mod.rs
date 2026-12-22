//! The hotkey state machine: what a press and the stop hotkey mean. One press starts listening and the
//! next ends it; nothing is held. In a voice session the microphone stays open after each command, until
//! the next press or whatever else ends the session. Pure and clock-injected: the caller passes the monotonic time with
//! every input and acts on the outputs; nothing here touches the OS. docs/architecture.md, "Hotkey",
//! describes it.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// A press this soon after the last one is the same press: a bouncing key, or a repeat the hotkey
/// backend can only report as a missed release (`Up` then `Down`).
pub const REPRESS_GUARD: Duration = Duration::from_millis(200);

/// What the machine is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The main hotkey went down.
    HotkeyDown,
    /// The main hotkey came up. A release means nothing, but a further `HotkeyDown` before it is a
    /// key repeat.
    HotkeyUp,
    /// The emergency-stop hotkey went down.
    StopDown,
    /// The capture ended by itself: the speaker finished, nobody spoke, the cap or a lost microphone.
    /// In a session only this utterance ended, and the capture goes on with the next one.
    EndOfSpeech,
    /// Whether a press starts a session: the setting.
    Sessions(bool),
    /// The session is over: the user said so, nobody spoke for long, or the microphone was lost.
    EndSession,
    /// The final transcript of the utterance with this id is ready. Utterances are routed in
    /// press order, so one whose final comes early waits for the earlier finals. Send one for
    /// every [`Output::Finalise`], even when nothing was said or the decode failed, or the
    /// machine keeps waiting for it; one for an utterance it no longer awaits, such as one
    /// finalised before an [`Output::StopAll`], is ignored.
    FinalTranscript(u64),
    /// Enter in the text box.
    Enter,
    /// Esc in the focused text box, or while the listening pill shows (Esc is registered through
    /// the `Hotkeys` trait only while the pill is listening): closes the text box, or goes from
    /// listening to typing.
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
    /// Pressed while a question was open: routed as the answer to that question.
    pub clarification: bool,
}

/// What the caller does. No output for an input means the input is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Start capturing the mic and show "listening", for the utterance `utt` (each press gets
    /// the next id); `warm` is false while a game is in front.
    /// With `session` the capture goes on after each utterance.
    StartCapture { warm: bool, utt: u64, session: bool },
    /// Stop capturing and drop the buffered audio.
    StopCapture,
    /// Open the island's text box with focus.
    OpenTextBox,
    /// Give the island focus so the keyboard can answer its card.
    FocusIsland,
    /// End of the utterance: stop capturing and decode its final transcript.
    Finalise(Utterance),
    /// The same in a session: the capture goes on, and what it hears next is the next id's.
    Next(Utterance),
    /// Route this utterance's final transcript.
    Route(Utterance),
    /// Route the text box's text.
    RouteTyped,
    /// Emergency stop: stop every task and capture.
    StopAll,
}

/// The machine's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Listening,
    Typing,
    /// Waiting for final transcripts.
    Finalising,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Idle,
    Listening {
        clarification: bool,
    },
    Typing,
    Finalising,
}

/// The hotkey state machine. Feed it every [`Input`] with the current time.
#[derive(Debug, Default)]
pub struct HotkeyMachine {
    state: State,
    /// Finalised utterances not yet routed, oldest first, each with whether its final came.
    decoding: VecDeque<(Utterance, bool)>,
    /// The id of the latest press's utterance.
    utt: u64,
    /// The main hotkey is down, so another `HotkeyDown` is a repeat.
    key_down: bool,
    /// When the last press that counted came.
    last_press: Option<Instant>,
    card: bool,
    question: bool,
    game: bool,
    /// The setting.
    sessions: bool,
    /// The open capture is a session's.
    session: bool,
}

impl HotkeyMachine {
    pub fn phase(&self) -> Phase {
        match self.state {
            State::Idle => Phase::Idle,
            State::Listening { .. } => Phase::Listening,
            State::Typing => Phase::Typing,
            State::Finalising => Phase::Finalising,
        }
    }

    /// Whether a voice session is on: the microphone stays open between commands.
    pub fn in_session(&self) -> bool {
        self.session && matches!(self.state, State::Listening { .. })
    }

    /// Applies one input at `now` (monotonic, never earlier than the last call).
    pub fn step(&mut self, now: Instant, input: Input) -> Vec<Output> {
        let mut out = Vec::new();
        match (self.state, input) {
            (_, Input::StopDown) => {
                self.state = State::Idle;
                self.decoding.clear();
                out.push(Output::StopAll);
            }
            (_, Input::HotkeyUp) => self.key_down = false,
            (state, Input::HotkeyDown) => {
                let repeat = std::mem::replace(&mut self.key_down, true)
                    || self.last_press.is_some_and(|at| now < at + REPRESS_GUARD);
                if !repeat {
                    self.last_press = Some(now);
                    match state {
                        State::Listening { clarification } => {
                            self.finalise(clarification, &mut out);
                        }
                        _ => self.listen(&mut out),
                    }
                }
            }
            (State::Listening { clarification }, Input::EndOfSpeech) if self.session => {
                let u = Utterance {
                    utt: self.utt,
                    clarification,
                };
                self.decoding.push_back((u, false));
                self.utt += 1;
                self.state = State::Listening {
                    clarification: self.question,
                };
                out.push(Output::Next(u));
            }
            (State::Listening { clarification }, Input::EndOfSpeech) => {
                self.finalise(clarification, &mut out);
            }
            (State::Listening { .. }, Input::EndSession) if self.session => {
                self.state = self.rest();
                out.push(Output::StopCapture);
            }
            (State::Listening { .. }, Input::Esc) => {
                // The text box first: the island then goes straight from listening to typing.
                if self.game || self.card || self.question {
                    self.state = self.rest();
                } else {
                    self.state = State::Typing;
                    out.push(Output::OpenTextBox);
                }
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
            (state, Input::QuestionOpen(on)) => {
                self.question = on;
                // What is said next answers it. A press's own words were begun before it showed.
                if self.session && matches!(state, State::Listening { .. }) {
                    self.state = State::Listening { clarification: on };
                }
            }
            (state, Input::GameFront(on)) => {
                self.game = on;
                // A game's own sound and its players' talk are not for Cay.
                if on && self.session && matches!(state, State::Listening { .. }) {
                    self.state = self.rest();
                    out.push(Output::StopCapture);
                }
            }
            (_, Input::Sessions(on)) => self.sessions = on,
            _ => {}
        }
        out
    }

    fn listen(&mut self, out: &mut Vec<Output>) {
        self.state = State::Listening {
            clarification: self.question,
        };
        self.utt += 1;
        self.session = self.sessions && !self.game;
        out.push(Output::StartCapture {
            warm: !self.game,
            utt: self.utt,
            session: self.session,
        });
        // No listening island covers a card, so the keyboard can still answer it.
        if !self.game && (self.card || self.question) {
            out.push(Output::FocusIsland);
        }
    }

    fn finalise(&mut self, clarification: bool, out: &mut Vec<Output>) {
        let u = Utterance {
            utt: self.utt,
            clarification,
        };
        self.decoding.push_back((u, false));
        self.state = State::Finalising;
        out.push(Output::Finalise(u));
    }

    /// Where the machine rests with nothing captured.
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
