//! A planner's question: the task waits until the user picks an answer, says one in their own words or
//! cancels. Nothing here runs out.

use std::time::Instant;

use cay_core::exec::gate::ARM_DELAY;
use cay_core::exec::step::WorkerCmd;
use cay_core::router::l0::L0Result;
use cay_core::router::l0::reply::Reply as Heard;
use cay_skill_api::card::{Card, CardBody, CardKind, Reply};
use cay_skill_api::ids::CardId;
use cay_skill_api::text::UserText;

use super::Coord;
use crate::island::UiEvent;

impl Coord {
    pub(super) fn is_planners(&self, id: CardId) -> bool {
        self.planners().is_some_and(|c| c.id == id)
    }

    /// Whether another question shows already: with two, an answer in words could be for either.
    pub(super) fn question_before(&self, card: &Card) -> bool {
        let question = |c: &Card| c.kind == CardKind::Question;
        question(card) && self.cards.iter().any(|c| question(c) && c.id != card.id)
    }

    pub(super) fn planners(&self) -> Option<&Card> {
        let words = |c: &&Card| matches!(c.accepts, Reply::Words(_));
        self.cards.iter().find(words)
    }

    /// Takes a reply in words for the question on show. `false` when there is none, or the words are for
    /// another card or a plain "stop".
    pub(super) fn answer_question(&mut self, text: &str, started: Instant, now: Instant) -> bool {
        let Some(card) = self.planners() else {
            return false;
        };
        let (id, armed) = (card.id, card.armed_at + ARM_DELAY);
        let alone = self.cards.len() == 1;
        let heard = match self.by_rules(text, true, now) {
            L0Result::Reply(r) => Some(r),
            L0Result::ListPick(n) => Some(Heard::Number(n)),
            _ => None,
        };
        let refuses = ["no", "nahi", "nope"];
        let word = text.trim().trim_end_matches(['.', '!']).to_lowercase();
        match heard {
            Some(Heard::CancelAll) => return false,
            Some(Heard::No) if !alone || !refuses.contains(&word.as_str()) => return false,
            Some(Heard::Number(n)) if self.option(id, n).is_some() => return false,
            // The number of "Chat about this": the answer itself comes next.
            Some(Heard::Number(n)) if n > 1 && self.option(id, n - 1).is_some() => return true,
            Some(
                Heard::Send(_)
                | Heard::BareSend
                | Heard::Yes(_)
                | Heard::Verb(..)
                | Heard::Number(_),
            ) if !alone => {
                return false;
            }
            _ => {}
        }
        let moved = self.numbers_changed;
        if started >= armed && moved.is_none_or(|at| started >= at + ARM_DELAY) {
            self.say_to_question(id, text.trim().to_owned());
            self.sync_card_state(now);
        }
        true
    }

    pub(super) fn option(&self, id: CardId, n: u8) -> Option<String> {
        let card = self.cards.iter().find(|c| c.id == id)?;
        let CardBody::Options(options) = &card.body else {
            return None;
        };
        let at = usize::from(n).checked_sub(1)?;
        options.get(at).map(|o| o.0.clone())
    }

    pub(super) fn pick_for_planner(&mut self, id: CardId, n: u8) {
        if let Some(text) = self.option(id, n) {
            self.say_to_question(id, text);
        }
    }

    pub(super) fn say_to_question(&mut self, id: CardId, text: String) {
        let Some(i) = self.cards.iter().position(|c| c.id == id) else {
            return;
        };
        let card = self.cards.remove(i);
        self.tell(UiEvent::CardGone(id));
        let task = self.tasks.get(&card.task);
        if let Some(w) = task.and_then(|t| t.to_worker.as_ref()) {
            let _ = w.send(WorkerCmd::Said {
                shown: card.armed_at,
                text: UserText(text),
            });
        }
    }
}
