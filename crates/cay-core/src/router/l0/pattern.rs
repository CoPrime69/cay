//! Manifest slot patterns such as `switch audio to {device}`: fixed words, and slots that capture the
//! words between them.

use std::collections::BTreeMap;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::SkillId;
use cay_skill_api::manifest::{ArgKind, ArgName, Manifest};
use cay_skill_api::text::Transcript;

use super::Token;
use crate::grammar::{int_bounds, natural};
use crate::router::alias::{Aliases, MAX_NAME_CHARS, Snap};
use crate::router::normalise::{Lexicon, normalise};

/// Words that join two clauses. A slot that catches one may be holding a second command ("launch 007
/// and turn wifi off" is not a game called "007 and turn wifi off"), so the pattern does not fit and
/// the model reads the utterance. A pattern's own fixed words may hold one.
const CONJUNCTIONS: &[&str] = &["and", "aur", "then", "phir"];

/// The most words a name that matched no alias may have. A name the user has not saved is short; a long
/// one is more likely a wording the pattern was not written for ("open assignment 3 in classroom on
/// my college profile" is not an app), so it is left to the model (est.).
const MAX_UNSNAPPED_NAME_WORDS: usize = 3;

/// Words that name an enum value without being it, matched against the whole slot: "wifi band karo"
/// turns Wi-Fi `off`, "mirror my display" is `clone`. Each one counts only for an argument that lists
/// its value, so "chalu" is never a display mode.
const VALUE_WORDS: &[(&str, &str)] = &[
    ("chalu", "on"),
    ("band", "off"),
    ("mirror", "clone"),
    ("laptop only", "internal"),
    ("second screen", "external"),
];

enum Piece {
    Word(String),
    Slot(Slot),
}

/// What a slot needs from its argument's spec.
struct Slot {
    name: ArgName,
    kind: ArgKind,
    snap: Option<String>,
    values: Vec<String>,
    min: Option<i64>,
    max: Option<i64>,
}

/// One manifest pattern, with its fixed words normalised like the utterance.
pub(super) struct Pattern {
    pub skill: SkillId,
    pieces: Vec<Piece>,
    /// How many fixed words it has: of two patterns that both match, the one with more is more
    /// specific.
    pub fixed: usize,
}

/// What one pattern made of an utterance.
pub(super) enum Outcome {
    NoMatch,
    /// It matches, but its slots can be filled in more than one way, or a name is ambiguous.
    Ambiguous,
    Hit(Args),
}

/// One way of filling a pattern's slots.
enum Fill {
    /// The arguments, and whether every slot that snaps to an alias found exactly one.
    Fits(Args, bool),
    /// A name matched several aliases.
    AmbiguousName,
    /// An argument does not fit its kind.
    Unfit,
}

impl Pattern {
    /// `None` if the pattern names an argument the manifest lacks or leaves a brace open (validation
    /// refuses such a manifest, so a loaded set has none).
    pub fn compile(m: &Manifest, pattern: &str, lexicon: &Lexicon) -> Option<Pattern> {
        let mut pieces = Vec::new();
        let mut rest = pattern;
        loop {
            let (lit, after) = rest.split_once('{').unwrap_or((rest, ""));
            pieces.extend(normalise(lit, lexicon).into_iter().map(Piece::Word));
            if after.is_empty() {
                break;
            }
            let (slot, tail) = after.split_once('}')?;
            let (name, spec) = m.args.iter().find(|(n, _)| &**n == slot)?;
            pieces.push(Piece::Slot(Slot {
                name: name.clone(),
                kind: spec.kind,
                snap: spec.snap.clone(),
                values: spec.values.clone().unwrap_or_default(),
                min: spec.min,
                max: spec.max,
            }));
            rest = tail;
        }
        let fixed = pieces
            .iter()
            .filter(|p| matches!(p, Piece::Word(_)))
            .count();
        Some(Pattern {
            skill: m.id.clone(),
            pieces,
            fixed,
        })
    }

    /// Matches the whole utterance. Every way of sharing the words between the slots is tried, and a
    /// way whose arguments do not fit their kinds is dropped. One way left is a hit. With several, the
    /// one way in which every name snapped to an alias is a hit; anything else is ambiguous.
    pub fn apply(&self, tokens: &[Token], t: &Transcript, aliases: &Aliases) -> Outcome {
        let mut splits = Vec::new();
        split(&self.pieces, tokens, 0, &mut Vec::new(), &mut splits);
        let mut fits = Vec::new();
        let mut ambiguous = false;
        for ranges in &splits {
            match self.fill(ranges, tokens, t, aliases) {
                Fill::Fits(args, snapped) => fits.push((args, snapped)),
                Fill::AmbiguousName => ambiguous = true,
                Fill::Unfit => {}
            }
        }
        if fits.is_empty() && !ambiguous {
            return Outcome::NoMatch;
        }
        if fits.len() == 1 && !ambiguous {
            return Outcome::Hit(fits.remove(0).0);
        }
        let mut snapped: Vec<Args> = fits.into_iter().filter(|f| f.1).map(|f| f.0).collect();
        if snapped.len() == 1 {
            Outcome::Hit(snapped.remove(0))
        } else {
            Outcome::Ambiguous
        }
    }

