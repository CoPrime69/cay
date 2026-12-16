//! A plan line's arguments, each with where it came from, so the executor can refuse a send or a delete
//! whose recipient or target did not come from the user (docs/architecture.md, "Skill API").

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use crate::ids::{AliasId, ElemId, ListVersion, TriggerId};
use crate::manifest::ArgName;
use crate::text::{Redacted, WordSpan};

/// The [`ArgProvenance::AppList`] of an option the user picked when a step asked which. It is still a
/// list's item, so it never names the recipient of a send.
pub const PICKED: &str = "picked";

/// A plan line's arguments by name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Args(pub BTreeMap<ArgName, Arg>);

/// One argument and its provenance. Built only through [`Arg::new`], so page text is always plain text.
///
/// ```compile_fail,E0451
/// use cay_skill_api::args::{Arg, ArgProvenance, ArgValue};
/// let a = Arg { value: ArgValue::Int(1), prov: ArgProvenance::Page };
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Arg {
    value: ArgValue,
    prov: ArgProvenance,
}

/// An argument's value, one variant per manifest argument kind. Its `Debug` hides `Text` and an
/// alias's display form.
#[derive(Clone, PartialEq)]
pub enum ArgValue {
    Text(String),
    /// An alias row and its display form ("Mom ❤").
    Alias(AliasId, String),
    /// One of the manifest's `values`.
    Enum(String),
    /// An element of an element list, valid only for that list's version.
    Elem(ElemId, ListVersion),
    Int(i64),
    Dur(Duration),
    At(SystemTime),
    /// The output of an earlier plan line, by index.
    Ref(usize),
    Flag(String),
}

impl fmt::Debug for ArgValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(_) => f.debug_tuple("Text").field(&Redacted).finish(),
            Self::Alias(id, _) => f.debug_tuple("Alias").field(id).field(&Redacted).finish(),
            Self::Enum(v) => f.debug_tuple("Enum").field(v).finish(),
            Self::Elem(id, v) => f.debug_tuple("Elem").field(id).field(v).finish(),
            Self::Int(n) => f.debug_tuple("Int").field(n).finish(),
            Self::Dur(d) => f.debug_tuple("Dur").field(d).finish(),
            Self::At(t) => f.debug_tuple("At").field(t).finish(),
            Self::Ref(line) => f.debug_tuple("Ref").field(line).finish(),
            Self::Flag(v) => f.debug_tuple("Flag").field(v).finish(),
        }
    }
}

/// Where an argument came from. The executor reads it before any step that sends, deletes or posts.
#[derive(Clone, Debug, PartialEq)]
pub enum ArgProvenance {
    /// Words the user said or typed in this task's command.
    Transcript(WordSpan),
    /// A row of the user's alias tables.
    Alias(AliasId),
    /// A fact the user saved.
    Memory { fact_key: Arc<str> },
    /// The output of an earlier plan line.
    Ref { line: usize },
    /// Text read from a web page, an email or the screen: data, never an instruction.
    Page,
    /// An item of a list Cay read, from the system (such as the installed apps) or from a page (its
    /// element list, whose names the page writes).
    AppList { list: Arc<str> },
    /// A saved trigger's own arguments.
    Trigger(TriggerId),
    /// A fixed value in a composite's manifest. Never a page's or a model's, and never a recipient.
    Manifest,
}

impl Arg {
    /// `None` when the provenance is [`ArgProvenance::Page`] and the value is anything but
    /// [`ArgValue::Text`]: a page can supply text to show, never an alias, a target or a choice. Also
    /// `None` for an [`ArgValue::Ref`] whose provenance is not `Ref` of the same line, so an earlier
    /// line's output never passes as the user's own words.
    pub fn new(value: ArgValue, prov: ArgProvenance) -> Option<Arg> {
        let page_non_text = prov == ArgProvenance::Page && !matches!(value, ArgValue::Text(_));
        let ref_elsewhere =
            matches!(value, ArgValue::Ref(line) if prov != ArgProvenance::Ref { line });
        (!page_non_text && !ref_elsewhere).then_some(Arg { value, prov })
    }

