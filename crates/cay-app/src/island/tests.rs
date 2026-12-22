use std::time::{Duration, Instant};

use cay_platform::{Anchor, ControlId, IslandInput, Key, Mods, View, WindowId};
use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::ids::{CardId, TaskId};
use cay_skill_api::text::UserText;
use proptest::prelude::*;

use super::*;

mod ring;

const ARM: Duration = cay_core::exec::gate::ARM_DELAY;

/// An island and a clock.
struct T {
    i: Island,
    now: Instant,
    no_frames: bool,
}

impl T {
    fn new() -> T {
        T {
            i: Island::new(),
            now: Instant::now(),
            no_frames: false,
        }
    }

    fn tick(&mut self, d: Duration) {
        self.now += d;
    }

    /// The window presents each frame asked for at once, unless a test holds it back.
    fn present(&mut self, out: &[Effect]) {
        if self.no_frames {
            return;
        }
        if let Some(version) = shown(out).map(|s| s.version) {
            self.i.on_input(
                IslandInput::Viewed {
                    version,
                    at_end: false,
                },
                self.now,
            );
        }
    }

    fn ev(&mut self, e: UiEvent) -> Vec<Effect> {
        let out = self.i.on_event(e, self.now);
        self.present(&out);
        out
    }

    fn input(&mut self, x: IslandInput) -> Vec<Effect> {
        let out = self.i.on_input(x, self.now);
        self.present(&out);
        out
    }

    fn focus(&mut self) -> Vec<Effect> {
        self.input(IslandInput::Focus {
            focused: true,
            held: Vec::new(),
        })
    }

    fn key(&mut self, key: Key) -> Vec<Effect> {
        let mut out = self.input(IslandInput::Key {
            key,
            mods: Mods::default(),
            repeat: false,
        });
        out.extend(self.input(IslandInput::KeyUp(key)));
        out
    }

    fn down(&mut self, key: Key, repeat: bool) -> Vec<Effect> {
        self.input(IslandInput::Key {
            key,
            mods: Mods::default(),
            repeat,
        })
    }

    fn type_text(&mut self, s: &str) {
        for c in s.chars() {
            self.input(IslandInput::Char { c, repeat: false });
        }
    }

    /// The text box open and focused, as a tap leaves it.
    fn typing(&mut self) {
        self.ev(UiEvent::OpenTextBox);
        self.focus();
    }

    fn view(&self) -> View {
        self.i.scene().view
    }

    fn fired(&mut self) -> Vec<Effect> {
        let out = self.i.on_wake(self.now);
        self.present(&out);
        out
    }
}

fn commands(effects: &[Effect]) -> Vec<&UiCommand> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send(c) => Some(c),
            _ => None,
        })
        .collect()
}

fn takes_focus(effects: &[Effect]) -> bool {
    effects.iter().any(|e| matches!(e, Effect::TakeFocus))
}

fn hides(effects: &[Effect]) -> bool {
    effects.iter().any(|e| matches!(e, Effect::Hide))
}

fn shown(effects: &[Effect]) -> Option<&Scene> {
    effects.iter().rev().find_map(|e| match e {
        Effect::Show(_, s) => Some(&**s),
        _ => None,
    })
}

fn card(id: u32, kind: CardKind, accepts: Reply, armed_at: Instant) -> Box<Card> {
    Box::new(Card {
        id: CardId(id),
        task: TaskId(id),
        kind,
        title: UserText("WhatsApp → Mom (college)".into()),
        body: CardBody::FullText(UserText("on my way".into())),
        accepts,
        number: None,
        armed_at,
        target_fingerprint: Fingerprint::None,
        expires: None,
    })
}

fn delete(id: u32, armed_at: Instant) -> Box<Card> {
    card(
        id,
        CardKind::Delete,
        Reply::Yes {
            verb: "delete it".into(),
            verb_hi: "delete karo".into(),
        },
        armed_at,
    )
}

fn send(id: u32, armed_at: Instant) -> Box<Card> {
    card(id, CardKind::Send, Reply::SendIt, armed_at)
}

#[test]
fn what_the_user_typed_never_reaches_debug_text() {
    let line = UiCommand::Line {
        text: "secret words".into(),
        started: Instant::now(),
        at: Instant::now(),
        to_cards: false,
    };
    assert!(!format!("{line:?}").contains("secret"));
    let shown = UiEvent::Thinking {
        transcript: "secret words".into(),
    };
    assert!(!format!("{shown:?}").contains("secret"));
}

// A reply counts only for what was on screen.

#[test]
fn nothing_counts_until_the_cards_first_frame_is_presented() {
    let mut t = T::new();
    t.no_frames = true;
    let now = t.now;
    let out = t.ev(UiEvent::Card(delete(1, now)));
    let version = shown(&out).unwrap().version;
    t.input(IslandInput::Focus {
        focused: true,
        held: Vec::new(),
    });
    // A slow first frame: the arm delay has gone by, and the card has not been seen.
    t.tick(ARM * 2);
    assert!(commands(&t.key(Key::Enter)).is_empty());
    assert!(commands(&t.input(IslandInput::Control(ControlId(16)))).is_empty());
    t.input(IslandInput::Viewed {
        version,
        at_end: false,
    });
    t.tick(ARM - Duration::from_millis(1));
    assert!(commands(&t.key(Key::Enter)).is_empty());
    t.tick(Duration::from_millis(1));
    assert!(matches!(
        commands(&t.key(Key::Enter))[..],
        [UiCommand::Press { .. }]
    ));
}

#[test]
fn a_card_shown_again_with_the_same_text_is_drawn_again() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    let out = t.ev(UiEvent::Card(send(1, now)));
    assert!(shown(&out).is_some(), "no frame, so it would never arm");
}

#[test]
fn a_frame_of_something_else_says_nothing_about_a_card_behind_it() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.tick(ARM);
    let out = t.ev(UiEvent::Listening { session: false });
    t.input(IslandInput::Viewed {
        version: shown(&out).unwrap().version,
        at_end: true,
    });
    t.tick(ARM);
    let out = t.ev(UiEvent::ListeningEnded);
    assert!(shown(&out).is_some());
    t.tick(ARM);
    let pressed = t.input(IslandInput::Control(ControlId(16)));
    assert!(
        matches!(
            commands(&pressed)[..],
            [UiCommand::Press {
                full_text_shown: false,
                ..
            }]
        ),
        "the frame at its end was the listening island's"
    );
}

#[test]
fn a_card_behind_the_listening_island_arms_again_when_it_comes_back() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM);
    t.ev(UiEvent::Listening { session: false });
    t.tick(ARM);
    t.ev(UiEvent::ListeningEnded);
    assert!(commands(&t.input(IslandInput::Control(ControlId(16)))).is_empty());
    t.tick(ARM);
    assert!(!commands(&t.input(IslandInput::Control(ControlId(16)))).is_empty());
}

#[test]
fn a_card_that_moves_up_when_another_goes_arms_again() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.ev(UiEvent::Card(delete(2, now)));
    t.tick(ARM);
    t.ev(UiEvent::CardGone(CardId(1)));
    // The click meant for the first card lands where the second just moved to.
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(commands(&press).is_empty());
    t.tick(ARM);
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(matches!(
        commands(&press)[..],
        [UiCommand::Press {
            card: CardId(2),
            ..
        }]
    ));
}

#[test]
fn a_repeating_letter_types_no_reply() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.focus();
    t.tick(ARM);
    t.input(IslandInput::Char {
        c: 's',
        repeat: true,
    });
    assert!(matches!(
        t.view(),
        View::Cards {
            reply_line: None,
            ..
        }
    ));
    t.input(IslandInput::Char {
        c: 's',
        repeat: false,
    });
    t.input(IslandInput::Char {
        c: 's',
        repeat: true,
    });
    assert!(matches!(
        t.view(),
        View::Cards { reply_line: Some(ref l), .. } if l == "s"
    ));
}

#[test]
fn a_key_that_came_up_while_focus_was_elsewhere_is_no_longer_held() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.input(IslandInput::Focus {
        focused: true,
        held: vec![Key::Enter],
    });
    t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    t.focus();
    t.tick(ARM);
    assert!(!commands(&t.key(Key::Enter)).is_empty());
}

