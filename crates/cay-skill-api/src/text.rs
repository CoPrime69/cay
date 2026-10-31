//! What the user said, and text Cay may show them.

use std::fmt;

/// One utterance after speech-to-text (or a typed command), in Latin script.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    pub words: Vec<Word>,
    /// The share of the words that were already in Latin script before transliteration, 0 to 1.
    pub script_share: f32,
    pub utt_id: u64,
}

/// One word, with its millisecond offsets in the audio when known (a typed command has none).
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub w: String,
    pub t0: Option<u32>,
    pub t1: Option<u32>,
}

/// A run of words in a transcript: 1-based and inclusive. Built only through [`Transcript::span`], so
/// `1 <= from <= to <= words.len()` always holds.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct WordSpan {
    from: u16,
    to: u16,
}

impl WordSpan {
    pub fn from(self) -> u16 {
        self.from
    }

    pub fn to(self) -> u16 {
        self.to
    }
}

impl Transcript {
    /// The span of words `from..=to` (1-based), or `None` if it is empty or runs past the last word.
    pub fn span(&self, from: u16, to: u16) -> Option<WordSpan> {
        (1 <= from && from <= to && usize::from(to) <= self.words.len())
            .then_some(WordSpan { from, to })
    }
}

/// Text that may be shown to the user in the island. It is never logged: its `Debug` prints
/// `UserText(..)`, so a stray `{:?}` cannot put what the user said, typed or read into a log.
#[derive(Clone, PartialEq, Eq)]
pub struct UserText(pub String);

impl fmt::Debug for UserText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UserText(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript(n: usize) -> Transcript {
        let words = (0..n)
            .map(|i| Word {
                w: format!("w{i}"),
                t0: None,
                t1: None,
            })
            .collect();
        Transcript {
            words,
            script_share: 1.0,
            utt_id: 7,
        }
    }

    #[test]
    fn spans_inside_the_transcript_are_built() {
        let t = transcript(3);
        for (from, to) in [(1, 1), (1, 3), (2, 3), (3, 3)] {
            let s = t.span(from, to).unwrap_or_else(|| panic!("{from}..={to}"));
            assert_eq!((s.from(), s.to()), (from, to));
        }
    }

    #[test]
    fn spans_outside_the_transcript_are_refused() {
        let t = transcript(3);
        for (from, to) in [(0, 1), (0, 0), (2, 1), (1, 4), (4, 4), (u16::MAX, u16::MAX)] {
            assert_eq!(t.span(from, to), None, "{from}..={to}");
        }
        assert_eq!(transcript(0).span(1, 1), None);
    }

    #[test]
    fn user_text_debug_hides_the_text() {
        let s = format!("{:?}", UserText("call Mom".into()));
        assert_eq!(s, "UserText(..)");
    }
}
