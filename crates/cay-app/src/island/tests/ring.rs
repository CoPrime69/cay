//! Tab, Space and Enter on the focus ring, and an error's details.

use super::*;

const CANCEL: ControlId = ControlId(17);
const PRIMARY: ControlId = ControlId(16);

impl T {
    fn tab(&mut self) -> Option<ControlId> {
        self.key(Key::Tab);
        self.i.scene().focus
    }

    fn back_tab(&mut self) -> Option<ControlId> {
        self.input(IslandInput::Key {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
            repeat: false,
        });
        self.input(IslandInput::KeyUp(Key::Tab));
        self.i.scene().focus
    }

    /// Space as Windows sends it: the key, its character, and the key coming up.
    fn space(&mut self) -> Vec<Effect> {
        let mut out = self.down(Key::Space, false);
        out.extend(self.input(IslandInput::Char {
            c: ' ',
            repeat: false,
        }));
        out.extend(self.input(IslandInput::KeyUp(Key::Space)));
        out
    }

    /// A focused card, not armed yet.
    fn card(&mut self, card: fn(u32, Instant) -> Box<Card>) {
        let now = self.now;
        self.ev(UiEvent::Card(card(1, now)));
        self.focus();
    }
}

// Where Tab goes.

#[test]
fn tab_goes_through_a_cards_buttons_and_round_and_shift_tab_goes_back() {
    let mut t = T::new();
    t.card(delete);
    assert_eq!(t.i.scene().focus, None, "no ring before the first Tab");
    assert_eq!(t.tab(), Some(CANCEL));
    assert_eq!(t.tab(), Some(PRIMARY));
    assert_eq!(t.tab(), Some(CANCEL));
    assert_eq!(t.back_tab(), Some(PRIMARY));
    assert_eq!(t.back_tab(), Some(CANCEL));
}

#[test]
fn shift_tab_starts_at_the_last_control() {
    let mut t = T::new();
    t.card(delete);
    assert_eq!(t.back_tab(), Some(PRIMARY));
}

#[test]
fn tab_goes_through_a_questions_options_before_its_buttons() {
    let mut t = T::new();
    t.card(question);
    let View::Cards { cards, .. } = t.view() else {
        panic!("cards");
    };
    let shown = cards[0].options.iter().chain(&cards[0].buttons);
    for c in shown {
        assert_eq!(t.tab(), Some(c.id));
    }
}

#[test]
fn tab_goes_between_the_text_field_and_its_buttons() {
    let mut t = T::new();
    t.typing();
    t.type_text("mute");
    assert_eq!(t.tab(), Some(CONTROL_MICS));
    assert_eq!(t.tab(), Some(CONTROL_SEND));
    assert_eq!(t.tab(), None);
    assert_eq!(t.back_tab(), Some(CONTROL_SEND));
    // Typing goes to the field again, the space with it.
    t.type_text("x y");
    assert_eq!(t.i.scene().focus, None);
    assert!(matches!(t.view(), View::Typing { ref text, .. } if text == "mutex y"));
}

#[test]
fn tab_does_nothing_without_focus_held_down_or_with_another_key() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    assert_eq!(t.tab(), None);
    t.focus();
    t.down(Key::Tab, true);
    assert_eq!(t.i.scene().focus, None);
    t.input(IslandInput::KeyUp(Key::Tab));
    t.input(IslandInput::Key {
        key: Key::Tab,
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
        repeat: false,
    });
    assert_eq!(t.i.scene().focus, None);
}

#[test]
fn the_ring_goes_with_the_focus_and_at_a_click() {
    let mut t = T::new();
    t.card(delete);
    t.tab();
    t.input(IslandInput::ClickBody);
    assert_eq!(t.i.scene().focus, None);
    t.tab();
    t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    assert_eq!(t.i.scene().focus, None);
}

#[test]
fn each_move_is_drawn_once() {
    let mut t = T::new();
    t.card(delete);
    let out = t.down(Key::Tab, false);
    assert_eq!(shown(&out).unwrap().focus, Some(CANCEL));
    assert!(shown(&t.input(IslandInput::KeyUp(Key::Tab))).is_none());
}

