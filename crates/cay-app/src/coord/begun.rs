//! Starting on a command while the user is still saying it. Only what opens something starts early, an app that
//! is installed or a page at an address, and only once the user has gone on to the next command ("open Chrome
//! and go ..."). Everything else waits for the last word, and so does anything that could ask a question. What
//! has begun is a line of joined commands that stays open until the command's own words come; if those begin
//! differently, they are taken as if nothing had begun, and what was opened stays open. Nothing here leaves
//! the PC.

use std::sync::atomic::Ordering;
use std::time::Instant;

use cay_skills::apps::Found;

use super::Coord;
use super::chains::own_plan;
use crate::chains::{first_parts, parse, same_words};
use crate::routines::parse as routine_said;

/// What one press has begun. It holds the user's words, so it has no `Debug`.
pub(super) struct Begun {
    utt: u64,
    /// The line of joined commands it runs as, once something has begun.
    chain: Option<u32>,
    /// The commands already taken, which the final words must begin with.
    parts: Vec<String>,
}

impl Coord {
    /// New words of a press that goes on: see `heard_so_far`.
    pub(super) fn begin_early(&mut self, utt: u64, text: &str, settled: usize, now: Instant) {
        if self.preview.load(Ordering::SeqCst)
            || !self.cards.is_empty()
            || self.chains.is_asking()
            || self.reading.is_some()
        {
            return;
        }
        if self.begun.as_ref().is_none_or(|b| b.utt != utt) {
            self.drop_begun();
            self.begun = Some(Begun {
                utt,
                chain: None,
                parts: Vec::new(),
            });
        }
        let words: Vec<&str> = text.split_whitespace().take(settled).collect();
        let words = words.join(" ");
        // A condition may change when any part of it runs.
        if routine_said(&words).is_some() || parse(&words).is_some() {
            return;
        }
        let parts = first_parts(&words);
        let Some(begun) = &self.begun else { return };
        let done = begun.parts.len();
        let as_before = begun
            .parts
            .iter()
            .zip(&parts)
            .all(|(a, b)| same_words(a, b));
        if !as_before || parts.len() < done {
            return;
        }
        for part in &parts[done..] {
            // The order is the user's: one that must wait holds up those after it.
            if !self.opens_for_sure(part) {
                break;
            }
            self.begin(part.clone(), now);
            if let Some(b) = &mut self.begun {
                b.parts.push(part.clone());
            }
        }
    }

    /// Whether a line only opens something, with nothing to ask.
    fn opens_for_sure(&self, line: &str) -> bool {
        let Some(plan) = own_plan(line).or_else(|| self.rule_plan(line)) else {
            return false;
        };
        let [l] = &plan.lines[..] else { return false };
        match &*l.skill.0 {
            "app.launch" => l.args.text("app").is_some_and(|name| {
                let found = self.chains.find(name, &self.platform);
                matches!(&found[..], [Found::App(_)])
            }),
            "browser.open" => l.args.text("address").is_some() && l.args.text("query").is_none(),
            _ => false,
        }
    }

    fn begin(&mut self, line: String, now: Instant) {
        let chain = self.begun.as_ref().and_then(|b| b.chain);
        let id = self.begin_in_chain(chain, line, now);
        if let Some(b) = &mut self.begun {
            b.chain = Some(id);
        }
    }

    /// The command's own words. Returns whether what has begun goes on with them; if not, they are a
    /// command like any other.
    pub(super) fn finish_begun(&mut self, utt: u64, text: &str, now: Instant) -> bool {
        let Some(begun) = self.begun.take() else {
            return false;
        };
        let Some(id) = begun.chain.filter(|id| self.chains.is_open(*id)) else {
            return false;
        };
        let first = first_parts(text);
        let so_far = begun.parts.len();
        let begins = begun.utt == utt
            && first.len() >= so_far
            && begun
                .parts
                .iter()
                .zip(&first)
                .all(|(a, b)| same_words(a, b));
        if !begins || routine_said(text).is_some() {
            self.chains.close(id);
            return false;
        }
        self.go_on(id, text, so_far, now)
    }

    /// The press was taken back: nothing more of it runs.
    pub(super) fn drop_begun(&mut self) {
        if let Some(id) = self.begun.take().and_then(|b| b.chain) {
            self.chains.close(id);
        }
    }
}
