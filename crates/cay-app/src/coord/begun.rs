//! Starting on a command while the user is still saying it. Only what opens something starts early: an app
//! that is installed, or a page at an address. Either the user has gone on to the next command ("open Chrome
//! and go ..."), or a planner names what a longer goal needs open first. Everything else waits for the last
//! word, and so does anything that could ask a question. What has begun is a line of joined commands that
//! stays open until the command's own words come; if those begin differently, they are taken as if nothing
//! had begun, and what was opened stays open.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Instant;

use cay_core::planner::{first_place, opening_system, ready_for_more};
use cay_skill_api::skill::CancelToken;
use cay_skills::apps::Found;

use super::chains::{Signal, own_plan};
use super::{Coord, transcript};
use crate::chains::{first_parts, parse, plainly, same_words};
use crate::routines::parse as routine_said;

/// How many settled words a planner is asked about, the first time.
const ENOUGH: usize = 4;

/// What one press has begun. It holds the user's words, so it has no `Debug`.
pub(super) struct Begun {
    utt: u64,
    /// The line of joined commands it runs as, once something has begun.
    chain: Option<u32>,
    /// The commands already taken, which the final words must begin with.
    parts: Vec<String>,
    /// The words a planner was asked about, which they must begin with too.
    asked: Option<String>,
    /// Ends the planner's question when the press does.
    cancel: CancelToken,
}

impl Drop for Begun {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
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
                asked: None,
                cancel: CancelToken::new(),
            });
        }
        let words: Vec<&str> = text.split_whitespace().take(settled).collect();
        let words = plainly(&words.join(" "));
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
        self.ask_what_first(words);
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

    /// A command may be coming: a list of apps that is old is read, and a planner that takes time to start
    /// does it meanwhile. It is told nothing yet.
    pub(super) fn get_ready(&self) {
        self.chains.apps.get_ready(&self.platform);
        let Some(picked) = &self.planner else { return };
        let minds = Arc::clone(&picked.minds);
        let system = opening_system(&self.examples());
        // Words said while a goal runs are asked about first.
        let more = self.session.is_some() && self.goal_under_way().is_some();
        let _ = thread::Builder::new()
            .name("plan-ready".into())
            .spawn(move || {
                if more {
                    ready_for_more(&*minds.checker);
                }
                minds.planner.ready(&system);
            });
    }

    /// Asks the planner what the goal needs open first, once for each press.
    fn ask_what_first(&mut self, words: String) {
        // Words that are a command Cay knows are no business of the planner's yet.
        let known = || own_plan(&words).or_else(|| self.rule_plan(&words));
        if self.planner.is_none() || known().is_some() {
            return;
        }
        let Some(picked) = &self.planner else { return };
        let Some(begun) = &mut self.begun else { return };
        let enough = words.split_whitespace().count() >= ENOUGH;
        if begun.asked.is_some() || !enough || !begun.parts.is_empty() {
            return;
        }
        begun.asked = Some(words.clone());
        let (minds, cancel, utt) = (Arc::clone(&picked.minds), begun.cancel.clone(), begun.utt);
        let tx = self.chains.signal_sender();
        let examples = self.examples();
        let _ = thread::Builder::new()
            .name("plan-ahead".into())
            .spawn(move || {
                let place = first_place(&*minds.planner, &transcript(&words), &examples, &cancel);
                if let Some((what, account)) = place {
                    let _ = tx.send(Signal::First { utt, what, account });
                }
            });
    }

    /// The planner's answer. One that comes after the command's own words is left to the goal itself.
    pub(super) fn on_first(&mut self, utt: u64, what: &str, account: Option<&str>, now: Instant) {
        let fits = |b: &Begun| b.utt == utt && b.chain.is_none();
        if !self.begun.as_ref().is_some_and(fits) || !self.cards.is_empty() {
            return;
        }
        // A profile may need a question, so it waits.
        let line = format!("open {what}");
        if account.is_none() && self.opens_for_sure(&line) {
            self.begin(line, now);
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
        // What it began with was read this way too.
        let text = &*plainly(text);
        let first = first_parts(text);
        let so_far = begun.parts.len();
        let begins = begun.utt == utt
            && first.len() >= so_far
            && begun
                .parts
                .iter()
                .zip(&first)
                .all(|(a, b)| same_words(a, b))
            && begun.asked.as_ref().is_none_or(|a| {
                let n = a.split_whitespace().count();
                let start: Vec<&str> = text.split_whitespace().take(n).collect();
                so_far > 0 || same_words(a, &start.join(" "))
            });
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
