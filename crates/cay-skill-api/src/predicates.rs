//! The vocabulary of typed memory statements: `skills/predicates.toml`.

use std::collections::HashSet;

use serde::Deserialize;
use thiserror::Error;

const SHIPPED: &str = include_str!("../../../skills/predicates.toml");
/// A short id goes into every memory line, so it stays tiny.
const MAX_SHORT: usize = 3;

/// How many active values a subject can have for a predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cardinality {
    One,
    Many,
}

/// How carefully a value travels: a `Sensitive` one enters a prompt only for its own domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sensitivity {
    Normal,
    Personal,
    Sensitive,
}

/// What a predicate's value may be.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ValueSpec {
    Enum {
        values: Vec<String>,
    },
    Money {
        currency: String,
    },
    Text {
        /// It could name a recipient, an address or an account.
        #[serde(default)]
        identity: bool,
    },
    Date,
}

/// How `decide` uses a predicate as a filter over rows.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RowField {
    pub field: String,
    pub op: String,
}

/// One entry of the vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Predicate {
    pub id: String,
    pub short: String,
    pub domain: String,
    pub cardinality: Cardinality,
    pub sensitivity: Sensitivity,
    pub value: ValueSpec,
    pub row_field: Option<RowField>,
    /// Extra words that find a statement of this predicate.
    #[serde(default)]
    pub terms: Vec<String>,
}

impl Predicate {
    /// The words a memory line shows: `you.home_city` is "home city".
    pub fn label(&self) -> String {
        label_of(&self.id)
    }
}

/// The last part of a predicate id, as words.
pub fn label_of(id: &str) -> String {
    id.rsplit('.').next().unwrap_or(id).replace('_', " ")
}

/// The whole vocabulary, checked.
#[derive(Debug, Clone, Default)]
pub struct Predicates(Vec<Predicate>);

/// Why a vocabulary was refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PredicateError {
    #[error("predicates: {0}")]
    Parse(String),
    #[error("predicate {0} is listed twice")]
    Duplicate(String),
    #[error("predicate {0} has a bad short id")]
    BadShort(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    predicate: Vec<Predicate>,
}

impl Predicates {
    /// The vocabulary that ships with Cay.
    pub fn shipped() -> Result<Self, PredicateError> {
        Self::parse(SHIPPED)
    }

    pub fn parse(text: &str) -> Result<Self, PredicateError> {
        let file: File =
            toml::from_str(text).map_err(|e| PredicateError::Parse(e.message().to_string()))?;
        let mut ids = HashSet::new();
        let mut shorts = HashSet::new();
        for p in &file.predicate {
            if !ids.insert(&p.id) {
                return Err(PredicateError::Duplicate(p.id.clone()));
            }
            let fits = (1..=MAX_SHORT).contains(&p.short.len());
            if !fits || !shorts.insert(&p.short) {
                return Err(PredicateError::BadShort(p.id.clone()));
            }
        }
        Ok(Predicates(file.predicate))
    }

    pub fn get(&self, id: &str) -> Option<&Predicate> {
        self.0.iter().find(|p| p.id == id)
    }

    pub fn by_short(&self, short: &str) -> Option<&Predicate> {
        self.0.iter().find(|p| p.short == short)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Predicate> {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"[[predicate]]
id = "a.b_c"
short = "x"
domain = "a"
cardinality = "one"
sensitivity = "normal"
value = { kind = "date" }
"#;

    #[test]
    fn the_shipped_vocabulary_parses_and_its_lookups_agree() {
        let all = Predicates::shipped().unwrap();
        let p = all.get("travel.train_class").unwrap();
        assert_eq!(all.by_short("tc"), Some(p));
        assert_eq!(p.cardinality, Cardinality::One);
        assert_eq!(p.label(), "train class");
        assert_eq!(all.iter().count(), 14);
    }

    #[test]
    fn duplicates_bad_short_ids_and_unknown_keys_are_refused() {
        let two = format!("{ONE}{}", ONE.replace("a.b_c", "a.d"));
        assert_eq!(
            Predicates::parse(&two).unwrap_err(),
            PredicateError::BadShort("a.d".into())
        );
        let same = format!("{ONE}{}", ONE.replace("\"x\"", "\"y\""));
        assert_eq!(
            Predicates::parse(&same).unwrap_err(),
            PredicateError::Duplicate("a.b_c".into())
        );
        let long = ONE.replace("\"x\"", "\"wxyz\"");
        assert!(matches!(
            Predicates::parse(&long),
            Err(PredicateError::BadShort(_))
        ));
        let extra = format!("{ONE}colour = \"red\"\n");
        assert!(matches!(
            Predicates::parse(&extra),
            Err(PredicateError::Parse(_))
        ));
    }
}
