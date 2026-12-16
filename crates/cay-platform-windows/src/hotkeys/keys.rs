//! Chords as Win32 key codes, and the release check for chords that are down.

use cay_platform::{Chord, HotkeyId, Key};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU, VK_NEXT,
    VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB,
    VK_UP,
};

/// A chord as `RegisterHotKey` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keys {
    /// `MOD_*` flags, without `MOD_NOREPEAT`.
    pub mods: HOT_KEY_MODIFIERS,
    pub vk: VIRTUAL_KEY,
}

impl Keys {
    /// `None` for a key no virtual-key code names: a `Char` other than an ASCII letter, a digit, `=` or `-`,
    /// or a function key outside 1 to 24.
    pub fn of(chord: Chord) -> Option<Keys> {
        let vk = match chord.key {
            Key::Char(c) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as VIRTUAL_KEY,
            Key::Char('=') => VK_OEM_PLUS,
            Key::Char('-') => VK_OEM_MINUS,
            Key::Char(_) => return None,
            Key::F(n @ 1..=24) => VK_F1 + VIRTUAL_KEY::from(n - 1),
            Key::F(_) => return None,
            Key::Enter => VK_RETURN,
            Key::Tab => VK_TAB,
            Key::Escape => VK_ESCAPE,
            Key::Backspace => VK_BACK,
            Key::Delete => VK_DELETE,
            Key::Space => VK_SPACE,
            Key::Up => VK_UP,
            Key::Down => VK_DOWN,
            Key::Left => VK_LEFT,
            Key::Right => VK_RIGHT,
            Key::Home => VK_HOME,
            Key::End => VK_END,
            Key::PageUp => VK_PRIOR,
            Key::PageDown => VK_NEXT,
        };
        let m = chord.mods;
        let mods = [
            (m.ctrl, MOD_CONTROL),
            (m.alt, MOD_ALT),
            (m.shift, MOD_SHIFT),
            (m.win, MOD_WIN),
        ]
        .iter()
        .filter(|(on, _)| *on)
        .fold(0, |acc, (_, flag)| acc | flag);
        Some(Keys { mods, vk })
    }

    /// Whether the main key and every modifier of the chord are down. Ctrl, Alt and Shift count
    /// either side; Win counts either Windows key.
    pub fn down(&self, is_down: &impl Fn(VIRTUAL_KEY) -> bool) -> bool {
        let needs = |flag| self.mods & flag != 0;
        is_down(self.vk)
            && (!needs(MOD_CONTROL) || is_down(VK_CONTROL))
            && (!needs(MOD_ALT) || is_down(VK_MENU))
            && (!needs(MOD_SHIFT) || is_down(VK_SHIFT))
            && (!needs(MOD_WIN) || is_down(VK_LWIN) || is_down(VK_RWIN))
    }
}

/// The chords that are down, polled until each comes up.
#[derive(Debug, Default)]
pub(super) struct Held(Vec<(HotkeyId, Keys)>);

impl Held {
    /// Records a press. True when `id` was already down: it came up and went down again between
    /// two polls, so its release was missed.
    pub fn press(&mut self, id: HotkeyId, keys: Keys) -> bool {
        if self.0.iter().any(|(h, _)| *h == id) {
            return true;
        }
        self.0.push((id, keys));
        false
    }

    /// Removes and returns the chords that are no longer fully down.
    pub fn poll(&mut self, is_down: &impl Fn(VIRTUAL_KEY) -> bool) -> Vec<HotkeyId> {
        let mut up = Vec::new();
        self.0.retain(|(id, keys)| {
            let still = keys.down(is_down);
            if !still {
                up.push(*id);
            }
            still
        });
        up
    }

    /// Forgets `id`; true when it was down.
    pub fn remove(&mut self, id: HotkeyId) -> bool {
        let before = self.0.len();
        self.0.retain(|(h, _)| *h != id);
        self.0.len() != before
    }

    /// Every chord that is down, removed.
    pub fn drain(&mut self) -> Vec<HotkeyId> {
        self.0.drain(..).map(|(id, _)| id).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use cay_platform::Mods;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F13, VK_F24};

    use super::*;

    const CTRL_ALT: Mods = Mods {
        ctrl: true,
        alt: true,
        shift: false,
        win: false,
    };

    fn chord(mods: Mods, key: Key) -> Chord {
        Chord { mods, key }
    }

    /// A keyboard whose down keys a test sets.
    #[derive(Default)]
    struct Board(RefCell<Vec<VIRTUAL_KEY>>);

