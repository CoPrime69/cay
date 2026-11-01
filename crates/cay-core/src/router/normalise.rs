//! Text normalisation, the one definition the rules router matches with and the bench scores with
//! (docs/evals.md, "Text normalisation"): lowercase, apostrophes deleted, every other punctuation mark
//! turned into a space, then each word mapped through the romanisation-variant lexicon.
//!
//! The lexicon (`evals/lexicon.tsv`) maps spellings of the same romanised word to one canonical
//! spelling ("kro" to "karo"). Format: one `variant<TAB>canonical` pair per line. Blank lines and
//! lines starting with `#` are ignored. Both fields must already be normalised words (lowercase, no
//! punctuation, no whitespace), a variant appears once, differs from its canonical form, and is never
//! another entry's canonical form, so one lookup always reaches the final spelling: chains and cycles
//! are rejected.

use std::collections::HashMap;
use std::path::Path;

/// Lowercases `text`, removes punctuation, splits on whitespace and maps each word through
/// `lexicon`. Apostrophes are deleted ("don't" becomes "dont"); every other punctuation mark
/// becomes a space ("ok,bhejo" becomes "ok bhejo").
pub fn normalise(text: &str, lexicon: &Lexicon) -> Vec<String> {
    strip_punctuation(&text.to_lowercase())
        .split_whitespace()
        .map(|w| lexicon.canonical(w).to_string())
        .collect()
}

/// Deletes apostrophes and turns every other punctuation mark into a space. Also deletes the
/// byte order mark, which Windows tools put at the start of UTF-8 files and which would
/// otherwise stick to the first word.
pub fn strip_punctuation(text: &str) -> String {
    text.chars()
        .filter(|&c| !matches!(c, '\'' | '\u{2019}' | '\u{FEFF}'))
        .map(|c| if is_punctuation(c) { ' ' } else { c })
        .collect()
}

/// ASCII punctuation, the General Punctuation block, Latin-1 punctuation and the Devanagari
/// danda and double danda. Devanagari vowel signs and other combining marks are kept.
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205E}')
        || matches!(
            c,
            '¡' | '§' | '«' | '¶' | '·' | '»' | '¿' | '\u{0964}' | '\u{0965}'
        )
}

/// A validated variant-to-canonical map. The default lexicon is empty and maps nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lexicon {
    map: HashMap<String, String>,
}

/// Why a lexicon did not load. `line` is 1-based.
#[derive(Debug, thiserror::Error)]
pub enum LexiconError {
    #[error("cannot read the lexicon: {0}")]
    Io(#[from] std::io::Error),
    #[error("line {line}: expected `variant<TAB>canonical`")]
    Shape { line: usize },
    #[error("line {line}: `{word}` is not a normalised word (lowercase, no punctuation or spaces)")]
    NotNormalised { line: usize, word: String },
    #[error("line {line}: `{word}` maps to itself")]
    SelfMap { line: usize, word: String },
    #[error("line {line}: variant `{word}` is already on line {first}")]
    Duplicate {
        line: usize,
        first: usize,
        word: String,
    },
    #[error(
        "line {line}: `{word}` is both a variant and a canonical form (line {other}), which makes a chain"
    )]
    Chain {
        line: usize,
        other: usize,
        word: String,
    },
}

impl Lexicon {
    /// Reads and validates a lexicon file.
    pub fn load(path: &Path) -> Result<Lexicon, LexiconError> {
        Lexicon::parse(&std::fs::read_to_string(path)?)
    }

