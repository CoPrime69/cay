//! Text normalisation for routing: lowercase, apostrophes deleted, every other punctuation mark turned
//! into a space, then each word mapped through the romanisation-variant lexicon (`evals/lexicon.tsv`,
//! "kro" → "karo"). The evals score speech with the same rules (docs/evals.md, "Text normalisation").

use std::collections::HashMap;

/// The romanisation-variant lexicon: variant → canonical spelling, one lookup per word.
pub type Variants = HashMap<String, String>;

/// `text` as normalised words.
pub fn words(text: &str, variants: &Variants) -> Vec<String> {
    strip_punctuation(&text.to_lowercase())
        .split_whitespace()
        .map(|w| variants.get(w).map_or(w, String::as_str).to_string())
        .collect()
}

/// Deletes apostrophes and the byte order mark, and turns every other punctuation mark into a space.
fn strip_punctuation(text: &str) -> String {
    text.chars()
        .filter(|&c| !matches!(c, '\'' | '\u{2019}' | '\u{FEFF}'))
        .map(|c| if is_punctuation(c) { ' ' } else { c })
        .collect()
}

/// ASCII punctuation, the General Punctuation block, Latin-1 punctuation and the Devanagari danda and
/// double danda.
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}')
        || matches!(
            c,
            '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '\u{0964}' | '\u{0965}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lex(pairs: &[(&str, &str)]) -> Variants {
        pairs
            .iter()
            .map(|(v, c)| (v.to_string(), c.to_string()))
            .collect()
    }

    #[test]
    fn lowercases_strips_punctuation_and_maps_variants() {
        let l = lex(&[("kro", "karo"), ("he", "hai")]);
        assert_eq!(
            words("Ye file Kro, please!  He?", &l),
            ["ye", "file", "karo", "please", "hai"]
        );
    }

    #[test]
    fn deletes_apostrophes_and_splits_on_other_marks() {
        let l = Variants::new();
        assert_eq!(words("That's all", &l), ["thats", "all"]);
        assert_eq!(words("don\u{2019}t ok,bhejo", &l), ["dont", "ok", "bhejo"]);
        assert_eq!(words("“kya” — haan…", &l), ["kya", "haan"]);
        assert_eq!(words("ये है।", &l), ["ये", "है"]);
        assert_eq!(words("\u{FEFF}18:30", &l), ["18", "30"]);
    }

    #[test]
    fn punctuation_alone_is_no_words() {
        assert!(words(" ?! — … ", &Variants::new()).is_empty());
    }
}
