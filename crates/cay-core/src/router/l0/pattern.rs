//! Manifest slot patterns such as `switch audio to {device}`: fixed words, and slots that capture the
//! words between them.

use std::collections::BTreeMap;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::SkillId;
use cay_skill_api::manifest::{ArgKind, ArgName, Manifest, SideEffect};
use cay_skill_api::text::Transcript;
use cay_skill_api::web::is_address;

use super::Token;
use crate::grammar::{int_bounds, natural};
use crate::router::alias::{Aliases, MAX_NAME_CHARS, Snap};
use crate::router::normalise::{Lexicon, normalise};

/// Words that open or join a clause. A slot that catches one may be holding a second command or a
/// condition ("launch 007 and turn wifi off", "switch display to external at 3 pm"), so the pattern
/// does not fit and the model reads the utterance. A message holding one goes to the model too; a
/// miss costs time, a wrong plan costs more. A pattern's own fixed words may hold one.
const CLAUSE_WORDS: &[&str] = &[
    "and", "aur", "then", "phir", "at", "when", "after", "before", "until", "jab", "baad", "tak",
];

/// Words that tie a name to something else in the utterance. A name no alias matched that holds one
/// is a wording the pattern was not written for ("steam se voidfall kholo" is not an app).
const JOINING_WORDS: &[&str] = &[
    "on", "in", "to", "from", "with", "for", "by", "se", "pe", "par", "mein", "ko", "ka", "ke",
    "ki",
];

/// What Cay's own skills act on. A name no alias matched that holds one probably means that skill:
/// "open claude code" is not an app launch and "switch screen to dev" is not a git branch.
const SKILL_NOUNS: &[&str] = &[
    "classroom",
    "claude",
    "steam",
    "notion",
    "whatsapp",
    "instagram",
    "insta",
    "gmail",
    "github",
    "youtube",
    "vscode",
    "display",
    "screen",
    "audio",
    "volume",
    "wifi",
    "bluetooth",
];

/// Words that point at or describe the thing rather than name it ("my speakers", "the wallpapers
/// folder", "weather bot wala folder"). The slot would keep them in the name, so the model reads it.
const POINTING_WORDS: &[&str] = &[
    "my", "the", "this", "that", "mera", "mere", "meri", "wala", "wale", "wali", "folder",
    "toggle", "button", "tab", "link", "account",
];

/// Words that make what follows "type" a task rather than the words to type: "a reply to Anna".
const TASK_STARTS: &[&str] = &["a", "an", "the", "my", "some", "this", "that", "new"];
const TASK_WORDS: &[&str] = &[
    "to", "in", "into", "on", "onto", "with", "for", "from", "so", "which", "if",
];

/// Words a message that asks Cay to write it holds ("something about the rent"), and words any free
/// text about a topic holds ("rent ke baare mein"). The rules never draft, so these words must not be sent as the message. A
/// name holding one is the same wording split at another word, so a name refuses them too.
const ABOUT_WORDS: &[&str] = &["something", "about", "kuch"];
const TOPIC_WORDS: &[&str] = &["baare", "bare"];

/// Closed lists of words said around a command. Each is compared after normalisation, so a spelling
/// the lexicon maps ("pls", "jara") counts too. Separate lists, so a word that may be a name where it
/// stands ("abhi" first, "hey" last) stays one.
const LEADING_CARRIERS: &[&[&str]] = &[&["please"], &["hey"], &["ok"], &["zara"], &["jaldi", "se"]];
const TRAILING_CARRIERS: &[&[&str]] = &[&["please"], &["now"], &["abhi"], &["jaldi"]];

/// How many tokens at the start are carriers. A carrier joined to the next word ("please,zip") is
/// left in place, since a slot only starts where a word as said does.
pub(super) fn leading_carriers(tokens: &[Token]) -> usize {
    let mut at = 0;
    while let Some(c) = LEADING_CARRIERS.iter().find(|c| holds_at(tokens, at, c)) {
        let next = at + c.len();
        if tokens
            .get(next)
            .is_some_and(|k| k.word == tokens[next - 1].word)
        {
            break;
        }
        at = next;
    }
    at
}

/// Where the tokens from `start` end once the carriers at the end are gone.
pub(super) fn before_trailing_carriers(tokens: &[Token], start: usize) -> usize {
    let mut end = tokens.len();
    while let Some(c) = TRAILING_CARRIERS
        .iter()
        .find(|c| end >= start + c.len() && holds_at(tokens, end - c.len(), c))
    {
        let first = end - c.len();
        if first > start && tokens[first - 1].word == tokens[first].word {
            break;
        }
        end = first;
    }
    end
}