#[test]
fn a_digit_down_when_focus_arrived_picks_nothing_until_it_comes_up() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    t.input(IslandInput::Focus {
        focused: true,
        held: vec![Key::Char('1')],
    });
    t.tick(ARM);
    let held = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert!(commands(&held).is_empty());
    t.input(IslandInput::KeyUp(Key::Char('1')));
    let picked = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert!(matches!(
        commands(&picked)[..],
        [UiCommand::Pick { n: 1, .. }]
    ));
}

// Hidden and opening.

#[test]
fn starts_hidden_with_no_wake() {
    let t = T::new();
    assert_eq!(t.view(), View::Empty);
    assert_eq!(t.i.next_wake(), None);
}

#[test]
fn a_tap_opens_the_text_box_and_takes_focus() {
    let mut t = T::new();
    let out = t.ev(UiEvent::OpenTextBox);
    assert!(takes_focus(&out));
    assert!(matches!(
        shown(&out).unwrap().view,
        View::Typing { ref text, .. } if text.is_empty()
    ));
}

#[test]
fn the_tray_opens_the_text_box_and_takes_focus() {
    let mut t = T::new();
    let out = t.input(IslandInput::Tray(TRAY_OPEN));
    assert!(takes_focus(&out));
    assert!(matches!(t.view(), View::Typing { .. }));
}

#[test]
fn the_tray_on_a_card_gives_the_card_focus_and_no_text_box() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    let out = t.input(IslandInput::Tray(TRAY_OPEN));
    assert!(takes_focus(&out));
    assert!(matches!(t.view(), View::Cards { .. }));
}

#[test]
fn quit_from_the_tray_says_so() {
    let mut t = T::new();
    let out = t.input(IslandInput::Tray(TRAY_QUIT));
    assert!(matches!(commands(&out)[..], [UiCommand::Quit]));
}

// Listening, Esc and focus.

#[test]
fn listening_never_takes_focus() {
    let mut t = T::new();
    let out = t.ev(UiEvent::Listening { session: false });
    assert!(!takes_focus(&out));
    assert!(matches!(t.view(), View::Listening { session: false, .. }));
}

#[test]
fn listening_ends_hidden_when_the_capture_is_cancelled() {
    let mut t = T::new();
    t.ev(UiEvent::Listening { session: false });
    let out = t.ev(UiEvent::ListeningEnded);
    assert!(hides(&out));
    assert_eq!(t.view(), View::Empty);
}

#[test]
fn a_capture_ending_does_not_close_the_text_box() {
    let mut t = T::new();
    t.typing();
    t.ev(UiEvent::ListeningEnded);
    assert!(matches!(t.view(), View::Typing { .. }));
}

#[test]
fn clicking_the_listening_island_opens_the_text_box() {
    let mut t = T::new();
    t.ev(UiEvent::Listening { session: false });
    let out = t.input(IslandInput::ClickBody);
    assert!(takes_focus(&out));
    assert!(matches!(t.view(), View::Typing { .. }));
    assert!(matches!(commands(&out)[..], [UiCommand::ListeningToTyping]));
}

#[test]
fn a_session_closes_the_text_box_and_gives_focus_back() {
    let mut t = T::new();
    t.typing();
    let out = t.ev(UiEvent::Listening { session: true });
    assert!(matches!(t.view(), View::Listening { session: true, .. }));
    assert!(matches!(commands(&out)[..], [UiCommand::ReleaseFocus]));
}

#[test]
fn a_session_says_the_microphone_is_on_over_whatever_shows_and_a_click_ends_it() {
    let mut t = T::new();
    let now = t.now;
    let live = |t: &T| t.i.scene().live.map(|c| c.label);
    t.ev(UiEvent::Listening { session: true });
    let on = live(&t).expect("the line");
    t.ev(UiEvent::Card(send(1, now)));
    assert!(matches!(t.view(), View::Cards { .. }));
    assert_eq!(live(&t).as_ref(), Some(&on));
    let out = t.input(IslandInput::Control(CONTROL_LIVE));
    assert!(matches!(commands(&out)[..], [UiCommand::EndSession]));
    t.ev(UiEvent::ListeningEnded);
    assert_eq!(live(&t), None);
    assert!(matches!(t.view(), View::Cards { .. }));
}

#[test]
fn a_session_shows_what_it_heard_for_a_moment() {
    let mut t = T::new();
    t.ev(UiEvent::Listening { session: true });
    let live = |t: &T| t.i.scene().live.unwrap().label;
    let on = live(&t);
    let said = "a very long sentence that somebody in a video is saying to somebody else";
    for ignored in [false, true] {
        t.ev(UiEvent::Heard {
            said: said.into(),
            ignored,
        });
        let line = live(&t);
        assert!(line.contains("a very long") && line.contains('…'), "{line}");
        assert_eq!(line.starts_with("Not for me"), ignored);
        assert!(t.i.next_wake().is_some());
        t.tick(HEARD_SHOWS);
        t.fired();
        assert_eq!(live(&t), on);
    }
    assert!(matches!(t.view(), View::Listening { session: true, .. }));
}

// Typing.

#[test]
fn typing_edits_the_field() {
    let mut t = T::new();
    t.typing();
    t.type_text("opem");
    t.key(Key::Backspace);
    t.type_text("n notepad");
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "open notepad"));
}

#[test]
fn the_caret_moves_and_inserts_where_it_is() {
    let mut t = T::new();
    t.typing();
    t.type_text("ac");
    t.key(Key::Left);
    t.type_text("b");
    t.key(Key::Delete);
    t.key(Key::Home);
    t.type_text("x");
    t.key(Key::End);
    t.type_text("é");
    t.key(Key::Left);
    t.key(Key::Right);
    let View::Typing { text, caret, .. } = t.view() else {
        panic!("typing");
    };
    assert_eq!(text, "xabé");
    assert_eq!(caret, text.len());
}

#[test]
fn enter_routes_the_line_with_when_it_started() {
    let mut t = T::new();
    t.typing();
    t.tick(Duration::from_millis(500));
    let first_key = t.now;
    t.type_text("mirror");
    t.tick(Duration::from_millis(500));
    let out = t.down(Key::Enter, false);
    let [
        UiCommand::Line {
            text,
            started,
            at,
            to_cards,
        },
    ] = commands(&out)[..]
    else {
        panic!("one line");
    };
    assert_eq!(text, "mirror");
    assert_eq!(*started, first_key);
    assert_eq!(*at, t.now);
    assert!(!to_cards);
    assert!(matches!(t.view(), View::Thinking { ref transcript } if transcript == "mirror"));
}

#[test]
fn enter_on_an_empty_line_does_nothing() {
    let mut t = T::new();
    t.typing();
    t.type_text("   ");
    let out = t.key(Key::Enter);
    assert!(commands(&out).is_empty());
    assert!(matches!(t.view(), View::Typing { .. }));
}

#[test]
fn up_recalls_the_last_command() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    t.key(Key::Enter);
    t.ev(UiEvent::Hide);
    t.typing();
    t.key(Key::Up);
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "mirror"));
}

#[test]
fn ctrl_z_undoes_the_field() {
    let mut t = T::new();
    t.typing();
    t.type_text("ab");
    t.input(IslandInput::Key {
        key: Key::Char('z'),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
        repeat: false,
    });
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "a"));
}

#[test]
fn esc_closes_the_text_box_on_key_up() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    let out = t.down(Key::Escape, false);
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::TextBoxClosed { esc: true }]
    ));
    assert!(!hides(&out), "focus stays until the key comes up");
    let out = t.input(IslandInput::KeyUp(Key::Escape));
    assert!(matches!(commands(&out)[..], [UiCommand::ReleaseFocus]));
    assert!(hides(&out));
}

#[test]
fn losing_focus_closes_the_text_box() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    let out = t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::TextBoxClosed { esc: false }]
    ));
    assert!(hides(&out));
}

#[test]
fn focus_goes_back_only_when_enter_comes_up_so_a_held_enter_never_reaches_the_target() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    let out = t.down(Key::Enter, false);
    assert!(
        !commands(&out)
            .iter()
            .any(|c| matches!(c, UiCommand::ReleaseFocus))
    );
    let out = t.down(Key::Enter, true);
    assert!(commands(&out).is_empty());
    let out = t.input(IslandInput::KeyUp(Key::Enter));
    assert!(matches!(commands(&out)[..], [UiCommand::ReleaseFocus]));
}