    /// Builds the arguments for one way of filling the slots; `ranges` holds each slot's token range,
    /// in order.
    fn fill(
        &self,
        ranges: &[(usize, usize)],
        tokens: &[Token],
        t: &Transcript,
        aliases: &Aliases,
    ) -> Fill {
        let mut args = BTreeMap::new();
        let mut snapped = true;
        let slots = self.pieces.iter().filter_map(|p| match p {
            Piece::Slot(slot) => Some(slot),
            Piece::Word(_) => None,
        });
        for (spec, &(from, to)) in slots.zip(ranges) {
            // A slot starts and ends where a word as said does: "mom,hi" is one word, so no slot
            // takes only part of it and no two arguments, or an argument and a fixed word, share it.
            let same_word = |a: usize, b: usize| {
                tokens
                    .get(a)
                    .zip(tokens.get(b))
                    .is_some_and(|(x, y)| x.word == y.word)
            };
            if (from > 0 && same_word(from - 1, from)) || same_word(to, to + 1) {
                return Fill::Unfit;
            }
            let caught = &tokens[from..=to];
            let words: Vec<&str> = caught.iter().map(|k| k.norm.as_str()).collect();
            if words.iter().any(|w| CONJUNCTIONS.contains(w)) {
                return Fill::Unfit;
            }
            let Some(span) = t.span(caught[0].word, caught[caught.len() - 1].word) else {
                return Fill::Unfit;
            };
            let said = || {
                t.words[usize::from(span.from()) - 1..usize::from(span.to())]
                    .iter()
                    .map(|w| w.w.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let heard = ArgProvenance::Transcript(span);
            let arg = match spec.kind {
                ArgKind::Span => Arg::new(ArgValue::Text(said()), heard),
                ArgKind::Name => match spec.snap.as_deref().map(|k| aliases.snap(&words, k)) {
                    Some(Snap::One(id, display)) => {
                        Arg::new(ArgValue::Alias(id, display), ArgProvenance::Alias(id))
                    }
                    Some(Snap::Several(_)) => return Fill::AmbiguousName,
                    _ if words.len() > MAX_UNSNAPPED_NAME_WORDS => None,
                    Some(Snap::None) => {
                        snapped = false;
                        Arg::new(ArgValue::Text(said()), heard)
                    }
                    None => Arg::new(ArgValue::Text(said()), heard),
                },
                ArgKind::Enum => {
                    let caught = words.join(" ");
                    let named = VALUE_WORDS
                        .iter()
                        .find(|(w, _)| *w == caught)
                        .map_or(caught.as_str(), |(_, v)| v);
                    spec.values
                        .iter()
                        .find(|v| v.to_lowercase() == named)
                        .and_then(|v| Arg::new(ArgValue::Enum(v.clone()), heard))
                }
                // The number the grammar would admit: digits with no leading zero, within the
                // manifest's bounds or the grammar's defaults, so both routers read the same ints.
                ArgKind::Int => match words.as_slice() {
                    [w] => natural(w)
                        .and_then(|n| i64::try_from(n).ok())
                        .filter(|n| {
                            let (lo, hi) = int_bounds(spec.min, spec.max);
                            (lo..=hi).contains(n)
                        })
                        .and_then(|n| Arg::new(ArgValue::Int(n), heard)),
                    _ => None,
                },
                // Elements, durations, earlier outputs and flags need the model or the context.
                ArgKind::Elem | ArgKind::Dur | ArgKind::Ref | ArgKind::Flag => None,
            };
            let Some(arg) = arg else {
                return Fill::Unfit;
            };
            args.insert(spec.name.clone(), arg);
        }
        Fill::Fits(Args(args), snapped)
    }
}

/// Every way `pieces` can cover `tokens[at..]` exactly, each a list of the slots' token ranges
/// (inclusive). A fixed word must equal its token; a slot takes one or more tokens, and a name slot
/// no more than [`MAX_NAME_CHARS`] of text, so adjacent slots stay cheap on a long typed message.
fn split(
    pieces: &[Piece],
    tokens: &[Token],
    at: usize,
    ranges: &mut Vec<(usize, usize)>,
    out: &mut Vec<Vec<(usize, usize)>>,
) {
    match pieces.first() {
        None if at == tokens.len() => out.push(ranges.clone()),
        None => {}
        Some(Piece::Word(w)) => {
            if tokens.get(at).is_some_and(|k| k.norm == *w) {
                split(&pieces[1..], tokens, at + 1, ranges, out);
            }
        }
        Some(Piece::Slot(slot)) => {
            // Leave at least one token for each later piece.
            let later = pieces.len() - 1;
            let mut chars = 0;
            for end in at..tokens.len().saturating_sub(later) {
                chars += tokens[end].norm.chars().count() + usize::from(end > at);
                if slot.kind == ArgKind::Name && chars > MAX_NAME_CHARS {
                    break;
                }
                ranges.push((at, end));
                split(&pieces[1..], tokens, end + 1, ranges, out);
                ranges.pop();
            }
        }
    }
}