fn holds_at(tokens: &[Token], at: usize, words: &[&str]) -> bool {
    tokens
        .get(at..at + words.len())
        .is_some_and(|got| got.iter().zip(words).all(|(k, w)| k.norm == *w))
}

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
    ("duplicate", "clone"),
    ("laptop only", "internal"),
    ("laptop", "internal"),
    ("laptop screen", "internal"),
    ("second screen", "external"),
    ("second monitor", "external"),
    ("external screen", "external"),
    ("external monitor", "external"),
    ("increase", "up"),
    ("raise", "up"),
    ("badhao", "up"),
    ("badha do", "up"),
    ("upar", "up"),
    ("decrease", "down"),
    ("reduce", "down"),
    ("lower", "down"),
    ("kam", "down"),
    ("ghatao", "down"),
    ("neeche", "down"),
    ("niche", "down"),
    ("awaaz", "volume"),
    ("awaz", "volume"),
    ("sound", "volume"),
    ("a bit", "a little"),
    ("a little bit", "a little"),
    ("thoda", "a little"),
    ("bahut", "a lot"),
    ("one page", "a page"),
    ("a full page", "a page"),
    ("half page", "half a page"),
    ("back", "go back"),
    ("wapas jao", "go back"),
    ("peeche jao", "go back"),
    ("aage jao", "go forward"),
    ("refresh", "reload"),
    ("refresh the page", "reload"),
    ("refresh this page", "reload"),
    ("reload the page", "reload"),
    ("reload this page", "reload"),
    ("find", "find on page"),
    ("find bar", "find on page"),
    ("find on this page", "find on page"),
    ("find in page", "find on page"),
    ("search this page", "find on page"),
    ("naya tab", "new tab"),
    ("agla tab", "next tab"),
    ("pichla tab", "previous tab"),
    ("paste it", "paste"),
    ("paste it here", "paste"),
    ("paste here", "paste"),
    ("paste that", "paste"),
    ("resume", "play"),
    ("play it", "play"),
    ("pause it", "pause"),
    ("fullscreen", "full screen"),
    ("fullscreen mode", "full screen"),
    ("exit fullscreen", "exit full screen"),
    ("leave full screen", "exit full screen"),
    ("leave fullscreen", "exit full screen"),
    ("undo that", "undo"),
    ("undo it", "undo"),
    ("esc", "escape"),
    ("control enter", "ctrl enter"),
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
    /// Its fixed words, sorted, so two patterns can be compared as bags.
    fixed: Vec<String>,
    /// Starts with who or what a send or a public action names. A word before it may be the name's
    /// own first word ("Zara Khan"), so a carrier there leaves the utterance to the model.
    leading_recipient: bool,
    /// Ends in one: a word after it may be the name's last ("Rahul Abhi"), so likewise.
    trailing_recipient: bool,
    /// Ends in the message, whose last word is part of it even if it is a carrier.
    ends_in_text: bool,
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
    pub fn compile(
        m: &Manifest,
        class: SideEffect,
        pattern: &str,
        lexicon: &Lexicon,
    ) -> Option<Pattern> {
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
        let mut fixed: Vec<String> = pieces
            .iter()
            .filter_map(|p| match p {
                Piece::Word(w) => Some(w.clone()),
                Piece::Slot(_) => None,
            })
            .collect();
        fixed.sort_unstable();
        let names = |p: Option<&Piece>| {
            matches!(class, SideEffect::ExternalSend | SideEffect::Public)
                && matches!(
                    p,
                    Some(Piece::Slot(s)) if s.kind == ArgKind::Name
                        || (s.kind == ArgKind::Span && &*s.name != "text")
                )
        };
        let leading_recipient = names(pieces.first());
        let trailing_recipient = names(pieces.last());
        let ends_in_text = matches!(
            pieces.last(),
            Some(Piece::Slot(s)) if s.kind == ArgKind::Span && matches!(&*s.name, "text" | "literal")
        );
        Some(Pattern {
            skill: m.id.clone(),
            pieces,
            fixed,
            leading_recipient,
            trailing_recipient,
            ends_in_text,
        })
    }

    /// Whether this pattern's fixed words hold all of `other`'s and more, each repeat counted. Only
    /// then is it clearly the more specific of two that match.
    pub fn contains_fixed_words_of(&self, other: &Pattern) -> bool {
        if self.fixed.len() <= other.fixed.len() {
            return false;
        }
        let mut mine = self.fixed.iter();
        other.fixed.iter().all(|w| mine.any(|m| m == w))
    }

    /// The tokens this pattern reads once the carriers are gone, or `None` if a carrier stands where
    /// it may be part of a recipient's name. `start` and `end` come from the carrier functions.
    pub fn without_carriers<'t>(
        &self,
        tokens: &'t [Token],
        start: usize,
        end: usize,
    ) -> Option<&'t [Token]> {
        if (start > 0 && self.leading_recipient) || (end < tokens.len() && self.trailing_recipient)
        {
            return None;
        }
        Some(&tokens[start..if self.ends_in_text { tokens.len() } else { end }])
    }

    /// Matches the whole utterance. Every way of sharing the words between the slots is tried, and a
    /// way whose arguments do not fit their kinds is dropped. If the words can only be shared one way
    /// and it fits, it is a hit. With several, the one way in which every name snapped to an alias is
    /// a hit; anything else is ambiguous.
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
        // Several ways to share the words need a name to settle them. A refusal leaving one way does
        // not: "whatsapp rahul sharma on my way" must not become a message to Rahul.
        if splits.len() == 1 && fits.len() == 1 && !ambiguous {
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
            if words.iter().any(|w| CLAUSE_WORDS.contains(w)) {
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
            let lower = said().to_lowercase();
            let whole: Vec<&str> = lower.split_whitespace().collect();
            if describes_instead(spec, &words, &whole) || misplaced(spec, &whole) {
                return Fill::Unfit;
            }
            let heard = ArgProvenance::Transcript(span);
            let arg = match spec.kind {
                ArgKind::Span => Arg::new(ArgValue::Text(said()), heard),
                ArgKind::Name => match spec.snap.as_deref().map(|k| aliases.snap(&words, k)) {
                    Some(Snap::One(id, display)) => {
                        Arg::new(ArgValue::Alias(id, display), ArgProvenance::Alias(id))
                    }
                    Some(Snap::Several(_)) => return Fill::AmbiguousName,
                    _ if !plain_name(spec, &words) => None,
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

/// Whether free text is not the thing itself: it holds a word that says what it is about ("the rent
/// ke baare mein", "gang something about the rent", where a message is what Cay is asked to write), or
/// it starts or ends on a joining word, so the pattern cut a wording it was not written for ("google
/// mein cricket score dekho"). `whole` is the words as said, so the "in" that ends an address is not one.
fn describes_instead(spec: &Slot, words: &[&str], whole: &[&str]) -> bool {
    spec.kind == ArgKind::Span
        && (words.iter().any(|w| TOPIC_WORDS.contains(w))
            || (&*spec.name == "literal"
                && (TASK_STARTS.contains(&words[0])
                    || words.iter().any(|w| TASK_WORDS.contains(w))))
            || (&*spec.name == "text" && words.iter().any(|w| ABOUT_WORDS.contains(w)))
            || JOINING_WORDS.contains(&whole[0])
            // "Log in" and "Sign in" are what a control is called.
            || (&*spec.name != "thing" && JOINING_WORDS.contains(&whole[whole.len() - 1])))
}

/// The most words a site or an account is called by (est.).
const MAX_SITE_WORDS: usize = 4;

/// Apps whose own name reads as an address.
const APPS_LIKE_ADDRESSES: &[&str] = &["battle.net", "paint.net"];

/// Whether the words are a wording this slot was not written for. A control is named, not pointed at; a
/// site's name is short and joined to nothing; an address looks like one, and an app does not.
fn misplaced(spec: &Slot, words: &[&str]) -> bool {
    const POINTED: &[&str] = &[
        "here", "there", "it", "this", "that", "yahan", "wahan", "me", "ye", "wo",
    ];
    const NOT_SITES: &[&str] = &[
        "file", "folder", "project", "app", "profile", "account", "window", "this", "it",
    ];
    let said = words.join(" ");
    let app = APPS_LIKE_ADDRESSES.contains(&said.as_str());
    let joined = || words.iter().any(|w| JOINING_WORDS.contains(w));
    match (&*spec.name, spec.kind) {
        ("thing", ArgKind::Span) => POINTED.contains(&words[0]),
        ("address", ArgKind::Span) => app || !is_address(&said),
        ("site", ArgKind::Span) => {
            words.len() > MAX_SITE_WORDS || joined() || words.iter().any(|w| NOT_SITES.contains(w))
        }
        ("account", ArgKind::Span) => words.len() > MAX_SITE_WORDS || joined(),
        ("app", ArgKind::Name) => is_address(&said) && !app,
        _ => false,
    }
}

/// Whether words no alias matched can stand as a name: short, and holding nothing that says it is
/// another wording. Nor does it hold the word its slot is for: in "audacity app" or "roadmap page" the
/// name may stop before that word, so it is left to the model.
fn plain_name(spec: &Slot, words: &[&str]) -> bool {
    words.len() <= MAX_UNSNAPPED_NAME_WORDS
        && !words.iter().any(|w| {
            JOINING_WORDS.contains(w)
                || SKILL_NOUNS.contains(w)
                || POINTING_WORDS.contains(w)
                || ABOUT_WORDS.contains(w)
        })
        && !words.contains(&&*spec.name)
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
