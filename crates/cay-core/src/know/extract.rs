//! Reading a memory line, `+|<kind>|<predicate>|<value span>|<subject span>`. The model call that
//! writes the line sits behind [`Extractor`] until the model path is wired.

use cay_skill_api::args::ArgValue;
use cay_skill_api::predicates::{Predicates, ValueSpec};

use super::{KnowError, MemKind};

/// Turns the words of a statement into a memory line, or says there is none.
pub trait Extractor {
    fn extract(&self, words: &[String]) -> Option<String>;
}

/// A memory line with its spans read. The subject is still words: the caller snaps them.
pub struct MemLineParts {
    pub kind: MemKind,
    pub predicate: Option<String>,
    pub value: Option<ArgValue>,
    pub subject_words: Option<String>,
    pub note_text: Option<String>,
}

/// Words `first` to `last` of a 1-based span such as `5-6` or `5`; `None` for an empty field.
fn span(field: &str, words: &[String]) -> Result<Option<String>, KnowError> {
    if field.is_empty() {
        return Ok(None);
    }
    let (first, last) = field.split_once('-').unwrap_or((field, field));
    let parse = |s: &str| s.parse::<usize>().map_err(|_| KnowError::BadValue);
    let (first, last) = (parse(first)?, parse(last)?);
    if first == 0 || first > last || last > words.len() {
        return Err(KnowError::BadValue);
    }
    Ok(Some(words[first - 1..last].join(" ")))
}

/// Reads a line against the words it points into. A value is checked against its predicate.
pub fn parse_mem_line(
    line: &str,
    words: &[String],
    preds: &Predicates,
) -> Result<MemLineParts, KnowError> {
    let body = line.strip_prefix("+|").ok_or(KnowError::BadValue)?;
    let [kind, predicate, value, subject] = body
        .split('|')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| KnowError::BadValue)?;
    let kind = match kind {
        "p" => MemKind::Preference,
        "f" => MemKind::Fact,
        "r" => MemKind::Relationship,
        "i" => MemKind::Instruction,
        "n" => MemKind::Note,
        _ => return Err(KnowError::BadValue),
    };
    let said = span(value, words)?;
    let subject_words = span(subject, words)?;
    if kind == MemKind::Note {
        if !predicate.is_empty() {
            return Err(KnowError::BadValue);
        }
        return Ok(MemLineParts {
            kind,
            predicate: None,
            value: None,
            subject_words,
            note_text: Some(said.ok_or(KnowError::BadValue)?),
        });
    }
    let p = preds
        .by_short(predicate)
        .ok_or(KnowError::UnknownPredicate)?;
    let said = said.ok_or(KnowError::BadValue)?;
    let value = match &p.value {
        ValueSpec::Enum { values } => ArgValue::Enum(
            values
                .iter()
                .find(|v| v.eq_ignore_ascii_case(&said))
                .ok_or(KnowError::BadValue)?
                .clone(),
        ),
        ValueSpec::Money { .. } => ArgValue::Int(said.parse().map_err(|_| KnowError::BadValue)?),
        ValueSpec::Text { .. } | ValueSpec::Date => ArgValue::Text(said),
    };
    Ok(MemLineParts {
        kind,
        predicate: Some(p.id.clone()),
        value: Some(value),
        subject_words,
        note_text: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(str::to_owned).collect()
    }

    fn preds() -> Predicates {
        Predicates::shipped().unwrap()
    }

    #[test]
    fn a_line_reads_its_spans() {
        let w = words("I prefer 3A on trains");
        let got = parse_mem_line("+|p|tc|3|", &w, &preds()).unwrap();
        assert_eq!(got.predicate.as_deref(), Some("travel.train_class"));
        assert_eq!(got.value, Some(ArgValue::Enum("3A".into())));
        assert!(got.subject_words.is_none());

        let w = words("Manan lives in Navi Mumbai");
        let got = parse_mem_line("+|f|pc|4-5|1", &w, &preds()).unwrap();
        assert_eq!(got.value, Some(ArgValue::Text("Navi Mumbai".into())));
        assert_eq!(got.subject_words.as_deref(), Some("Manan"));

        let w = words("my budget is 2000");
        let got = parse_mem_line("+|p|mb|4|", &w, &preds()).unwrap();
        assert_eq!(got.value, Some(ArgValue::Int(2000)));

        let w = words("remember that quiet coaches help");
        let got = parse_mem_line("+|n||3-5|", &w, &preds()).unwrap();
        assert_eq!(got.note_text.as_deref(), Some("quiet coaches help"));
    }

    #[test]
    fn bad_lines_are_refused() {
        let w = words("I prefer 3A");
        for line in [
            "p|tc|3|",
            "+|p|tc|3",
            "+|x|tc|3|",
            "+|p|tc|9|",
            "+|p|tc|0|",
            "+|p|tc|3-2|",
            "+|p|tc|a|",
            "+|p|tc||",
            "+|p|tc|2|",
            "+|p|mb|3|",
            "+|n|tc|3|",
            "+|n|||",
        ] {
            assert!(parse_mem_line(line, &w, &preds()).is_err(), "{line}");
        }
        assert!(matches!(
            parse_mem_line("+|p|zz|3|", &w, &preds()),
            Err(KnowError::UnknownPredicate)
        ));
    }
}