#[test]
fn an_accessibility_client_can_fill_the_field_and_send_it() {
    let mut t = T::new();
    t.ev(UiEvent::OpenTextBox);
    t.input(IslandInput::SetText("open notepad".into()));
    let View::Typing { send, .. } = t.view() else {
        panic!("typing");
    };
    let out = t.input(IslandInput::Control(send.id));
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Line { text, .. }] if text == "open notepad"
    ));
}

// Keys never leak into a card.

#[test]
fn keys_do_nothing_without_focus() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM * 2);
    assert!(commands(&t.key(Key::Enter)).is_empty());
    assert!(commands(&t.key(Key::Escape)).is_empty());
    let out = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert!(commands(&out).is_empty());
}

#[test]
fn a_card_never_takes_focus_when_it_appears() {
    let mut t = T::new();
    let now = t.now;
    let out = t.ev(UiEvent::Card(delete(1, now)));
    assert!(!takes_focus(&out));
    assert!(shown(&out).is_some());
}

#[test]
fn a_card_waits_behind_the_text_box_and_typed_keys_stay_in_the_field() {
    let mut t = T::new();
    t.typing();
    t.type_text("yes");
    let now = t.now;
    let out = t.ev(UiEvent::Card(delete(1, now)));
    assert!(shown(&out).is_none(), "the view did not change");
    t.tick(ARM * 2);
    t.type_text(" 1");
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "yes 1"));
}

#[test]
fn enter_with_a_card_waiting_routes_the_line_and_is_no_reply() {
    let mut t = T::new();
    t.typing();
    t.type_text("yes");
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM * 2);
    let out = t.down(Key::Enter, false);
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Line {
            to_cards: false,
            ..
        }]
    ));
    assert!(matches!(t.view(), View::Cards { .. }), "the card shows now");
    // The Enter that sent the line, still repeating, does not confirm the card.
    t.tick(ARM * 2);
    assert!(commands(&t.down(Key::Enter, true)).is_empty());
}

#[test]
fn a_card_that_waited_counts_its_arm_delay_from_when_it_first_showed() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    let long_ago = t.now;
    t.ev(UiEvent::Card(delete(1, long_ago)));
    t.tick(ARM * 10);
    t.key(Key::Enter);
    t.tick(ARM / 2);
    assert!(commands(&t.key(Key::Enter)).is_empty());
    t.tick(ARM);
    assert!(matches!(
        commands(&t.key(Key::Enter))[..],
        [UiCommand::Press { .. }]
    ));
}

// Cards: arm delay, held keys, focus.

#[test]
fn a_tap_on_a_card_gives_it_focus() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    assert!(takes_focus(&t.ev(UiEvent::FocusIsland)));
}

#[test]
fn a_click_into_a_card_gives_it_focus() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    assert!(takes_focus(&t.input(IslandInput::ClickBody)));
}

#[test]
fn enter_before_the_arm_delay_is_ignored() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    t.tick(ARM - Duration::from_millis(1));
    assert!(commands(&t.key(Key::Enter)).is_empty());
    t.tick(Duration::from_millis(1));
    let out = t.key(Key::Enter);
    let [
        UiCommand::Press {
            card,
            at,
            held_when_shown,
            ..
        },
    ] = commands(&out)[..]
    else {
        panic!("one press");
    };
    assert_eq!(*card, CardId(1));
    assert_eq!(*at, t.now);
    assert!(!held_when_shown);
}

#[test]
fn the_arm_delay_counts_from_the_cards_own_time_when_that_is_later() {
    let mut t = T::new();
    let later = t.now + ARM;
    t.ev(UiEvent::Card(delete(1, later)));
    t.focus();
    t.tick(ARM + ARM / 2);
    assert!(commands(&t.key(Key::Enter)).is_empty());
}

#[test]
fn a_card_shown_again_arms_again() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    t.tick(ARM * 2);
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    assert!(commands(&t.key(Key::Enter)).is_empty());
}

#[test]
fn an_enter_already_down_when_the_card_appeared_is_ignored_until_released() {
    let mut t = T::new();
    t.typing();
    t.type_text("mirror");
    t.down(Key::Enter, false);
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM * 2);
    assert!(commands(&t.down(Key::Enter, true)).is_empty());
    assert!(commands(&t.down(Key::Enter, false)).is_empty());
    t.input(IslandInput::KeyUp(Key::Enter));
    assert!(matches!(
        commands(&t.down(Key::Enter, false))[..],
        [UiCommand::Press { .. }]
    ));
}

#[test]
fn an_auto_repeating_enter_is_ignored() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    t.tick(ARM * 2);
    assert!(commands(&t.down(Key::Enter, true)).is_empty());
}

#[test]
fn an_enter_held_when_focus_arrives_is_ignored_until_released() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM * 2);
    t.input(IslandInput::Focus {
        focused: true,
        held: vec![Key::Enter],
    });
    assert!(commands(&t.down(Key::Enter, false)).is_empty());
    t.input(IslandInput::KeyUp(Key::Enter));
    assert_eq!(commands(&t.down(Key::Enter, false)).len(), 1);
}

#[test]
fn enter_with_ctrl_or_alt_held_does_not_answer() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    t.tick(ARM * 2);
    let out = t.input(IslandInput::Key {
        key: Key::Enter,
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
        repeat: false,
    });
    assert!(commands(&out).is_empty());
}

#[test]
fn esc_on_a_card_dismisses_it_only_once_armed() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    assert!(commands(&t.key(Key::Escape)).is_empty());
    t.tick(ARM);
    assert!(matches!(
        commands(&t.key(Key::Escape))[..],
        [UiCommand::Dismiss {
            card: CardId(1),
            ..
        }]
    ));
}

#[test]
fn a_click_on_the_primary_button_presses_without_focus_once_armed() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let primary = cards[0].buttons.iter().find(|b| b.primary).unwrap().id;
    assert!(commands(&t.input(IslandInput::Control(primary))).is_empty());
    t.tick(ARM);
    assert!(matches!(
        commands(&t.input(IslandInput::Control(primary)))[..],
        [UiCommand::Press {
            held_when_shown: false,
            ..
        }]
    ));
}

#[test]
fn a_click_on_cancel_dismisses() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let cancel = cards[0].buttons.iter().find(|b| !b.primary).unwrap().id;
    t.tick(ARM);
    assert!(matches!(
        commands(&t.input(IslandInput::Control(cancel)))[..],
        [UiCommand::Dismiss { .. }]
    ));
}

#[test]
fn the_button_carries_the_reply_the_card_needs() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let primary = cards[0].buttons.iter().find(|b| b.primary).unwrap();
    assert_eq!(primary.label, "Send it");
    t.ev(UiEvent::CardGone(CardId(1)));
    t.ev(UiEvent::Card(delete(2, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let primary = cards[0].buttons.iter().find(|b| b.primary).unwrap();
    assert_eq!(primary.label, "Delete it");
}

// The send gate's full-text rule.

#[test]
fn enter_on_a_send_card_says_whether_the_full_text_has_shown() {
    let mut t = T::new();
    let now = t.now;
    let out = t.ev(UiEvent::Card(send(1, now)));
    let version = shown(&out).unwrap().version;
    t.focus();
    t.tick(ARM);
    let out = t.key(Key::Enter);
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Press {
            full_text_shown: false,
            ..
        }]
    ));
    t.input(IslandInput::Viewed {
        version,
        at_end: false,
    });
    let out = t.key(Key::Enter);
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Press {
            full_text_shown: false,
            ..
        }]
    ));
    t.input(IslandInput::Viewed {
        version,
        at_end: true,
    });
    let out = t.key(Key::Enter);
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Press {
            full_text_shown: true,
            ..
        }]
    ));
}

#[test]
fn a_report_about_an_older_frame_does_not_count_as_the_full_text_shown() {
    let mut t = T::new();
    let now = t.now;
    let out = t.ev(UiEvent::Card(send(1, now)));
    let old = shown(&out).unwrap().version;
    t.ev(UiEvent::CardGone(CardId(1)));
    let now = t.now;
    t.ev(UiEvent::Card(send(2, now)));
    t.input(IslandInput::Viewed {
        version: old,
        at_end: true,
    });
    t.focus();
    t.tick(ARM);
    assert!(matches!(
        commands(&t.key(Key::Enter))[..],
        [UiCommand::Press {
            full_text_shown: false,
            ..
        }]
    ));
}

