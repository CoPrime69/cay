//! The rules router: routes an utterance without the model when a fixed table decides it, and
//! otherwise misses so the model router takes it unchanged (docs/architecture.md, "Rules router").
//!
//! In order: the closed reply vocabulary (whole utterance only), a manifest's fixed phrases (exact
//! after normalisation), then its slot patterns; the last two read the utterance without the carrier
//! words around it. Confidence is binary: a table hits or it does not.
//! The only scored step is alias snapping inside a slot, which needs a clear winner. L0 never picks
//! between two readings; an ambiguous utterance is a miss.

mod pattern;
pub mod reply;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use cay_skill_api::args::Args;
use cay_skill_api::ids::SkillId;
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::text::Transcript;

use self::pattern::{Outcome, Pattern};
use self::reply::{Closed, Reply};
use super::alias::Aliases;
use super::normalise::{Lexicon, normalise};
use crate::grammar::needs_bridge;

/// What the island shows right now that a bare number could pick from, and whether a site skill
/// could run.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    /// A numbered list is pending: numbered cards, numbered guesses or a question.
    pub list_pending: bool,
    /// The numbered overlay's badges are on screen.
    pub badges_shown: bool,
    /// Chrome's bridge is connected. Without it a skill that needs it is not a plan.
    pub bridge: bool,
    /// A scroll, volume or brightness step ran moments ago, so "again" means it.
    pub repeatable: bool,
}

/// What L0 made of an utterance.
#[derive(Clone, Debug, PartialEq)]
pub enum L0Result {
    /// A one-line plan with `source = L0`.
    Plan(Plan),
    /// An answer to a card; the card layer decides which card, if any, takes it.
    Reply(Reply),
    /// The overlay badge with this number.
    Badge(u8),
    /// The pending list's item with this number (1-based).
    ListPick(u8),
    /// The last step once more. Only while [`Context::repeatable`].
    Repeat(Repeat),
    /// Not decided by the rules: the model router takes the utterance unchanged.
    Miss,
}

/// How much of the last step to repeat.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Repeat {
    Same,
    Half,
}

const AGAIN: &[&str] = &[
    "again",
    "once more",
    "one more",
    "one more time",
    "more",
    "keep going",
    "keep scrolling",
    "scroll more",
    "another page",
    "one more page",
    "ek baar aur",
    "ek aur",
    "phir se",
    "dobara",
    "aur",
];
const A_LITTLE_MORE: &[&str] = &[
    "a little more",
    "little more",
    "a bit more",
    "a little bit more",
    "thoda aur",
    "thoda sa aur",
    "aur thoda",
];

/// The rules' tables: every manifest's phrases and patterns, normalised with the lexicon. Build it
/// once and rebuild it when a manifest or the lexicon changes; routing only reads it.
pub struct Rules {
    lexicon: Lexicon,
    /// Normalised phrase → its skill, or `None` when two skills list the same phrase.
    phrases: HashMap<String, Option<SkillId>>,
    patterns: Vec<Pattern>,
    /// The skills that run only with Chrome's bridge connected.
    site_skills: HashSet<SkillId>,
}

impl Rules {
    pub fn new(skills: &ManifestSet, lexicon: Lexicon) -> Rules {
        let mut phrases = HashMap::new();
        let mut patterns = Vec::new();
        for m in skills.iter() {
            for p in &m.phrases {
                match phrases.entry(normalise(p, &lexicon).join(" ")) {
                    Entry::Vacant(e) => {
                        e.insert(Some(m.id.clone()));
                    }
                    Entry::Occupied(mut e) if e.get().as_ref() != Some(&m.id) => {
                        e.insert(None);
                    }
                    Entry::Occupied(_) => {}
                }
            }
            patterns.extend(
                m.patterns.iter().filter_map(|p| {
                    Pattern::compile(m, m.effective_side_effect(skills), p, &lexicon)
                }),
            );
        }
        Rules {
            lexicon,
            phrases,
            patterns,
            site_skills: skills
                .iter()
                .filter(|m| needs_bridge(m, skills))
                .map(|m| m.id.clone())
                .collect(),
        }
    }

    /// The lexicon the tables were built with; aliases must be normalised with the same one.
    pub fn lexicon(&self) -> &Lexicon {
        &self.lexicon
    }
}

