//! The words heard so far, while the user is still speaking, so that work can start before they finish.
//! The audio so far is decoded again and again, one decode at a time, and a word counts as settled once
//! two decodes in a row agree on it and on every word before it. What the capture ends with is decoded
//! as ever: nothing here changes a command's own words.

use std::time::Instant;

use cay_core::speech::SAMPLE_RATE;

use super::Coord;
use super::models::{Decoded, Stage, ToModels};

/// How much more must be said before the next decode: here for Srota (est.)...
const STEP: usize = SAMPLE_RATE / 2;
/// ...and here for OpenAI, which bills the audio each time it is sent.
const CLOUD_STEP: usize = SAMPLE_RATE;

/// What one press has said so far. It holds the user's words, so it has no `Debug`.
pub(super) struct SoFar {
    utt: u64,
    /// The decode on its way.
    asked: Option<u64>,
    /// How many samples the next decode must have.
    next: usize,
    /// The cloud failed once, so this press asks it no more.
    over: bool,
    words: Vec<String>,
    settled: usize,
}

impl SoFar {
    fn new(utt: u64) -> SoFar {
        SoFar {
            utt,
            asked: None,
            next: 0,
            over: false,
            words: Vec::new(),
            settled: 0,
        }
    }

    /// Takes a new decode. Returns how many leading words are settled when that is worth telling: at a
    /// pause, when there are more of them, or when one that was settled now reads differently. At a pause
    /// every word is whole, so all of them are settled.
    fn hear(&mut self, text: &str, paused: bool) -> Option<usize> {
        let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        if words.is_empty() {
            return None;
        }
        let same = self.words.iter().zip(&words);
        let same = same.take_while(|(a, b)| bare(a) == bare(b)).count();
        let before = self.settled;
        self.settled = if paused { words.len() } else { same };
        self.words = words;
        (paused || self.settled != before).then_some(self.settled)
    }
}

/// A word without its capitals and punctuation, which change as a sentence grows.
fn bare(word: &str) -> String {
    let letters = word.trim_matches(|c: char| c.is_ascii_punctuation());
    if letters.is_empty() { word } else { letters }.to_lowercase()
}

impl Coord {
    /// The audio so far, from a capture that goes on.
    pub(super) fn on_so_far(&mut self, utt: u64, samples: Vec<i16>) {
        // Nothing begins early in a session, so there each part would be decoded for nothing.
        if self.session.is_some() || self.capture.as_ref().is_none_or(|(p, _)| p.utt != utt) {
            return;
        }
        let so_far = self.so_far_of(utt);
        if so_far.over || so_far.asked.is_some() || samples.len() < so_far.next {
            return;
        }
        // For OpenAI a quarter more each time, so a long command costs a few times its length and not its
        // square.
        let step = if self.cloud {
            CLOUD_STEP.max(samples.len() / 4)
        } else {
            STEP
        };
        let next = samples.len() + step;
        let asked = self.ask_to_hear(samples, Stage::SoFar);
        let so_far = self.so_far_of(utt);
        (so_far.asked, so_far.next) = (asked, next);
    }

    /// Whether `id` was a decode of the words so far, which this then took.
    pub(super) fn heard_part(&mut self, id: u64, result: &Decoded, now: Instant) -> bool {
        let cloud = self.cloud;
        let Some(so_far) = self.so_far.as_mut().filter(|s| s.asked == Some(id)) else {
            return false;
        };
        so_far.asked = None;
        match result {
            Decoded::Text(text) => {
                let utt = so_far.utt;
                self.tell_so_far(utt, &text.0, false, now);
            }
            // The command's own decode tries again, and says why if it fails too.
            _ => so_far.over |= cloud,
        }
        true
    }

    /// New words for this press, from a decode begun while it was spoken.
    pub(super) fn tell_so_far(&mut self, utt: u64, text: &str, paused: bool, now: Instant) {
        if let Some(settled) = self.so_far_of(utt).hear(text, paused) {
            self.heard_so_far(utt, text, settled, now);
        }
    }

    /// What the user has said in press `utt`, who is still speaking or has paused: every word heard, and
    /// how many of the leading ones are settled. Told at each pause and whenever `settled` changes, about
    /// twice a second at most. A later call for the same press replaces an earlier one: `settled` is
    /// lower than before only if a settled word now reads differently. The press may still be taken
    /// back, and the command's own words come as ever, for the same `utt`.
    fn heard_so_far(&mut self, utt: u64, text: &str, settled: usize, now: Instant) {
        self.begin_early(utt, text, settled, now);
    }

    /// The decode on its way has too few words to be worth waiting for.
    pub(super) fn drop_part(&mut self) {
        if let Some(id) = self.so_far.as_mut().and_then(|s| s.asked.take()) {
            self.to_models(ToModels::Cancel(id));
        }
    }

    /// The press is over, or was taken back.
    pub(super) fn end_so_far(&mut self) {
        self.drop_part();
        self.so_far = None;
    }

    fn so_far_of(&mut self, utt: u64) -> &mut SoFar {
        if self.so_far.as_ref().is_some_and(|s| s.utt != utt) {
            self.end_so_far();
        }
        self.so_far.get_or_insert_with(|| SoFar::new(utt))
    }
}

#[cfg(test)]
mod tests {
    use super::SoFar;

    /// What is told of each decode in turn; `true` marks one made in a pause.
    fn told(decodes: &[(&str, bool)]) -> Vec<Option<usize>> {
        let mut s = SoFar::new(1);
        decodes.iter().map(|(t, p)| s.hear(t, *p)).collect()
    }

    #[test]
    fn a_word_settles_when_two_decodes_in_a_row_agree_on_it() {
        let got = told(&[
            ("open", false),
            ("Open note", false),
            ("open Notepad and", false),
            ("Open Notepad, and turn", false),
        ]);
        assert_eq!(got, [None, Some(1), None, Some(3)]);
    }

    #[test]
    fn a_pause_settles_every_word_and_is_always_told() {
        let got = told(&[("open notepad", true), ("open notepad", true)]);
        assert_eq!(got, [Some(2), Some(2)]);
    }

    #[test]
    fn a_settled_word_that_changes_is_told_with_fewer_settled() {
        let got = told(&[
            ("open note", true),
            ("open notepad and", false),
            ("open notepad and mute", false),
        ]);
        assert_eq!(got, [Some(2), Some(1), Some(3)]);
    }

    #[test]
    fn a_decode_with_no_words_changes_nothing() {
        let got = told(&[("open", false), (" ", false), ("open chrome", false)]);
        assert_eq!(got, [None, None, Some(1)]);
    }
}