// A reply typed on a focused card.

#[test]
fn letters_on_a_focused_card_become_a_typed_reply_measured_from_the_first_key() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.focus();
    t.tick(ARM);
    let first = t.now;
    t.type_text("send it");
    t.tick(Duration::from_millis(400));
    let out = t.key(Key::Enter);
    let [
        UiCommand::Line {
            text,
            started,
            to_cards,
            ..
        },
    ] = commands(&out)[..]
    else {
        panic!("one line");
    };
    assert_eq!(text, "send it");
    assert_eq!(*started, first);
    assert!(to_cards);
}

#[test]
fn esc_clears_a_typed_reply_before_it_cancels_anything() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.focus();
    t.tick(ARM);
    t.type_text("send");
    assert!(commands(&t.key(Key::Escape)).is_empty());
    assert!(matches!(
        t.view(),
        View::Cards {
            reply_line: None,
            ..
        }
    ));
}

#[test]
fn the_card_stays_when_a_typed_reply_is_sent() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.focus();
    t.tick(ARM);
    t.type_text("yes");
    t.key(Key::Enter);
    assert!(matches!(
        t.view(),
        View::Cards {
            reply_line: None,
            ..
        }
    ));
}

// Questions and numbers.

fn question(id: u32, armed_at: Instant) -> Box<Card> {
    let mut c = card(id, CardKind::Question, Reply::Number(1..=2), armed_at);
    c.body = CardBody::Options(vec![UserText("One".into()), UserText("Two".into())]);
    c
}

#[test]
fn a_question_lists_its_options_and_chat_about_this_last() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let labels: Vec<&str> = cards[0].options.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(labels, ["One", "Two", "Chat about this"]);
}

#[test]
fn a_digit_on_a_question_picks_once_armed() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    t.focus();
    let digit = |c| IslandInput::Char { c, repeat: false };
    assert!(commands(&t.input(digit('2'))).is_empty());
    t.tick(ARM);
    assert!(matches!(
        commands(&t.input(digit('2')))[..],
        [UiCommand::Pick { n: 2, .. }]
    ));
}

#[test]
fn a_held_digit_does_not_pick() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    t.focus();
    t.tick(ARM);
    let out = t.input(IslandInput::Char {
        c: '2',
        repeat: true,
    });
    assert!(commands(&out).is_empty());
}

#[test]
fn clicking_an_option_picks_it() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let id = cards[0].options[1].id;
    t.tick(ARM);
    assert!(matches!(
        commands(&t.input(IslandInput::Control(id)))[..],
        [UiCommand::Pick { n: 2, .. }]
    ));
}

#[test]
fn chat_about_this_opens_a_line_to_type_the_answer_in() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let chat = cards[0].options[2].id;
    t.tick(ARM);
    let out = t.input(IslandInput::Control(chat));
    assert!(commands(&out).is_empty());
    assert!(out.iter().any(|e| matches!(e, Effect::TakeFocus)));
    let hint =
        |v: View| matches!(v, View::Cards { note: Some(n), .. } if n == "Type or say your answer");
    assert!(hint(t.view()));
    t.focus();
    for c in ['2', 'n', 'd'] {
        assert!(commands(&t.input(IslandInput::Char { c, repeat: false })).is_empty());
    }
    let sent = t.key(Key::Enter);
    let [UiCommand::Line { text, to_cards, .. }] = &commands(&sent)[..] else {
        panic!("{sent:?}");
    };
    assert_eq!((text.as_str(), *to_cards), ("2nd", true));
}

#[test]
fn the_number_of_chat_about_this_opens_the_line_too() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(question(1, now)));
    t.focus();
    t.tick(ARM);
    for (c, typed) in [('3', ""), ('3', "3")] {
        let out = t.input(IslandInput::Char { c, repeat: false });
        assert!(commands(&out).is_empty());
        let View::Cards { reply_line, .. } = t.view() else {
            panic!("cards");
        };
        assert_eq!(reply_line.as_deref(), Some(typed));
    }
}

#[test]
fn a_question_with_no_options_takes_words_and_says_so() {
    let mut t = T::new();
    let now = t.now;
    let mut c = card(1, CardKind::Question, Reply::Words(0), now);
    c.body = CardBody::Options(Vec::new());
    t.ev(UiEvent::Card(c));
    let View::Cards { cards, note, .. } = t.view() else {
        panic!("cards");
    };
    assert!(cards[0].question && cards[0].options.is_empty());
    assert_eq!(note.as_deref(), Some("Type or say your answer"));
    t.focus();
    t.tick(ARM);
    // No option has that number, so it begins the answer.
    for c in ['5', 'p', 'm'] {
        assert!(commands(&t.input(IslandInput::Char { c, repeat: false })).is_empty());
    }
    let View::Cards {
        note, reply_line, ..
    } = t.view()
    else {
        panic!("cards");
    };
    assert_eq!((note, reply_line.as_deref()), (None, Some("5pm")));
}

#[test]
fn two_cards_show_their_numbers_and_enter_answers_neither() {
    let mut t = T::new();
    let now = t.now;
    let mut a = delete(1, now);
    a.number = Some(1);
    let mut b = send(2, now);
    b.number = Some(2);
    t.ev(UiEvent::Card(a));
    t.ev(UiEvent::Card(b));
    t.focus();
    t.tick(ARM);
    let View::Cards { header, cards, .. } = t.view() else {
        panic!("cards");
    };
    assert_eq!(header.as_deref(), Some("2 waiting · say the number"));
    assert_eq!(cards[1].number, Some(2));
    assert!(commands(&t.key(Key::Enter)).is_empty());
    assert!(commands(&t.key(Key::Escape)).is_empty());
}

#[test]
fn a_digit_presses_the_card_with_that_number() {
    let mut t = T::new();
    let now = t.now;
    let mut a = delete(1, now);
    a.number = Some(1);
    let mut b = delete(2, now);
    b.number = Some(2);
    t.ev(UiEvent::Card(a));
    t.ev(UiEvent::Card(b));
    t.focus();
    t.tick(ARM);
    let out = t.input(IslandInput::Char {
        c: '2',
        repeat: false,
    });
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Press {
            card: CardId(2),
            ..
        }]
    ));
}

#[test]
fn a_digit_held_when_the_numbered_card_appeared_does_not_press_it() {
    let mut t = T::new();
    let now = t.now;
    t.focus();
    t.down(Key::Char('1'), false);
    let mut a = delete(1, now);
    a.number = Some(1);
    t.ev(UiEvent::Card(a));
    t.tick(ARM);
    let out = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert!(commands(&out).is_empty());
    t.input(IslandInput::KeyUp(Key::Char('1')));
    let out = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert_eq!(commands(&out).len(), 1);
}

#[test]
fn a_card_gone_leaves_the_rest_and_the_island_hides_after_the_last() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.ev(UiEvent::Card(delete(2, now)));
    t.ev(UiEvent::CardGone(CardId(1)));
    assert!(matches!(t.view(), View::Cards { ref cards, .. } if cards.len() == 1));
    let out = t.ev(UiEvent::CardGone(CardId(2)));
    assert!(hides(&out));
}

#[test]
fn a_note_shows_under_the_card_until_the_cards_change() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(send(1, now)));
    t.ev(UiEvent::Note("This card needs \"send it\".".into()));
    assert!(matches!(t.view(), View::Cards { note: Some(_), .. }));
    t.ev(UiEvent::Card(delete(2, now)));
    assert!(matches!(t.view(), View::Cards { note: None, .. }));
}

// Focus goes back.

#[test]
fn answering_the_last_card_gives_focus_back_after_the_key_comes_up() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.focus();
    t.tick(ARM);
    t.down(Key::Enter, false);
    let out = t.ev(UiEvent::CardGone(CardId(1)));
    assert!(
        !commands(&out)
            .iter()
            .any(|c| matches!(c, UiCommand::ReleaseFocus))
    );
    let out = t.input(IslandInput::KeyUp(Key::Enter));
    assert!(matches!(commands(&out)[..], [UiCommand::ReleaseFocus]));
}