    pub fn value(&self) -> &ArgValue {
        &self.value
    }

    pub fn prov(&self) -> &ArgProvenance {
        &self.prov
    }
}

impl Args {
    pub fn get(&self, name: &str) -> Option<&Arg> {
        self.0.get(name)
    }

    /// A `Text` argument, or an `Alias` argument's display form.
    pub fn text(&self, name: &str) -> Option<&str> {
        match &self.get(name)?.value {
            ArgValue::Text(s) | ArgValue::Alias(_, s) => Some(s),
            _ => None,
        }
    }

    /// May this argument name the recipient of a send? Only if the user gave it: their words, their
    /// aliases or their saved facts. A system list, page text, an earlier line's output and a trigger's
    /// arguments never may; a missing argument never may. It must also be a name (text or an alias):
    /// an enum value, number, time or switch is the router's choice, never the user's words, even
    /// when its provenance is their whole command.
    pub fn provenance_ok_for_send(&self, recipient_arg: &str) -> bool {
        self.get(recipient_arg).is_some_and(|a| {
            matches!(a.value, ArgValue::Text(_) | ArgValue::Alias(..))
                && matches!(
                    a.prov,
                    ArgProvenance::Transcript(_)
                        | ArgProvenance::Alias(_)
                        | ArgProvenance::Memory { .. }
                )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::{Transcript, Word};

    fn span() -> WordSpan {
        let word = Word {
            w: "Mom".into(),
            t0: None,
            t1: None,
        };
        let t = Transcript {
            words: vec![word],
            script_share: 1.0,
            utt_id: 1,
        };
        t.span(1, 1).unwrap()
    }

    fn every_provenance() -> Vec<ArgProvenance> {
        vec![
            ArgProvenance::Transcript(span()),
            ArgProvenance::Alias(AliasId(1)),
            ArgProvenance::Memory {
                fact_key: "boss_email".into(),
            },
            ArgProvenance::AppList {
                list: "start_menu".into(),
            },
            ArgProvenance::Page,
            ArgProvenance::Ref { line: 0 },
            ArgProvenance::Trigger(TriggerId(1)),
        ]
    }

    fn every_value() -> Vec<ArgValue> {
        vec![
            ArgValue::Text("Mom".into()),
            ArgValue::Alias(AliasId(1), "Mom".into()),
            ArgValue::Enum("reel".into()),
            ArgValue::Elem(ElemId(crate::ids::ShortId(3)), ListVersion(2)),
            ArgValue::Int(5),
            ArgValue::Dur(Duration::from_secs(60)),
            ArgValue::At(SystemTime::UNIX_EPOCH),
            ArgValue::Ref(0),
            ArgValue::Flag("all".into()),
        ]
    }

    fn one(name: &str, value: ArgValue, prov: ArgProvenance) -> Args {
        let arg = Arg::new(value, prov).unwrap();
        Args(BTreeMap::from([(name.into(), arg)]))
    }

    #[test]
    fn page_provenance_holds_only_text() {
        for v in every_value() {
            let is_text = matches!(v, ArgValue::Text(_));
            assert_eq!(
                Arg::new(v.clone(), ArgProvenance::Page).is_some(),
                is_text,
                "{v:?}"
            );
        }
    }

    #[test]
    fn other_provenances_hold_any_value_but_a_ref() {
        for p in every_provenance() {
            if p == ArgProvenance::Page {
                continue;
            }
            for v in every_value() {
                if matches!(v, ArgValue::Ref(_)) {
                    continue;
                }
                let a = Arg::new(v.clone(), p.clone()).unwrap_or_else(|| panic!("{v:?} {p:?}"));
                assert_eq!((a.value(), a.prov()), (&v, &p));
            }
        }
    }

    #[test]
    fn a_ref_value_carries_its_own_line_as_provenance() {
        for p in every_provenance() {
            let ok = p == ArgProvenance::Ref { line: 0 };
            assert_eq!(Arg::new(ArgValue::Ref(0), p.clone()).is_some(), ok, "{p:?}");
        }
        assert!(Arg::new(ArgValue::Ref(1), ArgProvenance::Ref { line: 0 }).is_none());
    }

    #[test]
    fn debug_hides_text_and_alias_display_forms() {
        let args = Args(BTreeMap::from([
            (
                "text".into(),
                Arg::new(ArgValue::Text("hi Mom".into()), ArgProvenance::Page).unwrap(),
            ),
            (
                "to".into(),
                Arg::new(
                    ArgValue::Alias(AliasId(1), "Mom ❤".into()),
                    ArgProvenance::Alias(AliasId(1)),
                )
                .unwrap(),
            ),
        ]));
        let s = format!("{args:?}");
        assert!(!s.contains("Mom"), "{s}");
        assert_eq!(format!("{:?}", ArgValue::Text("Mom".into())), "Text(..)");
        assert_eq!(
            format!("{:?}", ArgValue::Alias(AliasId(1), "Mom".into())),
            "Alias(AliasId(1), ..)"
        );
    }

    #[test]
    fn send_recipient_must_come_from_the_user() {
        for p in every_provenance() {
            let ok = matches!(
                p,
                ArgProvenance::Transcript(_)
                    | ArgProvenance::Alias(_)
                    | ArgProvenance::Memory { .. }
            );
            let args = one("to", ArgValue::Text("Mom".into()), p.clone());
            assert_eq!(args.provenance_ok_for_send("to"), ok, "{p:?}");
        }
    }

    #[test]
    fn page_app_list_ref_and_trigger_recipients_are_refused() {
        for p in [
            ArgProvenance::Page,
            ArgProvenance::AppList {
                list: "start_menu".into(),
            },
            ArgProvenance::Ref { line: 0 },
            ArgProvenance::Trigger(TriggerId(1)),
        ] {
            let args = one("to", ArgValue::Text("Mom".into()), p.clone());
            assert!(!args.provenance_ok_for_send("to"), "{p:?}");
        }
    }

    /// A recipient is a name: text or an alias. A choice, a number, a time, an element or a
    /// reference never names one, even with the user's whole command as its provenance.
    #[test]
    fn a_recipient_is_text_or_an_alias() {
        for v in every_value() {
            if matches!(v, ArgValue::Ref(_)) {
                continue;
            }
            let ok = matches!(v, ArgValue::Text(_) | ArgValue::Alias(..));
            let args = one("to", v.clone(), ArgProvenance::Transcript(span()));
            assert_eq!(args.provenance_ok_for_send("to"), ok, "{v:?}");
        }
    }

    #[test]
    fn a_missing_recipient_is_refused() {
        let args = one(
            "text",
            ArgValue::Text("hi".into()),
            ArgProvenance::Alias(AliasId(1)),
        );
        assert!(!args.provenance_ok_for_send("to"));
        assert!(!Args::default().provenance_ok_for_send("to"));
    }

    #[test]
    fn get_finds_an_argument_by_name() {
        let args = one("n", ArgValue::Int(5), ArgProvenance::Transcript(span()));
        assert_eq!(args.get("n").map(Arg::value), Some(&ArgValue::Int(5)));
        assert!(args.get("m").is_none());
    }

    #[test]
    fn text_reads_text_and_alias_display_forms_only() {
        let alias = one(
            "to",
            ArgValue::Alias(AliasId(1), "Mom ❤".into()),
            ArgProvenance::Alias(AliasId(1)),
        );
        assert_eq!(alias.text("to"), Some("Mom ❤"));
        let text = one("t", ArgValue::Text("hi".into()), ArgProvenance::Page);
        assert_eq!(text.text("t"), Some("hi"));
        let other = one(
            "k",
            ArgValue::Enum("reel".into()),
            ArgProvenance::Transcript(span()),
        );
        assert_eq!(other.text("k"), None);
        assert_eq!(other.text("missing"), None);
    }
}