/// One normalised word and the 1-based index of the transcript word it came from.
pub(crate) struct Token {
    pub norm: String,
    pub word: u16,
}

/// Routes one utterance. Never panics; anything it cannot decide for certain is [`L0Result::Miss`].
pub fn route(t: &Transcript, rules: &Rules, aliases: &Aliases, ctx: &Context) -> L0Result {
    // Spans are u16; a longer transcript is no command the rules could decide.
    if t.words.len() > usize::from(u16::MAX) {
        return L0Result::Miss;
    }
    let tokens: Vec<Token> = t
        .words
        .iter()
        .zip(1u16..)
        .flat_map(|(w, i)| {
            normalise(&w.w, &rules.lexicon)
                .into_iter()
                .map(move |norm| Token { norm, word: i })
        })
        .collect();
    if tokens.is_empty() {
        return L0Result::Miss;
    }
    let words: Vec<&str> = tokens.iter().map(|k| k.norm.as_str()).collect();

    if let Some(closed) = reply::lookup(&words) {
        return match closed {
            Closed::Reply(r) => L0Result::Reply(r),
            Closed::Option(n) => L0Result::ListPick(n),
            Closed::Badge(n) => L0Result::Badge(n),
            Closed::Number(n) if ctx.list_pending => L0Result::ListPick(n),
            Closed::Number(n) if ctx.badges_shown => L0Result::Badge(n),
            Closed::Number(n) => L0Result::Reply(Reply::Number(n)),
        };
    }

    let start = pattern::leading_carriers(&tokens);
    let end = pattern::before_trailing_carriers(&tokens, start);
    if ctx.repeatable {
        let said = words[start..end].join(" ");
        if AGAIN.contains(&said.as_str()) {
            return L0Result::Repeat(Repeat::Same);
        }
        if A_LITTLE_MORE.contains(&said.as_str()) {
            return L0Result::Repeat(Repeat::Half);
        }
    }
    let phrase = rules
        .phrases
        .get(&words.join(" "))
        .or_else(|| rules.phrases.get(&words[start..end].join(" ")));
    match phrase {
        Some(Some(skill)) => return plan(t, skill, Args::default(), rules, ctx),
        Some(None) => return L0Result::Miss,
        None => {}
    }

    let mut matches: Vec<(&Pattern, Reading)> = Vec::new();
    for pat in &rules.patterns {
        let Some(said) = pat.without_carriers(&tokens, start, end) else {
            continue;
        };
        if said.is_empty() {
            continue;
        }
        let reading = match pat.apply(said, t, aliases) {
            Outcome::NoMatch => continue,
            Outcome::Ambiguous => None,
            Outcome::Hit(args) => Some((&pat.skill, args)),
        };
        matches.push((pat, reading));
    }
    // One reading stands only if every other match reads the same (two patterns of one skill giving
    // the same arguments are one reading) or is clearly less specific. Any other double match is the
    // model's: L0 never picks between two readings.
    let clear = matches.iter().find(|(pat, reading)| {
        reading.is_some()
            && matches
                .iter()
                .all(|(other, theirs)| theirs == reading || pat.contains_fixed_words_of(other))
    });
    match clear {
        Some((_, Some((skill, args)))) => plan(t, skill, args.clone(), rules, ctx),
        _ => L0Result::Miss,
    }
}

/// A matching pattern's skill and arguments; `None` when the pattern itself is ambiguous.
type Reading<'a> = Option<(&'a SkillId, Args)>;

/// The plan for the skill the tables chose. Without the bridge a skill that needs it is a miss, not
/// the next best match: "youtube pe lofi chalao" must not launch a game called "youtube pe lofi".
fn plan(t: &Transcript, skill: &SkillId, args: Args, rules: &Rules, ctx: &Context) -> L0Result {
    if !ctx.bridge && rules.site_skills.contains(skill) {
        return L0Result::Miss;
    }
    L0Result::Plan(Plan {
        source: PlanSource::L0,
        lines: vec![PlanLine {
            skill: skill.clone(),
            args,
            refs: Vec::new(),
        }],
        transcript: t.clone(),
        list_version: None,
        wants_draft: false,
    })
}

#[cfg(test)]
mod tests;