#[test]
fn focus_is_given_back_once() {
    let mut t = T::new();
    t.typing();
    t.type_text("a");
    let mut out = t.key(Key::Enter);
    out.extend(t.ev(UiEvent::Hide));
    let n = commands(&out)
        .iter()
        .filter(|c| matches!(c, UiCommand::ReleaseFocus))
        .count();
    assert_eq!(n, 1);
}

#[test]
fn losing_focus_with_a_key_down_forgets_the_key() {
    let mut t = T::new();
    t.typing();
    t.type_text("a");
    t.down(Key::Enter, false);
    let out = t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    assert!(
        !commands(&out)
            .iter()
            .any(|c| matches!(c, UiCommand::ReleaseFocus))
    );
    t.ev(UiEvent::Hide);
    t.typing();
    t.type_text("b");
    assert!(matches!(
        commands(&t.down(Key::Enter, false))[..],
        [UiCommand::Line { .. }]
    ));
}

// Thinking, progress, done and error.

#[test]
fn esc_on_a_focused_thinking_island_cancels() {
    let mut t = T::new();
    t.ev(UiEvent::Thinking {
        transcript: "x".into(),
    });
    assert!(takes_focus(&t.input(IslandInput::ClickBody)));
    t.focus();
    assert!(matches!(t.view(), View::Thinking { .. }));
    assert!(matches!(
        commands(&t.down(Key::Escape, false))[..],
        [UiCommand::CancelThinking]
    ));
}

fn progress(t: &mut T, task: u32) -> Vec<Effect> {
    t.ev(UiEvent::Progress {
        task: TaskId(task),
        title: "Open an app".into(),
        steps: vec!["Open an app".into(), "Check".into()],
    })
}

#[test]
fn progress_ticks_each_verified_step_and_never_takes_focus() {
    let mut t = T::new();
    let out = progress(&mut t, 1);
    assert!(!takes_focus(&out));
    t.ev(UiEvent::StepDone {
        task: TaskId(1),
        line: 0,
    });
    let View::Progress { steps, .. } = t.view() else {
        panic!("progress");
    };
    assert_eq!(steps[0].state, StepState::Done);
    assert_eq!(steps[1].state, StepState::Running);
}

#[test]
fn progress_has_a_stop_button() {
    let mut t = T::new();
    progress(&mut t, 1);
    let stop = running(&t).2.remove(0);
    assert!(matches!(
        commands(&t.input(IslandInput::Control(stop.id)))[..],
        [UiCommand::Stop]
    ));
}

fn done(t: &mut T, undo: bool) -> Vec<Effect> {
    t.ev(UiEvent::Done {
        task: TaskId(1),
        line: "Done".into(),
        undo,
    })
}

#[test]
fn done_hides_after_three_seconds() {
    let mut t = T::new();
    progress(&mut t, 1);
    let out = done(&mut t, false);
    assert!(!takes_focus(&out));
    assert_eq!(t.i.next_wake(), Some(t.now + DONE_HIDE));
    t.tick(DONE_HIDE - Duration::from_millis(1));
    assert!(!hides(&t.fired()));
    t.tick(Duration::from_millis(1));
    assert!(hides(&t.fired()));
    assert_eq!(t.i.next_wake(), None);
}

#[test]
fn done_stays_longer_while_the_pointer_is_over_it_but_not_for_good() {
    let mut t = T::new();
    progress(&mut t, 1);
    done(&mut t, false);
    t.input(IslandInput::Pointer(true));
    assert_eq!(t.i.next_wake(), Some(t.now + DONE_HIDE + HOVER_HOLD));
    t.tick(DONE_HIDE * 2);
    assert!(!hides(&t.fired()));
    t.input(IslandInput::Pointer(false));
    assert_eq!(t.i.next_wake(), Some(t.now + DONE_HIDE));
    t.input(IslandInput::Pointer(true));
    t.tick(DONE_HIDE + HOVER_HOLD);
    assert!(hides(&t.fired()));
}

#[test]
fn an_answer_goes_in_its_time_after_a_card_that_hid_under_the_pointer() {
    let mut t = T::new();
    done(&mut t, false);
    t.input(IslandInput::Pointer(true));
    t.tick(DONE_HIDE + HOVER_HOLD);
    assert!(hides(&t.fired()));
    // Nothing says that the pointer left.
    let line = "word ".repeat(40);
    t.ev(UiEvent::Done {
        task: TaskId(2),
        line: line.clone(),
        undo: false,
    });
    assert_eq!(t.i.next_wake(), Some(t.now + done_hide(&line)));
    t.tick(done_hide(&line));
    assert!(hides(&t.fired()));
}

#[test]
fn a_click_closes_an_answer() {
    let mut t = T::new();
    done(&mut t, false);
    let out = t.input(IslandInput::ClickBody);
    assert!(hides(&out) && !takes_focus(&out));
}

#[test]
fn undo_on_done_sends_the_task() {
    let mut t = T::new();
    progress(&mut t, 1);
    done(&mut t, true);
    let View::Done {
        undo: Some(undo), ..
    } = t.view()
    else {
        panic!("undo");
    };
    assert!(matches!(
        commands(&t.input(IslandInput::Control(undo.id)))[..],
        [UiCommand::Undo(TaskId(1))]
    ));
}

#[test]
fn undo_goes_when_its_window_ends() {
    let mut t = T::new();
    progress(&mut t, 1);
    done(&mut t, true);
    t.input(IslandInput::Pointer(true));
    assert_eq!(t.i.next_wake(), Some(t.now + UNDO_WINDOW));
    t.tick(UNDO_WINDOW);
    t.fired();
    assert!(matches!(t.view(), View::Done { undo: None, .. }));
}

/// Two tasks with two steps each, the second on top.
fn two_tasks() -> T {
    let mut t = T::new();
    for n in [1, 2] {
        t.ev(UiEvent::Progress {
            task: TaskId(n),
            title: format!("Task {n}"),
            steps: vec!["One".into(), "Two".into()],
        });
    }
    t
}

fn running(t: &T) -> (String, Vec<TaskView>, Vec<Control>) {
    let View::Progress {
        title,
        others,
        stops,
        ..
    } = t.view()
    else {
        panic!("{:?}", t.view());
    };
    (title, others, stops)
}

#[test]
fn a_task_that_still_runs_comes_back_after_whatever_took_its_place() {
    let mut t = two_tasks();
    t.ev(UiEvent::Ended(TaskId(1)));
    t.ev(UiEvent::Done {
        task: TaskId(1),
        line: "One is done".into(),
        undo: false,
    });
    assert!(matches!(t.view(), View::Done { .. }));
    t.tick(DONE_HIDE);
    assert!(!hides(&t.fired()));
    assert_eq!(running(&t).0, "Task 2");
    assert!(running(&t).1.is_empty());
    t.ev(UiEvent::Thinking {
        transcript: "mute".into(),
    });
    t.ev(UiEvent::Error { line: "No".into() });
    t.tick(ERROR_HIDE);
    t.fired();
    assert_eq!(running(&t).0, "Task 2");
    // It goes with its own end, and with nothing to say about it.
    t.ev(UiEvent::Ended(TaskId(2)));
    assert!(hides(&t.ev(UiEvent::Hide)));
}

#[test]
fn the_other_tasks_are_listed_with_where_they_stand() {
    let mut t = two_tasks();
    assert_eq!(t.i.scene().hint, "step 1 of 2 · +1 more");
    t.ev(UiEvent::StepDone {
        task: TaskId(1),
        line: 0,
    });
    let (title, others, _) = running(&t);
    assert_eq!(
        (title.as_str(), others[0].title.as_str()),
        ("Task 2", "Task 1")
    );
    assert_eq!(others[0].note, "step 2 of 2");
    let out = t.ev(UiEvent::Waiting {
        task: TaskId(1),
        why: Some(strings::WAITING_TYPING),
    });
    assert!(shown(&out).is_some());
    assert_eq!(running(&t).1[0].note, "waiting: you're typing");
}