/// The ids of controls move up with the cards; the ring stays on its own card or goes.
#[test]
fn the_ring_never_slips_onto_another_card() {
    let mut t = T::new();
    let now = t.now;
    for id in 1..=3 {
        t.ev(UiEvent::Card(delete(id, now)));
    }
    t.focus();
    for _ in 0..3 {
        t.tab();
    }
    assert_eq!(t.i.scene().focus, Some(ControlId(33)), "card 2's Cancel");
    t.ev(UiEvent::CardGone(CardId(1)));
    assert_eq!(t.i.scene().focus, Some(ControlId(17)), "still card 2's");
    t.tick(ARM);
    assert!(matches!(
        commands(&t.space())[..],
        [UiCommand::Dismiss {
            card: CardId(2),
            ..
        }]
    ));
    t.ev(UiEvent::CardGone(CardId(2)));
    assert_eq!(t.i.scene().focus, None);
}

// What a press may do: never more, and never sooner, than a click.

#[test]
fn space_without_a_ring_does_nothing() {
    let mut t = T::new();
    t.card(delete);
    t.tick(ARM);
    assert!(commands(&t.space()).is_empty());
}

#[test]
fn space_on_the_reply_waits_for_the_arm_delay() {
    let mut t = T::new();
    t.card(delete);
    t.tab();
    t.tab();
    t.tick(ARM - Duration::from_millis(1));
    assert!(commands(&t.space()).is_empty());
    t.tick(Duration::from_millis(1));
    assert!(matches!(
        commands(&t.space())[..],
        [UiCommand::Press {
            card: CardId(1),
            ..
        }]
    ));
}

#[test]
fn moving_the_ring_neither_arms_a_card_sooner_nor_arms_it_again() {
    let mut t = T::new();
    t.card(delete);
    t.tick(ARM / 2);
    t.tab();
    t.tab();
    assert!(commands(&t.space()).is_empty());
    t.tick(ARM - ARM / 2);
    assert!(!commands(&t.space()).is_empty());
}

#[test]
fn enter_and_space_on_cancel_cancel_once_armed_and_never_answer() {
    for key in [Key::Enter, Key::Space] {
        let mut t = T::new();
        t.card(send);
        assert_eq!(t.tab(), Some(CANCEL));
        assert!(commands(&t.key(key)).is_empty(), "not armed");
        t.tick(ARM);
        assert!(matches!(
            commands(&t.key(key))[..],
            [UiCommand::Dismiss {
                card: CardId(1),
                ..
            }]
        ));
    }
}

/// The send gate turns down a press that says the full text has not shown, so it must say so.
#[test]
fn space_and_enter_on_send_say_whether_the_full_text_has_shown() {
    for key in [Key::Enter, Key::Space] {
        let mut t = T::new();
        t.card(send);
        t.tab();
        t.tab();
        t.tick(ARM);
        let full = |out: &[Effect]| match commands(out)[..] {
            [
                UiCommand::Press {
                    full_text_shown, ..
                },
            ] => *full_text_shown,
            _ => panic!("a press"),
        };
        assert!(!full(&t.key(key)));
        let version = t.i.scene().version;
        t.input(IslandInput::Viewed {
            version,
            at_end: true,
        });
        assert!(full(&t.key(key)));
    }
}

#[test]
fn a_space_held_when_the_card_appeared_or_repeating_presses_nothing() {
    let mut t = T::new();
    t.card(delete);
    t.tab();
    t.tab();
    t.tick(ARM);
    assert!(commands(&t.down(Key::Space, true)).is_empty());
    t.input(IslandInput::KeyUp(Key::Space));
    // Down before the card, with the ring already on it when it is shown again.
    t.input(IslandInput::Focus {
        focused: true,
        held: vec![Key::Space],
    });
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM);
    assert!(commands(&t.down(Key::Space, false)).is_empty());
    t.input(IslandInput::KeyUp(Key::Space));
    assert!(!commands(&t.space()).is_empty());
}

#[test]
fn space_with_ctrl_alt_or_win_held_presses_nothing() {
    let mut t = T::new();
    t.card(delete);
    t.tab();
    t.tab();
    t.tick(ARM);
    for mods in [
        Mods {
            ctrl: true,
            ..Mods::default()
        },
        Mods {
            alt: true,
            ..Mods::default()
        },
        Mods {
            win: true,
            ..Mods::default()
        },
    ] {
        let out = t.input(IslandInput::Key {
            key: Key::Space,
            mods,
            repeat: false,
        });
        t.input(IslandInput::KeyUp(Key::Space));
        assert!(commands(&out).is_empty());
    }
}

