//! What the coordinator does for the voice donation page in Settings.

use std::thread;
use std::time::SystemTime;

use super::capture::{self, Capture, Captured};
use super::{Coord, is_silent};
use crate::donate::{Sentence, Wish};
use crate::settings::Donation;
use crate::strings::{self, s};

/// A sentence being read aloud.
pub(super) struct Reading {
    /// Counted down from the top, so it is never a press's.
    utt: u64,
    sentence: Sentence,
    mic: Capture,
}

impl Coord {
    pub(super) fn donation(&self) -> Donation {
        let Some(d) = &self.donations else {
            return Donation::default();
        };
        let sentence = d.next_sentence().map(|s| s.text);
        Donation {
            sentence,
            reading: self.reading.is_some(),
            clips: d.clips().unwrap_or_default(),
            sends: d.sends(),
            agreed_before: d.agreed_before(),
        }
    }

    pub(super) fn on_wish(&mut self, wish: Wish) {
        let Some(d) = self.donations.clone() else {
            return self.show_settings(Some(s(strings::DONATE_FAILED, &[])));
        };
        let taken_back = matches!(wish, Wish::Withdraw | Wish::Delete(_));
        let done = match wish {
            Wish::Agree(ticked) => d.agree(ticked, SystemTime::now()),
            Wish::Withdraw => {
                self.reading = None;
                self.donated.clear();
                d.withdraw()
            }
            Wish::Read => {
                self.read_aloud();
                Ok(())
            }
            // What was heard comes as it does after a pause.
            Wish::Finish => {
                if let Some(r) = &self.reading {
                    r.mic.finish_now();
                }
                return;
            }
            Wish::Skip => {
                self.reading = None;
                d.pass()
            }
            Wish::Play(id) => d.open(&id).map(|wav| {
                let platform = self.platform.clone();
                // It returns only when the recording ends. One that can't be played is simply not heard.
                let _ = thread::Builder::new()
                    .name("playback".into())
                    .spawn(move || platform.audio.play_wav(&wav));
            }),
            Wish::Delete(id) => d.delete(&id, SystemTime::now()),
        };
        if taken_back {
            d.send_soon(true);
        }
        self.show_settings(done.err().map(|_| s(strings::DONATE_FAILED, &[])));
    }

    fn read_aloud(&mut self) {
        // The user is speaking to Cay, which would take the command for the sentence.
        if self.capture.is_some() {
            return;
        }
        let Some(sentence) = self.donations.as_ref().and_then(|d| d.next_sentence()) else {
            return;
        };
        self.readings += 1;
        let utt = u64::MAX - self.readings;
        self.reading = capture::start(
            self.platform.clone(),
            self.mic.clone(),
            utt,
            false,
            self.captured_tx.clone(),
        )
        .map(|mic| Reading { utt, sentence, mic });
    }

    /// Takes the audio if it is of the sentence being read; gives back what is not.
    pub(super) fn on_read(&mut self, c: Captured) -> Option<Captured> {
        // One that was dropped may still have had this on its way.
        if c.utt < u64::MAX - self.readings {
            return Some(c);
        }
        let r = self.reading.take_if(|r| r.utt == c.utt)?;
        let trouble = match (&self.donations, c.audio) {
            (_, None) => Some(strings::MIC_UNAVAILABLE),
            (_, Some(samples)) if is_silent(&samples) => Some(strings::HEARD_NOTHING),
            (Some(d), Some(samples)) => {
                let kept = d.keep_reading(r.sentence, &samples, SystemTime::now());
                kept.is_err().then_some(strings::DONATE_FAILED)
            }
            (None, _) => None,
        };
        self.show_settings(trouble.map(|t| s(t, &[])));
        None
    }
}