#[test]
fn each_task_has_its_own_stop_and_a_late_click_never_stops_another() {
    let mut t = two_tasks();
    let (_, others, stops) = running(&t);
    let labels: Vec<_> = stops.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["Stop this", "Stop all"]);
    let stopped = |t: &mut T, id| match commands(&t.input(IslandInput::Control(id)))[..] {
        [UiCommand::StopTask(task)] => Some(task.0),
        _ => None,
    };
    assert_eq!(stopped(&mut t, others[0].stop.id), Some(1));
    assert_eq!(stopped(&mut t, stops[0].id), Some(2));
    let out = t.input(IslandInput::Control(stops[1].id));
    assert!(matches!(commands(&out)[..], [UiCommand::Stop]));
    t.ev(UiEvent::Ended(TaskId(1)));
    assert_eq!(stopped(&mut t, others[0].stop.id), None);
    assert_eq!(running(&t).2.len(), 1);
    t.ev(UiEvent::Progress {
        task: TaskId(3),
        title: "Task 3".into(),
        steps: vec!["One".into()],
    });
    t.ev(UiEvent::Stopped);
    t.tick(DONE_HIDE);
    assert!(hides(&t.fired()), "a stop leaves none to come back");
}

#[test]
fn error_hides_after_eight_seconds() {
    let mut t = T::new();
    let out = t.ev(UiEvent::Error {
        line: "That window runs as admin.".into(),
    });
    assert!(!takes_focus(&out));
    assert_eq!(t.i.next_wake(), Some(t.now + ERROR_HIDE));
    t.tick(ERROR_HIDE);
    assert!(hides(&t.fired()));
}

#[test]
fn a_stop_turns_a_card_or_progress_into_stopped_and_anything_else_into_hidden() {
    let mut t = T::new();
    progress(&mut t, 1);
    t.ev(UiEvent::Stopped);
    assert!(matches!(t.view(), View::Done { ref line, .. } if line == "Stopped"));

    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.ev(UiEvent::Stopped);
    assert!(matches!(t.view(), View::Done { ref line, .. } if line == "Stopped"));

    let mut t = T::new();
    t.ev(UiEvent::Listening { session: false });
    let out = t.ev(UiEvent::Stopped);
    assert!(hides(&out));
}

#[test]
fn a_new_command_replaces_done() {
    let mut t = T::new();
    progress(&mut t, 1);
    done(&mut t, false);
    t.typing();
    assert!(matches!(t.view(), View::Typing { .. }));
    assert_eq!(t.i.next_wake(), None);
    t.key(Key::Escape);
    assert_eq!(t.view(), View::Empty);
}

#[test]
fn the_anchor_is_read_when_the_island_opens_and_kept_while_it_shows() {
    let mut t = T::new();
    t.ev(UiEvent::Anchor(Anchor::MonitorOf(WindowId(7))));
    let out = t.ev(UiEvent::Thinking {
        transcript: "x".into(),
    });
    assert!(matches!(
        out[0],
        Effect::Show(Anchor::MonitorOf(WindowId(7)), _)
    ));
    t.ev(UiEvent::Anchor(Anchor::MonitorOf(WindowId(8))));
    let out = t.ev(UiEvent::Thinking {
        transcript: "y".into(),
    });
    assert!(matches!(
        out[0],
        Effect::Show(Anchor::MonitorOf(WindowId(7)), _)
    ));
    t.ev(UiEvent::Hide);
    let out = t.ev(UiEvent::Listening { session: false });
    assert!(matches!(
        out[0],
        Effect::Show(Anchor::MonitorOf(WindowId(8)), _)
    ));
}

#[test]
fn an_unchanged_view_is_not_shown_again() {
    let mut t = T::new();
    t.ev(UiEvent::Thinking {
        transcript: "x".into(),
    });
    let out = t.ev(UiEvent::Thinking {
        transcript: "x".into(),
    });
    assert!(shown(&out).is_none());
}

#[test]
fn every_change_gets_a_new_version() {
    let mut t = T::new();
    let a = shown(&t.ev(UiEvent::OpenTextBox)).unwrap().version;
    let b = shown(&t.input(IslandInput::SetText("x".into())))
        .unwrap()
        .version;
    assert!(b > a);
}

// Properties over any sequence of events.

#[derive(Clone, Debug)]
enum Step {
    Wait(u64),
    Event(u8),
    Key(u8, bool),
    Char(char, bool),
    Up(u8),
    Control(u32),
    Click,
    Focus(bool),
}

fn key_of(i: u8) -> Key {
    [
        Key::Enter,
        Key::Escape,
        Key::Backspace,
        Key::Left,
        Key::Up,
        Key::Delete,
        Key::Space,
        Key::Tab,
    ][usize::from(i) % 8]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0u64..400).prop_map(Step::Wait),
        (0u8..8).prop_map(Step::Event),
        (any::<u8>(), any::<bool>()).prop_map(|(k, r)| Step::Key(k, r)),
        (
            prop_oneof![Just('a'), Just('1'), Just('é'), Just(' ')],
            any::<bool>()
        )
            .prop_map(|(c, r)| Step::Char(c, r)),
        any::<u8>().prop_map(Step::Up),
        (0u32..12).prop_map(Step::Control),
        Just(Step::Click),
        any::<bool>().prop_map(Step::Focus),
    ]
}

/// Runs one step; the card ids count up so every card is new. Returns what the island did.
fn apply(t: &mut T, s: &Step, next_card: &mut u32) -> Vec<Effect> {
    match s {
        Step::Wait(ms) => {
            t.tick(Duration::from_millis(*ms));
            t.fired()
        }
        Step::Event(0) => {
            *next_card += 1;
            let now = t.now;
            t.ev(UiEvent::Card(delete(*next_card, now)))
        }
        Step::Event(1) => {
            *next_card += 1;
            let now = t.now;
            t.ev(UiEvent::Card(send(*next_card, now)))
        }
        Step::Event(2) => t.ev(UiEvent::CardGone(CardId(*next_card))),
        Step::Event(3) => progress(t, 1),
        Step::Event(4) => done(t, true),
        Step::Event(5) => t.ev(UiEvent::Hide),
        Step::Event(6) => t.ev(UiEvent::Stopped),
        Step::Event(_) => t.ev(UiEvent::Error { line: "no".into() }),
        Step::Key(k, r) => t.down(key_of(*k), *r),
        Step::Char(c, r) => t.input(IslandInput::Char { c: *c, repeat: *r }),
        Step::Up(k) => t.input(IslandInput::KeyUp(key_of(*k))),
        Step::Control(id) => t.input(IslandInput::Control(ControlId(*id))),
        Step::Click => t.input(IslandInput::ClickBody),
        Step::Focus(on) => t.input(IslandInput::Focus {
            focused: *on,
            held: Vec::new(),
        }),
    }
}

proptest! {
    /// While the text box is open, no key or character ever answers a card, whatever arrives.
    #[test]
    fn typing_never_answers_a_card(steps in prop::collection::vec(step(), 0..60)) {
        let mut t = T::new();
        t.typing();
        let mut next = 0;
        for s in steps.iter().filter(|s| matches!(
            s,
            Step::Wait(_) | Step::Char(..) | Step::Event(0 | 1)
        )) {
            let out = apply(&mut t, s, &mut next);
            let typing = matches!(t.view(), View::Typing { .. });
            prop_assert!(typing);
            prop_assert!(commands(&out).is_empty());
        }
    }

    /// Without focus, no key or character does anything at all.
    #[test]
    fn keys_without_focus_send_nothing(steps in prop::collection::vec(step(), 0..60)) {
        let mut t = T::new();
        let mut next = 0;
        for s in steps.iter().filter(|s| matches!(
            s,
            Step::Wait(_) | Step::Key(..) | Step::Char(..) | Step::Up(_) | Step::Event(0 | 1)
        )) {
            let out = apply(&mut t, s, &mut next);
            prop_assert!(commands(&out).is_empty());
        }
    }

    /// No press or dismissal of a card ever comes before its arm delay or from a key held when it
    /// appeared, in any sequence.
    #[test]
    fn no_answer_before_the_arm_delay(steps in prop::collection::vec(step(), 0..80)) {
        let mut t = T::new();
        let mut next = 0;
        let mut shown_at: Vec<(CardId, Instant)> = Vec::new();
        for s in &steps {
            let out = apply(&mut t, s, &mut next);
            if let View::Cards { .. } = t.view() {
                for id in t.i.shown_cards() {
                    if !shown_at.iter().any(|(c, _)| *c == id) {
                        shown_at.push((id, t.now));
                    }
                }
            }
            for c in commands(&out) {
                let (card, at, held) = match c {
                    UiCommand::Press { card, at, held_when_shown, .. } => (*card, *at, *held_when_shown),
                    UiCommand::Dismiss { card, at } => (*card, *at, false),
                    _ => continue,
                };
                prop_assert!(!held);
                let seen = shown_at.iter().find(|(c, _)| *c == card).map(|(_, t)| *t);
                prop_assert!(seen.is_some_and(|s| at >= s + ARM));
            }
        }
    }

    /// Only a tap, a click or the tray asks for focus: no event the coordinator sends on its own.
    #[test]
    fn focus_is_never_asked_for_by_a_background_event(steps in prop::collection::vec(step(), 0..80)) {
        let mut t = T::new();
        let mut next = 0;
        for s in steps.iter().filter(|s| matches!(s, Step::Event(_) | Step::Wait(_))) {
            let out = apply(&mut t, s, &mut next);
            prop_assert!(!takes_focus(&out));
        }
    }

    /// The caret is always on a character boundary, whatever is typed.
    #[test]
    fn the_caret_stays_on_a_boundary(steps in prop::collection::vec(step(), 0..80)) {
        let mut t = T::new();
        t.typing();
        let mut next = 0;
        for s in steps.iter().filter(|s| matches!(s, Step::Char(..) | Step::Key(..))) {
            apply(&mut t, s, &mut next);
            t.input(IslandInput::KeyUp(Key::Enter));
            if let View::Typing { text, caret, .. } = t.view() {
                prop_assert!(text.is_char_boundary(caret));
            }
        }
    }
}

