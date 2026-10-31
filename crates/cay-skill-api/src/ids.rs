//! Identifiers: plain integers and strings with a name, so one kind of id cannot be passed as another.

use std::sync::Arc;

use serde::Deserialize;

/// A top-level window, as the platform layer names it.
pub use cay_platform::WindowId;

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

/// One spoken or typed command and everything Cay does for it.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TaskId(pub u32);

/// A card in the island.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct CardId(pub u32);

/// A row of the alias tables ("Mom" → a WhatsApp chat).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct AliasId(pub i64);

/// A saved trigger that starts a task without a command.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TriggerId(pub i64);

/// A Chrome profile, by its folder name (`Profile 2`).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct ProfileId(pub Arc<str>);

/// A Chrome tab within one profile.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct TabId(pub i64);

/// The version of an element list; it moves on every page change, so an action on an old list is refused.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ListVersion(pub u64);

/// An element of an element list, by its one-symbol id.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ElemId(pub ShortId);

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