    /// Parses and validates lexicon text. A leading byte order mark is ignored.
    pub fn parse(text: &str) -> Result<Lexicon, LexiconError> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        // word -> first line it appeared on, as a variant and as a canonical form.
        let mut variants: HashMap<&str, usize> = HashMap::new();
        let mut canonicals: HashMap<&str, usize> = HashMap::new();
        let mut map = HashMap::new();
        for (i, raw) in text.lines().enumerate() {
            let line = i + 1;
            if raw.trim().is_empty() || raw.starts_with('#') {
                continue;
            }
            let mut fields = raw.split('\t');
            let (Some(variant), Some(canonical), None) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err(LexiconError::Shape { line });
            };
            if variant.is_empty() || canonical.is_empty() {
                return Err(LexiconError::Shape { line });
            }
            for word in [variant, canonical] {
                if !is_normalised(word) {
                    return Err(LexiconError::NotNormalised {
                        line,
                        word: word.to_string(),
                    });
                }
            }
            if variant == canonical {
                return Err(LexiconError::SelfMap {
                    line,
                    word: variant.to_string(),
                });
            }
            if let Some(&first) = variants.get(variant) {
                return Err(LexiconError::Duplicate {
                    line,
                    first,
                    word: variant.to_string(),
                });
            }
            if let Some(&other) = canonicals.get(variant) {
                return Err(LexiconError::Chain {
                    line,
                    other,
                    word: variant.to_string(),
                });
            }
            if let Some(&other) = variants.get(canonical) {
                return Err(LexiconError::Chain {
                    line,
                    other,
                    word: canonical.to_string(),
                });
            }
            variants.insert(variant, line);
            canonicals.entry(canonical).or_insert(line);
            map.insert(variant.to_string(), canonical.to_string());
        }
        Ok(Lexicon { map })
    }

    /// The canonical spelling of `word`, or `word` itself when it is not a variant.
    pub fn canonical<'a>(&'a self, word: &'a str) -> &'a str {
        self.map.get(word).map_or(word, String::as_str)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// A word that normalisation leaves exactly as it is, so the lexicon can match it.
fn is_normalised(word: &str) -> bool {
    word == word.to_lowercase() && strip_punctuation(word).split_whitespace().eq([word])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_lowercases_strips_punctuation_and_maps_variants() {
        let l = Lexicon::parse("kro\tkaro\nhe\thai\n").unwrap();
        assert_eq!(
            normalise("Ye file Kro, please!  He?", &l),
            ["ye", "file", "karo", "please", "hai"]
        );
    }

    #[test]
    fn normalise_deletes_apostrophes_and_splits_on_other_marks() {
        let l = Lexicon::default();
        assert_eq!(normalise("That's all", &l), ["thats", "all"]);
        assert_eq!(normalise("don't ok,bhejo", &l), ["dont", "ok", "bhejo"]);
        assert_eq!(normalise("“kya” — haan…", &l), ["kya", "haan"]);
        assert_eq!(normalise("ये है।", &l), ["ये", "है"]);
        assert_eq!(normalise("don\u{2019}t", &l), ["dont"]);
        assert_eq!(normalise("ok\u{2030}haan\u{2049}", &l), ["ok", "haan"]);
        assert_eq!(normalise("\u{FEFF}18:30", &l), ["18", "30"]);
    }

    #[test]
    fn normalise_keeps_devanagari_vowel_signs() {
        assert_eq!(
            normalise("फ़ाइल खोलो", &Lexicon::default()),
            ["फ़ाइल", "खोलो"]
        );
    }

    #[test]
    fn punctuation_alone_is_no_words() {
        assert!(normalise(" ?! — … ", &Lexicon::default()).is_empty());
    }

    proptest::proptest! {
        #[test]
        fn normalise_is_idempotent(text in "\\PC{0,40}") {
            let l = Lexicon::parse("kro\tkaro\nhe\thai\n").unwrap();
            let once = normalise(&text, &l).join(" ");
            proptest::prop_assert_eq!(normalise(&once, &l).join(" "), once);
        }
    }

    #[test]
    fn maps_variants_and_passes_other_words_through() {
        let l = Lexicon::parse("# comment\n\nkro\tkaro\r\nhe\thai\n").unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l.canonical("kro"), "karo");
        assert_eq!(l.canonical("he"), "hai");
        assert_eq!(l.canonical("karo"), "karo");
        assert_eq!(l.canonical("file"), "file");
    }

    #[test]
    fn ignores_a_leading_byte_order_mark() {
        let l = Lexicon::parse("\u{FEFF}kro\tkaro\n").unwrap();
        assert_eq!(l.canonical("kro"), "karo");
        assert!(Lexicon::parse("\u{FEFF}# comment\nkro\tkaro\n").is_ok());
    }

    #[test]
    fn rejects_lines_without_exactly_two_fields() {
        for bad in [
            "kro\n",
            "kro\tkaro\textra\n",
            "kro\t\n",
            "\tkaro\n",
            "kro karo\n",
        ] {
            assert!(
                matches!(Lexicon::parse(bad), Err(LexiconError::Shape { line: 1 })),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn rejects_words_that_normalisation_would_change() {
        for bad in [
            "Kro\tkaro\n",
            "kro\tkaro!\n",
            "k'ro\tkaro\n",
            "kro\tka ro\n",
        ] {
            assert!(
                matches!(
                    Lexicon::parse(bad),
                    Err(LexiconError::NotNormalised { line: 1, .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn rejects_self_maps() {
        assert!(matches!(
            Lexicon::parse("karo\tkaro\n"),
            Err(LexiconError::SelfMap { line: 1, .. })
        ));
    }

    #[test]
    fn rejects_duplicate_variants() {
        let err = Lexicon::parse("kro\tkaro\nhe\thai\nkro\tkar\n").unwrap_err();
        assert!(
            matches!(err, LexiconError::Duplicate { line: 3, first: 1, ref word } if word == "kro"),
            "{err}"
        );
    }

    #[test]
    fn rejects_chains_in_either_order() {
        // `kr` -> `kro` -> `karo`: the canonical form of line 1 is a variant on line 2.
        let err = Lexicon::parse("kr\tkro\nkro\tkaro\n").unwrap_err();
        assert!(
            matches!(
                err,
                LexiconError::Chain {
                    line: 2,
                    other: 1,
                    ..
                }
            ),
            "{err}"
        );
        let err = Lexicon::parse("kro\tkaro\nkr\tkro\n").unwrap_err();
        assert!(
            matches!(
                err,
                LexiconError::Chain {
                    line: 2,
                    other: 1,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn rejects_cycles() {
        let err = Lexicon::parse("a\tb\nb\ta\n").unwrap_err();
        assert!(matches!(err, LexiconError::Chain { line: 2, .. }), "{err}");
    }

    #[test]
    fn the_shipped_lexicon_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/lexicon.tsv");
        let l = Lexicon::load(&path).unwrap();
        assert!(l.len() >= 50, "{}", l.len());
        assert_eq!(l.canonical("kro"), "karo");
        assert_eq!(l.canonical("he"), "hai");
    }
}