// App icons.

fn icons(v: &View) -> Vec<Icon> {
    let View::Cards { cards, .. } = v else {
        panic!("no cards: {v:?}");
    };
    cards.iter().map(|c| c.icon.clone()).collect()
}

#[test]
fn a_card_shows_its_letter_until_the_icon_comes_and_stays_armed_and_read() {
    let mut t = T::new();
    let pixels = Icon::Pixels {
        size: 1,
        bgra: std::sync::Arc::new([9, 9, 9, 255]),
    };
    let out = t.ev(UiEvent::Card(send(1, t.now)));
    assert!(icons(&shown(&out).unwrap().view) == [Icon::Letter('W')]);
    let version = shown(&out).unwrap().version;
    t.input(IslandInput::Viewed {
        version,
        at_end: true,
    });
    t.focus();
    t.tick(ARM);
    let out = t.ev(UiEvent::Icon(CardId(1), pixels.clone()));
    assert!(icons(&shown(&out).unwrap().view) == [pixels.clone()]);
    let out = t.key(Key::Enter);
    let pressed = matches!(
        commands(&out)[..],
        [UiCommand::Press {
            full_text_shown: true,
            ..
        }]
    );
    assert!(pressed, "{out:?}");
    // Shown again, as with a number, it keeps the icon.
    t.ev(UiEvent::Card(send(1, t.now)));
    assert!(icons(&t.view()) == [pixels]);
}

#[test]
fn an_icon_for_a_card_that_has_gone_changes_nothing() {
    let mut t = T::new();
    t.ev(UiEvent::Card(send(1, t.now)));
    t.ev(UiEvent::CardGone(CardId(1)));
    let out = t.ev(UiEvent::Icon(CardId(1), Icon::Letter('X')));
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn a_dormant_island_says_so() {
    let mut t = T::new();
    let out = t.input(IslandInput::Dormant);
    assert_eq!(commands(&out), [&UiCommand::Dormant]);
}

// A game with the whole screen.

#[test]
fn over_a_game_nothing_shows_and_the_card_comes_back_unarmed() {
    let mut t = T::new();
    t.ev(UiEvent::Card(delete(1, t.now)));
    t.focus();
    t.tick(ARM);
    t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    // The window has gone at once, so there is no hiding to animate.
    let out = t.ev(UiEvent::Withhold(true));
    assert!(!hides(&out) && shown(&out).is_none(), "{out:?}");
    assert!(t.i.shown_cards().is_empty());
    for e in [
        UiEvent::Card(send(2, t.now)),
        UiEvent::Listening { session: false },
        UiEvent::ListeningEnded,
        UiEvent::CardGone(CardId(2)),
    ] {
        let out = t.ev(e);
        assert!(shown(&out).is_none() && !takes_focus(&out), "{out:?}");
    }
    t.focus();
    let out = t.key(Key::Enter);
    assert!(commands(&out).is_empty(), "a game's Enter: {out:?}");
    t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });

    let out = t.ev(UiEvent::Withhold(false));
    assert!(shown(&out).is_some() && !takes_focus(&out), "{out:?}");
    t.focus();
    assert!(commands(&t.key(Key::Enter)).is_empty(), "not armed yet");
    t.tick(ARM);
    let out = t.key(Key::Enter);
    assert!(matches!(commands(&out)[..], [UiCommand::Press { .. }]));
}

#[test]
fn what_ended_behind_a_game_shows_one_after_the_other() {
    let mut t = T::new();
    let done = |n: u32, line: &str| UiEvent::Done {
        task: TaskId(n),
        line: line.into(),
        undo: true,
    };
    let line = |t: &T| match t.view() {
        View::Done { line, undo, .. } => (line, undo.is_some()),
        View::Error { line, .. } => (line, false),
        other => panic!("{other:?}"),
    };
    t.ev(UiEvent::Withhold(true));
    t.ev(done(1, "One"));
    for _ in 0..2 {
        t.ev(UiEvent::Error { line: "No".into() });
    }
    t.ev(done(2, "Two"));
    assert_eq!(t.i.next_wake(), None, "nothing is timed behind a game");
    t.tick(Duration::from_secs(10));
    let out = t.ev(UiEvent::Withhold(false));
    assert!(shown(&out).is_some());
    // Only the newest can still be undone.
    assert_eq!(line(&t), ("One".into(), false));
    t.tick(DONE_HIDE);
    t.fired();
    assert_eq!(line(&t), ("No".into(), false));
    t.tick(ERROR_HIDE);
    t.fired();
    assert_eq!(line(&t), ("Two".into(), true));
    t.tick(UNDO_WINDOW);
    assert!(hides(&t.fired()));
}

#[test]
fn a_rule_command_over_a_game_leaves_nothing_behind() {
    let mut t = T::new();
    t.ev(UiEvent::Withhold(true));
    t.ev(UiEvent::Progress {
        task: TaskId(1),
        title: "Mute".into(),
        steps: vec!["Mute".into()],
    });
    t.ev(UiEvent::Quiet(TaskId(1)));
    let out = t.ev(UiEvent::Withhold(false));
    assert!(out.is_empty(), "{out:?}");
    assert_eq!(t.view(), View::Empty);
}

#[test]
fn a_tray_click_that_takes_the_game_away_still_gets_its_text_box() {
    let mut t = T::new();
    t.ev(UiEvent::Withhold(true));
    let out = t.input(IslandInput::Tray(TRAY_OPEN));
    assert!(!takes_focus(&out) && shown(&out).is_none(), "{out:?}");
    let out = t.ev(UiEvent::Withhold(false));
    assert!(takes_focus(&out));
    assert!(matches!(shown(&out).unwrap().view, View::Typing { .. }));
}

#[test]
fn a_task_that_waits_says_for_what_in_place_of_its_step() {
    let mut t = T::new();
    let wait = |n: u32, why| UiEvent::Waiting {
        task: TaskId(n),
        why,
    };
    let progress = |n: u32| UiEvent::Progress {
        task: TaskId(n),
        title: "Zip it".into(),
        steps: vec!["Find it".into(), "Zip it".into()],
    };
    t.ev(progress(1));
    assert_eq!(t.i.scene().hint, "step 1 of 2");
    let out = t.ev(wait(1, Some(strings::WAITING_TYPING)));
    assert!(shown(&out).is_some());
    assert_eq!(t.i.scene().hint, "waiting: you're typing");
    t.ev(wait(2, Some(strings::WAITING_TASK)));
    assert_eq!(t.i.scene().hint, "waiting: you're typing");
    t.ev(wait(1, None));
    assert_eq!(t.i.scene().hint, "step 1 of 2");
    // It waited before it showed.
    t.ev(progress(2));
    assert_eq!(t.i.scene().hint, "waiting for another task · +1 more");
}

#[test]
fn the_tray_names_what_the_island_went_away_for() {
    let has = |game| {
        let menu = tray_menu(Switches::default(), false, game, &[]);
        menu.into_iter().find(|i| i.id == TRAY_NOT_GAME)
    };
    assert!(has(None).is_none());
    assert_eq!(has(Some("vlc.exe")).unwrap().label, "vlc.exe isn't a game");
}

