//! Work done while the speaker pauses, before Cay knows they have finished: the decode, then the plan
//! if the rules miss. It only ever asks the models. Nothing is shown, remembered or done with the
//! answers until the capture ends with nothing but quiet since the pause, and if they go on speaking
//! the answers are thrown away.

use std::time::Instant;

use cay_platform::WindowId;
use cay_skill_api::text::Transcript;

use super::capture::{Captured, FromMic};
use super::models::{Decoded, FromModels, RouteAsk, Routed, Stage, ToModels};
use super::{By, Coord, L0Result, Pending, chain_said, own_plan, routine_said, transcript};
use crate::timings;

/// A decode begun in a pause. It can hold the user's words, so it has no `Debug`.
pub(super) struct Early {
    utt: u64,
    id: u64,
    text: Option<Decoded>,
}

/// A plan begun for words that may be the whole command. It can hold them, so it has no `Debug`.
pub(super) struct Ahead {
    id: u64,
    pub(super) transcript: Transcript,
    asked: Instant,
    result: Option<Routed>,
}

/// Whether one of Cay's own parsers reads this line, so that no router needs to.
fn is_ours(text: &str) -> bool {
    routine_said(text).is_some() || chain_said(text).is_some() || own_plan(text).is_some()
}

impl Coord {
    pub(super) fn on_mic(&mut self, m: FromMic, now: Instant) {
        match m {
            FromMic::SoFar { utt, samples } => self.on_so_far(utt, samples),
            FromMic::Paused { utt, samples } => {
                self.drop_early();
                self.drop_part();
                // A capture that was dropped may still have had this on its way.
                let open = self.capture.as_ref().is_some_and(|(p, _)| p.utt == utt)
                    || self.awaiting_audio.contains_key(&utt);
                if open && let Some(id) = self.ask_to_hear(samples, Stage::Paused) {
                    self.early = Some(Early {
                        utt,
                        id,
                        text: None,
                    });
                }
            }
            FromMic::Resumed { utt } => {
                if self.early.as_ref().is_some_and(|e| e.utt == utt) {
                    self.drop_early();
                }
            }
            FromMic::Started { utt, at } => self.on_started(utt, at),
            FromMic::Lost { utt } => self.on_mic_lost(utt, now),
            FromMic::Done(c) => {
                self.spoke_up();
                if let Some(c) = self.on_read(c) {
                    self.on_captured(c, now);
                }
            }
        }
    }

    /// The decode that already has all of this capture's words: its id, and its text if that is back.
    pub(super) fn take_early(&mut self, c: &Captured) -> Option<(u64, Option<Decoded>)> {
        if !c.as_paused || self.early.as_ref().is_none_or(|e| e.utt != c.utt) {
            self.drop_early();
            return None;
        }
        // One that failed is tried again with the whole capture.
        let e = self
            .early
            .take()
            .filter(|e| e.text.as_ref().is_none_or(has_words))?;
        if e.text.is_none() {
            self.to_models(ToModels::Wanted(e.id));
        }
        Some((e.id, e.text))
    }

    /// A decode nobody waits for yet. If the rules don't know the words, the router starts on them.
    pub(super) fn heard_early(&mut self, id: u64, result: Decoded, now: Instant) {
        let Some(early) = self.early.as_mut().filter(|e| e.id == id) else {
            return;
        };
        let text = match &result {
            Decoded::Text(t) if has_words(&result) => Some(t.0.clone()),
            _ => None,
        };
        early.text = Some(result);
        let utt = early.utt;
        // An open microphone hears more than commands, so nothing begins before the words are all in.
        if self.session.is_some() {
            if let Some(text) = text {
                self.hear_stop(utt, &text, now);
            }
            return;
        }
        if let Some(text) = &text {
            self.tell_so_far(utt, text, true, now);
        }
        let to_cards = !self.cards.is_empty();
        if let Some(text) = text
            && (to_cards || !is_ours(&text))
            && self.planner.is_none()
            && matches!(self.by_rules(&text, to_cards, now), L0Result::Miss)
        {
            self.drop_ahead();
            let id = self.next_route;
            self.next_route += 1;
            let transcript = transcript(&text);
            self.to_models(ToModels::Route(RouteAsk {
                id,
                transcript: transcript.clone(),
                locks: self.sched.model_grant(),
            }));
            self.ahead = Some(Ahead {
                id,
                transcript,
                asked: now,
                result: None,
            });
        }
    }

    pub(super) fn routed_early(&mut self, id: u64, result: Routed, now: Instant) {
        let Some(mut ahead) = self.ahead.take_if(|a| a.id == id) else {
            return;
        };
        if let Some(file) = &self.timings {
            let ok = matches!(result, Routed::Plan(_));
            timings::log_route(file, now.saturating_duration_since(ahead.asked), ok);
        }
        // One that failed is asked for again when the command comes.
        if !matches!(
            result,
            Routed::TooSlow | Routed::Unavailable | Routed::Cancelled
        ) {
            ahead.result = Some(result);
            self.ahead = Some(ahead);
        }
    }

    /// The command came, and it is the one `ahead` was begun for. From here it is a route like any other.
    pub(super) fn use_ahead(
        &mut self,
        ahead: Ahead,
        target: Option<WindowId>,
        by: By,
        now: Instant,
    ) {
        let Ahead {
            id, asked, result, ..
        } = ahead;
        let asked = result.is_none().then_some(asked);
        let pending = Pending {
            target,
            by,
            asked,
            overheard: false,
        };
        self.routing.insert(id, pending);
        if let Some(result) = result {
            self.on_models(FromModels::Routed { id, result }, now);
        }
    }

    /// They went on speaking, or took it back.
    pub(super) fn drop_early(&mut self) {
        if let Some(e) = self.early.take() {
            if e.text.is_none() {
                self.to_models(ToModels::Cancel(e.id));
            }
            self.drop_ahead();
        }
    }

    pub(super) fn drop_ahead(&mut self) {
        if let Some(a) = self.ahead.take()
            && a.result.is_none()
        {
            self.to_models(ToModels::Cancel(a.id));
        }
    }
}

fn has_words(d: &Decoded) -> bool {
    matches!(d, Decoded::Text(t) if !t.0.trim().is_empty())
}
