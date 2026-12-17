//! A question, or a message that waits for "send it", never runs out, but its card doesn't cover the screen for ever:
//! after a while it folds to one line. While it is folded no reply reaches it.

use std::time::Instant;

use super::{Coord, SEND_FOLD};
use crate::island::UiEvent;
use cay_skill_api::card::Card;

impl Coord {
    pub(super) fn next_fold(&self) -> Option<Instant> {
        let open = self.cards.iter().filter_map(|c| self.open_since.get(&c.id));
        open.min().map(|since| *since + SEND_FOLD)
    }

    pub(super) fn fold_cards(&mut self, now: Instant) {
        self.open_since
            .retain(|id, _| self.cards.iter().any(|c| c.id == *id));
        let since = &self.open_since;
        let due = |c: &Card| since.get(&c.id).is_some_and(|at| now >= *at + SEND_FOLD);
        let (fold, stay) = std::mem::take(&mut self.cards)
            .into_iter()
            .partition::<Vec<_>, _>(due);
        self.cards = stay;
        if fold.is_empty() {
            return;
        }
        let gone: Vec<_> = fold.iter().map(|c| c.id).collect();
        self.folded.extend(fold);
        self.say_folded();
        for id in gone {
            self.tell(UiEvent::CardGone(id));
        }
        self.sync_card_state(now);
    }

    /// Shows every folded card again. A reply begun before this counts for none of them.
    pub(super) fn unfold_cards(&mut self, now: Instant) {
        if self.folded.is_empty() {
            return;
        }
        self.numbers_changed = Some(now);
        for card in std::mem::take(&mut self.folded) {
            // As it was built: the worker takes an answer only for the time it gave the card.
            self.open_since.insert(card.id, now);
            if self.question_before(&card) {
                self.later.push(card);
                continue;
            }
            self.cards.push(card.clone());
            self.tell(UiEvent::Card(Box::new(card.clone())));
            self.find_icon(&card);
        }
        if self.cards.len() >= 2 {
            self.number_cards(now);
        }
        self.say_folded();
        self.sync_card_state(now);
        self.tell(UiEvent::FocusIsland);
    }

    pub(super) fn say_folded(&self) {
        let folded = self.folded.iter().map(|c| (c.task, c.kind)).collect();
        self.tell(UiEvent::Folded(folded));
        self.show_tray();
    }
}