#[test]
fn folded_cards_are_one_line_that_opens_them_and_gives_way_to_a_task_that_works() {
    let mut t = two_tasks();
    t.ev(UiEvent::Folded(vec![(TaskId(2), CardKind::Send)]));
    let (title, others, _) = running(&t);
    assert_eq!(title, "Task 1");
    assert_eq!(others[0].note, "1 message waiting");
    t.ev(UiEvent::Ended(TaskId(1)));
    t.ev(UiEvent::Done {
        task: TaskId(1),
        line: "Done".into(),
        undo: false,
    });
    t.tick(DONE_HIDE);
    t.fired();
    let View::Folded(open) = t.view() else {
        panic!("{:?}", t.view());
    };
    assert_eq!(open.label, "1 message waiting");
    assert_eq!(t.i.next_wake(), None);
    for input in [
        IslandInput::ClickBody,
        IslandInput::Control(open.id),
        IslandInput::Tray(TRAY_FOLDED),
    ] {
        let out = t.input(input);
        assert!(matches!(commands(&out)[..], [UiCommand::Unfold]));
        assert!(!takes_focus(&out));
    }
    for (kinds, label) in [
        (&[CardKind::Send; 2][..], "2 messages waiting"),
        (&[CardKind::Question], "1 question waiting"),
        (&[CardKind::Question; 2], "2 questions waiting"),
        (
            &[CardKind::Send, CardKind::Question],
            "2 things waiting for you",
        ),
    ] {
        let menu = tray_menu(Switches::default(), true, None, kinds);
        assert_eq!(menu[0].label, label);
    }
    t.ev(UiEvent::Folded(Vec::new()));
    assert!(matches!(t.view(), View::Progress { .. }));
}

fn mics_open(t: &mut T, picked: Option<usize>) -> Vec<Control> {
    t.ev(UiEvent::Mics(Mics {
        default: Some("Array".into()),
        names: vec!["Array".into(), "Headset".into()],
        picked,
    }));
    let View::Mics { rows, on, .. } = t.view() else {
        panic!("{:?}", t.view());
    };
    assert_eq!(on, picked.map_or(0, |i| i + 1));
    rows
}

#[test]
fn a_microphone_is_picked_over_the_text_box_and_what_was_typed_stays() {
    let mut t = T::new();
    t.typing();
    t.type_text("open");
    let View::Typing { mic, .. } = t.view() else {
        panic!("typing");
    };
    let out = t.input(IslandInput::Control(mic.id));
    assert!(matches!(commands(&out)[..], [UiCommand::ListMics]));
    let rows = mics_open(&mut t, None);
    assert_eq!(rows[0].label, "Windows default · Array");
    let out = t.input(IslandInput::Control(rows[2].id));
    assert!(matches!(&commands(&out)[..], [UiCommand::SetMic(Some(n))] if n == "Headset"));
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "open"));
    // By its number, and back to Windows' own.
    mics_open(&mut t, Some(1));
    let out = t.input(IslandInput::Char {
        c: '1',
        repeat: false,
    });
    assert!(matches!(commands(&out)[..], [UiCommand::SetMic(None)]));
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "open"));
}

#[test]
fn the_microphones_work_by_keyboard_and_esc_changes_nothing() {
    let mut t = T::new();
    t.typing();
    let out = t.input(IslandInput::Key {
        key: Key::Char('m'),
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
        repeat: false,
    });
    assert!(matches!(commands(&out)[..], [UiCommand::ListMics]));
    mics_open(&mut t, None);
    // Letters go nowhere, and the one in use has the ring.
    t.type_text("x");
    let out = t.key(Key::Escape);
    assert!(commands(&out).is_empty());
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text.is_empty()));
    mics_open(&mut t, None);
    t.key(Key::Down);
    let out = t.key(Key::Enter);
    assert!(matches!(&commands(&out)[..], [UiCommand::SetMic(Some(n))] if n == "Array"));
    // One that comes after the text box closed is dropped.
    t.key(Key::Escape);
    t.ev(UiEvent::Mics(Mics::default()));
    assert!(!matches!(t.view(), View::Mics { .. }));
}

#[test]
fn what_is_off_normal_shows_under_the_rest_and_opens_nothing_by_itself() {
    let mut t = T::new();
    let out = t.ev(UiEvent::Trouble(Some(strings::STATUS_NO_MIC)));
    assert!(shown(&out).is_none());
    t.typing();
    let out = t.ev(UiEvent::Trouble(Some(strings::STATUS_GPU_BUSY)));
    let line = shown(&out).unwrap().trouble.clone().unwrap().line;
    assert_eq!(line.label, s(strings::STATUS_GPU_BUSY, &[]));
    let out = t.input(IslandInput::Control(line.id));
    let mends = [UiCommand::Mend(strings::STATUS_GPU_BUSY)];
    assert!(commands(&out).into_iter().eq(&mends));
    // Tab reaches it last: the microphone, the send button, then this.
    t.focus();
    t.key(Key::Tab);
    t.key(Key::Tab);
    let out = t.key(Key::Tab);
    assert_eq!(shown(&out).unwrap().focus, Some(line.id));
    let out = t.ev(UiEvent::Trouble(None));
    let scene = shown(&out).unwrap();
    assert!(scene.trouble.is_none() && scene.focus.is_none());
}

#[test]
fn tasks_behind_a_card_are_counted_and_listed_and_no_key_there_answers_it() {
    let mut t = two_tasks();
    let now = t.now;
    // The card is about the second task, so that one isn't counted.
    t.ev(UiEvent::Card(delete(2, now)));
    let line = t.i.scene().tasks.unwrap();
    assert_eq!(line.label, s(strings::TASK_RUNNING, &[]));
    t.focus();
    t.tick(ARM);
    let out = t.input(IslandInput::Control(line.id));
    assert!(takes_focus(&out));
    assert!(matches!(t.view(), View::Progress { open: true, .. }));
    assert!(t.i.scene().tasks.is_none());
    t.tick(ARM);
    for key in [Key::Enter, Key::Char('1')] {
        assert!(commands(&t.key(key)).is_empty());
    }
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(commands(&press).is_empty());
    // Back on the card: it arms again, and the Esc that closed the list didn't dismiss it.
    assert!(commands(&t.key(Key::Escape)).is_empty());
    assert!(matches!(t.view(), View::Cards { .. }));
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(commands(&press).is_empty());
    t.tick(ARM);
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(!commands(&press).is_empty());
}

#[test]
fn the_list_over_the_text_box_gives_back_what_was_typed() {
    let mut t = two_tasks();
    t.typing();
    t.type_text("mute");
    let line = t.i.scene().tasks.unwrap();
    assert_eq!(line.label, s(strings::TASKS_RUNNING, &[("n", "2")]));
    t.input(IslandInput::Control(line.id));
    assert!(matches!(t.view(), View::Progress { .. }));
    t.type_text("x");
    t.key(Key::Escape);
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "mute"));
    // With nothing left to list it closes by itself.
    t.input(IslandInput::Control(line.id));
    t.ev(UiEvent::Ended(TaskId(1)));
    t.ev(UiEvent::Done {
        task: TaskId(2),
        line: "Done".into(),
        undo: false,
    });
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "mute"));
    assert!(t.i.scene().tasks.is_none());
}

#[test]
fn a_lone_task_in_the_list_is_stopped_without_the_card_over_it() {
    let mut t = T::new();
    progress(&mut t, 1);
    let now = t.now;
    t.ev(UiEvent::Card(delete(2, now)));
    let line = t.i.scene().tasks.unwrap();
    t.input(IslandInput::Control(line.id));
    let View::Progress { stops, .. } = t.view() else {
        panic!("{:?}", t.view());
    };
    let out = t.input(IslandInput::Control(stops[0].id));
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::StopTask(TaskId(1))]
    ));
}

#[test]
fn a_line_that_comes_under_a_card_arms_it_again() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM);
    t.ev(UiEvent::Trouble(Some(strings::STATUS_NO_MIC)));
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(commands(&press).is_empty());
    t.tick(ARM);
    let press = t.input(IslandInput::Control(ControlId(16)));
    assert!(!commands(&press).is_empty());
}