#[test]
fn with_several_cards_enter_still_answers_none_and_space_answers_the_one_with_the_ring() {
    let mut t = T::new();
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.ev(UiEvent::Card(delete(2, now)));
    t.focus();
    for _ in 0..4 {
        t.tab();
    }
    t.tick(ARM);
    assert!(commands(&t.key(Key::Enter)).is_empty());
    assert!(matches!(
        commands(&t.space())[..],
        [UiCommand::Press {
            card: CardId(2),
            ..
        }]
    ));
}

#[test]
fn esc_does_what_it_did_with_the_ring_anywhere() {
    for tabs in 0..3 {
        let mut t = T::new();
        t.card(send);
        for _ in 0..tabs {
            t.tab();
        }
        assert!(commands(&t.key(Key::Escape)).is_empty(), "not armed");
        t.tick(ARM);
        assert!(matches!(
            commands(&t.key(Key::Escape))[..],
            [UiCommand::Dismiss { .. }]
        ));
    }
}

#[test]
fn a_letter_leaves_the_ring_for_a_typed_reply_and_its_spaces_press_nothing() {
    let mut t = T::new();
    t.card(send);
    t.tab();
    t.tick(ARM);
    t.type_text("s");
    assert_eq!(t.i.scene().focus, None);
    t.type_text("end");
    assert!(commands(&t.space()).is_empty());
    t.type_text("it");
    assert!(matches!(
        commands(&t.key(Key::Enter))[..],
        [UiCommand::Line { text, to_cards: true, .. }] if text == "send it"
    ));
}

#[test]
fn space_on_the_text_boxs_button_sends_the_line_and_never_a_card_behind_it() {
    let mut t = T::new();
    t.typing();
    t.type_text("mute");
    let now = t.now;
    t.ev(UiEvent::Card(delete(1, now)));
    t.tick(ARM);
    t.back_tab();
    let out = t.space();
    assert!(matches!(
        commands(&out)[..],
        [UiCommand::Line { text, to_cards: false, .. }] if text == "mute"
    ));
    assert_eq!(t.i.scene().focus, None);
}

#[test]
fn space_picks_the_option_with_the_ring() {
    let mut t = T::new();
    t.card(question);
    t.tab();
    t.tab();
    assert!(commands(&t.space()).is_empty());
    t.tick(ARM);
    assert!(matches!(
        commands(&t.space())[..],
        [UiCommand::Pick { n: 2, .. }]
    ));
}

proptest! {
    /// In any sequence of Tab, Space, Enter and time, a card is answered only once armed, and with the
    /// ring on Cancel nothing answers it at all.
    #[test]
    fn no_way_round_the_ring_answers_early_or_from_cancel(
        steps in prop::collection::vec((0u8..5, any::<bool>()), 0..40)
    ) {
        let mut t = T::new();
        t.card(send);
        let since = t.now;
        for (what, repeat) in steps {
            let ring = t.i.scene().focus;
            let out = match what {
                0 => t.down(Key::Tab, repeat),
                1 => t.down(Key::Space, repeat),
                2 => t.down(Key::Enter, repeat),
                3 => {
                    for k in [Key::Tab, Key::Space, Key::Enter] {
                        t.input(IslandInput::KeyUp(k));
                    }
                    Vec::new()
                }
                _ => {
                    t.tick(Duration::from_millis(90));
                    t.fired()
                }
            };
            for c in commands(&out) {
                prop_assert!(t.now >= since + ARM);
                if let UiCommand::Press { full_text_shown, .. } = c {
                    prop_assert!(!repeat && !full_text_shown);
                    prop_assert!(ring != Some(CANCEL));
                }
            }
        }
    }
}

// An error's details.

fn failed(t: &mut T) -> Vec<Effect> {
    t.ev(UiEvent::Details(Details {
        code: "platform: busy".into(),
        step: Some((2, Some("Zip a folder".into()))),
    }));
    t.ev(UiEvent::Error {
        line: "That didn't work.".into(),
    })
}

fn error_view(t: &T) -> (Vec<String>, Option<Control>) {
    let View::Error {
        details, toggle, ..
    } = t.view()
    else {
        panic!("an error");
    };
    (details, toggle)
}

#[test]
fn show_details_opens_to_the_step_and_the_code_and_closes_again() {
    let mut t = T::new();
    let out = failed(&mut t);
    assert!(!takes_focus(&out));
    let (lines, toggle) = error_view(&t);
    assert!(lines.is_empty());
    let toggle = toggle.unwrap();
    assert_eq!(toggle.label, "Show details");
    t.input(IslandInput::Control(toggle.id));
    let (lines, hide) = error_view(&t);
    assert_eq!(lines, ["Step 2: Zip a folder", "Code: platform: busy"]);
    assert_eq!(hide.unwrap().label, "Hide details");
    t.input(IslandInput::Control(toggle.id));
    assert!(error_view(&t).0.is_empty());
}

