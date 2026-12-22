//! Moving around the island with Tab. The ring is on one control; Space presses it, and so does Enter
//! where that can only do less than answer the card. A press from here goes through the checks a click
//! does, so a card is never answered sooner, or before its text was read, than the mouse could.

use std::time::Instant;

use cay_platform::{ControlId, Key, Mods, View};
use cay_skill_api::ids::CardId;

use super::{
    CARD_BASE, CARD_CONTROLS, CONTROL_LIVE, CONTROL_MICS, CONTROL_TASKS, CONTROL_TROUBLE, Effect,
    Island, OFFSET_PRIMARY, Open,
};

/// Where the ring is. A control on a card is kept by its card, since the ids of controls move up when
/// a card above goes: the ring must not slip onto another card's button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Ring {
    card: Option<CardId>,
    /// The control's id, or its offset on its card.
    control: u32,
}

impl Island {
    pub(super) fn ring_at(&self, ControlId(n): ControlId) -> Option<Ring> {
        let on_card = n.checked_sub(CARD_BASE).filter(|_| n < CONTROL_MICS.0);
        let Some(n) = on_card else {
            return Some(Ring {
                card: None,
                control: n,
            });
        };
        let card = self.cards.get((n / CARD_CONTROLS) as usize)?;
        Some(Ring {
            card: Some(card.card.id),
            control: n % CARD_CONTROLS,
        })
    }

    /// The control with the ring, if `view` still has it.
    pub(super) fn ringed(&self, view: &View) -> Option<ControlId> {
        let ring = self.ring?;
        let id = match ring.card {
            None => ControlId(ring.control),
            Some(card) => {
                let index = self.cards.iter().position(|c| c.card.id == card)?;
                ControlId(CARD_BASE + index as u32 * CARD_CONTROLS + ring.control)
            }
        };
        self.stops(view).contains(&id).then_some(id)
    }

    /// Where Tab goes, in order.
    fn stops(&self, view: &View) -> Vec<ControlId> {
        let mut all = view.controls();
        all.extend(self.tasks_for(view).map(|_| CONTROL_TASKS));
        all.extend(self.live_for(view).map(|_| CONTROL_LIVE));
        all.extend(self.trouble_for(view).map(|_| CONTROL_TROUBLE));
        all
    }

    /// Whether there is text being typed, which comes before the first control.
    fn writing(&self) -> bool {
        self.mics.is_none() && (matches!(self.open, Open::Typing(_)) || self.reply.is_some())
    }

    /// True when the key was the ring's, so nothing else may act on it.
    pub(super) fn ring_key(
        &mut self,
        key: Key,
        mods: Mods,
        repeat: bool,
        now: Instant,
        out: &mut Vec<Effect>,
    ) -> bool {
        let plain = !(mods.ctrl || mods.alt || mods.win);
        if key == Key::Tab {
            if plain && !repeat && self.wants_focus() {
                self.tab(mods.shift);
            }
            return true;
        }
        let Some(id) = self.ringed(&self.view()) else {
            return false;
        };
        match key {
            Key::Space => {}
            // Enter has its own rules for the text box and for answering a card. On any other control
            // it must not answer: the ring on Cancel means Cancel.
            Key::Enter
                if self.mics.is_none() && matches!(self.open, Open::Typing(_)) || answers(id) =>
            {
                return false;
            }
            Key::Enter => {}
            Key::Escape => return false,
            _ => {
                if self.writing() {
                    self.ring = None;
                }
                return false;
            }
        }
        if plain && !repeat && !self.held_on(id, key) {
            self.on_control(id, now, out);
        }
        true
    }

    /// True when the character was the ring's: the space of a press. Any other one goes to the text.
    pub(super) fn ring_char(&mut self, c: char) -> bool {
        if self.ring.is_none() {
            return false;
        }
        if c == ' ' {
            return true;
        }
        if self.writing() || !c.is_ascii_digit() {
            self.ring = None;
        }
        false
    }

    pub(super) fn tab(&mut self, back: bool) {
        let view = self.view();
        let mut stops: Vec<Option<ControlId>> = self.stops(&view).into_iter().map(Some).collect();
        if self.writing() {
            stops.insert(0, None);
        }
        if stops.is_empty() {
            return;
        }
        let here = self.ringed(&view);
        let here = stops.iter().position(|s| *s == here);
        let to = match (here, back) {
            (None, false) => 0,
            (None, true) => stops.len() - 1,
            (Some(h), false) => (h + 1) % stops.len(),
            (Some(h), true) => (h + stops.len() - 1) % stops.len(),
        };
        self.ring = stops[to].and_then(|id| self.ring_at(id));
    }

    /// Whether this key was already down when the control's card appeared.
    fn held_on(&self, ControlId(n): ControlId, key: Key) -> bool {
        n.checked_sub(CARD_BASE)
            .and_then(|n| self.cards.get((n / CARD_CONTROLS) as usize))
            .is_some_and(|c| c.held.contains(&key))
    }
}

/// Whether this is the button that answers a card.
fn answers(ControlId(n): ControlId) -> bool {
    n.checked_sub(CARD_BASE)
        .is_some_and(|n| n % CARD_CONTROLS == OFFSET_PRIMARY)
}
