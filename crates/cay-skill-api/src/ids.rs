//! Identifiers. Only the ids the manifest needs live here for now.

use std::sync::Arc;

use serde::Deserialize;

/// The router's one-symbol skill and element ids.
pub const ID_ALPHABET: &[u8; 62] =
    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// A skill's dotted id, such as `whatsapp.send`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Deserialize)]
pub struct SkillId(pub Arc<str>);

/// An index `0..62` into [`ID_ALPHABET`].
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ShortId(pub u8);

impl ShortId {
    /// Panics if the index is 62 or more; `parse` never makes such an id.
    pub fn symbol(self) -> char {
        ID_ALPHABET[usize::from(self.0)] as char
    }

    pub fn parse(c: char) -> Option<ShortId> {
        let i = ID_ALPHABET.iter().position(|&b| char::from(b) == c)?;
        Some(ShortId(i as u8))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_symbol_round_trips() {
        for i in 0..62u8 {
            let s = ShortId(i).symbol();
            assert_eq!(ShortId::parse(s), Some(ShortId(i)), "symbol {s}");
        }
    }

    #[test]
    fn symbols_outside_the_alphabet_do_not_parse() {
        for c in ['-', '_', '$', '|', '>', ' ', 'é', '\u{0}'] {
            assert_eq!(ShortId::parse(c), None, "{c:?}");
        }
    }
}