#[test]
fn an_error_with_no_step_behind_it_has_no_details() {
    let mut t = T::new();
    t.ev(UiEvent::Error { line: "no".into() });
    assert!(error_view(&t).1.is_none());
    // Nor does one borrow another's.
    failed(&mut t);
    t.ev(UiEvent::Error { line: "no".into() });
    assert!(error_view(&t).1.is_none());
}

#[test]
fn opening_the_details_gives_the_card_its_time_again() {
    let mut t = T::new();
    failed(&mut t);
    t.tick(ERROR_HIDE - Duration::from_millis(1));
    t.input(IslandInput::Control(CONTROL_DETAILS));
    assert_eq!(t.i.next_wake(), Some(t.now + ERROR_HIDE));
    t.tick(ERROR_HIDE);
    assert!(hides(&t.fired()));
}

#[test]
fn a_click_into_an_error_gives_it_the_keyboard_and_it_goes_back_when_it_hides() {
    let mut t = T::new();
    failed(&mut t);
    assert!(takes_focus(&t.input(IslandInput::ClickBody)));
    let out = t.focus();
    assert!(commands(&out).is_empty(), "it keeps the focus");
    assert_eq!(t.tab(), Some(CONTROL_DETAILS));
    t.space();
    assert_eq!(error_view(&t).0.len(), 2);
    assert_eq!(t.i.scene().focus, Some(CONTROL_DETAILS));
    t.key(Key::Enter);
    assert!(error_view(&t).0.is_empty());
    let out = t.key(Key::Escape);
    assert!(hides(&out));
    assert!(matches!(commands(&out)[..], [UiCommand::ReleaseFocus]));
}

// Behind a fullscreen game.

#[test]
fn an_error_that_waited_behind_a_game_keeps_its_details() {
    let mut t = T::new();
    t.ev(UiEvent::Withhold(true));
    failed(&mut t);
    t.ev(UiEvent::Error { line: "no".into() });
    t.ev(UiEvent::Withhold(false));
    assert!(error_view(&t).1.is_some());
    t.tick(ERROR_HIDE);
    t.fired();
    assert!(error_view(&t).1.is_none(), "the second had none");
}

#[test]
fn a_card_comes_back_from_behind_a_game_with_no_ring_and_no_key_answers_it_meanwhile() {
    let mut t = T::new();
    t.card(delete);
    t.tick(ARM);
    t.tab();
    assert_eq!(t.tab(), Some(PRIMARY));
    t.ev(UiEvent::Withhold(true));
    t.tab();
    t.tab();
    assert!(commands(&t.space()).is_empty());
    assert!(commands(&t.key(Key::Enter)).is_empty());
    t.ev(UiEvent::Withhold(true));
    t.ev(UiEvent::Withhold(false));
    assert_eq!(t.i.scene().focus, None);
    assert!(commands(&t.space()).is_empty(), "not armed yet");
}

// The tray's "Show the last error".

#[test]
fn the_last_error_comes_back_with_the_keyboard_and_stays_while_it_has_it() {
    let mut t = T::new();
    let out = t.input(IslandInput::Tray(TRAY_ERROR));
    assert!(matches!(commands(&out)[..], [UiCommand::ShowLastError]));
    assert!(!takes_focus(&failed(&mut t)), "never by itself");
    assert!(takes_focus(&t.ev(UiEvent::FocusIsland)));
    t.focus();
    assert_eq!(t.i.next_wake(), None);
    t.tick(ERROR_HIDE * 2);
    assert!(!hides(&t.fired()));
    assert_eq!(t.tab(), Some(CONTROL_DETAILS));
    t.space();
    assert_eq!(error_view(&t).0.len(), 2);
    t.input(IslandInput::Focus {
        focused: false,
        held: Vec::new(),
    });
    assert_eq!(t.i.next_wake(), Some(t.now + ERROR_HIDE));
    t.tick(ERROR_HIDE);
    assert!(hides(&t.fired()));
}

#[test]
fn a_press_with_nothing_to_answer_takes_no_focus() {
    let mut t = T::new();
    assert!(!takes_focus(&t.ev(UiEvent::FocusIsland)));
}