    impl Board {
        fn set(&self, keys: &[VIRTUAL_KEY]) {
            *self.0.borrow_mut() = keys.to_vec();
        }
        fn is_down(&self) -> impl Fn(VIRTUAL_KEY) -> bool + '_ {
            |vk| self.0.borrow().contains(&vk)
        }
    }

    #[test]
    fn chords_map_to_register_hot_key_codes() {
        let k = Keys::of(chord(CTRL_ALT, Key::Space)).unwrap();
        assert_eq!(k.mods, MOD_CONTROL | MOD_ALT);
        assert_eq!(k.vk, VK_SPACE);
        let all = Mods {
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
        };
        let k = Keys::of(chord(all, Key::Backspace)).unwrap();
        assert_eq!(k.mods, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN);
        assert_eq!(k.vk, VK_BACK);
        assert_eq!(
            Keys::of(chord(Mods::default(), Key::F(13))).unwrap().vk,
            VK_F13
        );
        assert_eq!(
            Keys::of(chord(Mods::default(), Key::F(24))).unwrap().vk,
            VK_F24
        );
        assert_eq!(
            Keys::of(chord(Mods::default(), Key::Char('k'))).unwrap().vk,
            u16::from(b'K')
        );
        assert_eq!(
            Keys::of(chord(Mods::default(), Key::Char('7'))).unwrap().vk,
            u16::from(b'7')
        );
        assert_eq!(
            Keys::of(chord(Mods::default(), Key::PageUp)).unwrap().vk,
            VK_PRIOR
        );
    }

    #[test]
    fn keys_without_a_code_are_refused() {
        for key in [Key::F(0), Key::F(25), Key::Char('!'), Key::Char('é')] {
            assert_eq!(Keys::of(chord(CTRL_ALT, key)), None, "{key:?}");
        }
    }

    #[test]
    fn a_chord_is_down_only_while_every_key_is() {
        let k = Keys::of(chord(CTRL_ALT, Key::Space)).unwrap();
        let board = Board::default();
        board.set(&[VK_CONTROL, VK_MENU, VK_SPACE]);
        assert!(k.down(&board.is_down()));
        // Extra keys do not matter.
        board.set(&[VK_CONTROL, VK_MENU, VK_SHIFT, VK_SPACE]);
        assert!(k.down(&board.is_down()));
        for released in [VK_CONTROL, VK_MENU, VK_SPACE] {
            let rest: Vec<_> = [VK_CONTROL, VK_MENU, VK_SPACE]
                .into_iter()
                .filter(|&v| v != released)
                .collect();
            board.set(&rest);
            assert!(!k.down(&board.is_down()), "released {released}");
        }
    }

    #[test]
    fn either_windows_key_holds_a_win_chord() {
        let win = Mods {
            win: true,
            ..Mods::default()
        };
        let k = Keys::of(chord(win, Key::Char('j'))).unwrap();
        let board = Board::default();
        for side in [VK_LWIN, VK_RWIN] {
            board.set(&[side, b'J'.into()]);
            assert!(k.down(&board.is_down()));
        }
        board.set(&[b'J'.into()]);
        assert!(!k.down(&board.is_down()));
    }

    #[test]
    fn poll_reports_each_release_once_and_empties() {
        let a = Keys::of(chord(CTRL_ALT, Key::Space)).unwrap();
        let b = Keys::of(chord(CTRL_ALT, Key::Char('b'))).unwrap();
        let board = Board::default();
        let mut held = Held::default();
        assert!(!held.press(HotkeyId(1), a));
        assert!(!held.press(HotkeyId(2), b));

        board.set(&[VK_CONTROL, VK_MENU, VK_SPACE, b'B'.into()]);
        assert_eq!(held.poll(&board.is_down()), []);
        // B comes up; Space stays down.
        board.set(&[VK_CONTROL, VK_MENU, VK_SPACE]);
        assert_eq!(held.poll(&board.is_down()), [HotkeyId(2)]);
        assert!(!held.is_empty());
        assert_eq!(held.poll(&board.is_down()), []);
        // Letting go of a modifier first also ends the hold.
        board.set(&[VK_MENU, VK_SPACE]);
        assert_eq!(held.poll(&board.is_down()), [HotkeyId(1)]);
        assert!(held.is_empty());
        board.set(&[]);
        assert_eq!(held.poll(&board.is_down()), []);
    }

    #[test]
    fn a_second_press_before_the_poll_saw_the_release_is_reported() {
        let k = Keys::of(chord(CTRL_ALT, Key::Space)).unwrap();
        let mut held = Held::default();
        assert!(!held.press(HotkeyId(1), k));
        assert!(held.press(HotkeyId(1), k));
        assert_eq!(held.drain(), [HotkeyId(1)]);
        assert!(held.is_empty());
    }

    #[test]
    fn remove_says_whether_the_chord_was_down() {
        let k = Keys::of(chord(CTRL_ALT, Key::Space)).unwrap();
        let mut held = Held::default();
        held.press(HotkeyId(1), k);
        assert!(!held.remove(HotkeyId(2)));
        assert!(held.remove(HotkeyId(1)));
        assert!(!held.remove(HotkeyId(1)));
        assert!(held.is_empty());
    }
}
