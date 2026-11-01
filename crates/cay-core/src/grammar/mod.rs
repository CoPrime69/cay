//! Route lines: the GBNF grammar that constrains the router model's output, built from the skill
//! manifests per request, and the parser that turns a returned line into a [`Plan`]
//! (docs/architecture.md, "Route lines").
//!
//! [`build`] and [`parse_plan`] read the same [`Request`] and share the rules below (which skills a
//! request admits, which plan shapes it allows, what each argument kind looks like), so a line the
//! grammar lets the model emit parses, with one exception: the grammar cannot order a span's two
//! ends, so a backward span such as `5-3` passes the grammar and the parser refuses it.
//!
//! [`Plan`]: cay_skill_api::plan::Plan

mod build;
mod parse;

pub use build::build;
pub(crate) use parse::natural;
pub use parse::{ParseError, parse_plan};

use std::time::SystemTime;

use cay_skill_api::ids::ID_ALPHABET;
use cay_skill_api::manifest::{ArgKind, Manifest, ManifestSet, Route};
use cay_skill_api::skill::ElementList;
use cay_skill_api::text::Transcript;

/// The generic click skill, the only one a [`Mode::Click`] request allows.
const CLICK: &str = "click";
/// The one-step skill for apps Cay has no adapter for; its line carries actions, not arguments.
const STEP: &str = "t16.step";
/// Skills whose id starts with this wrap the next plan line, which runs when they fire.
const TRIGGER_PREFIX: &str = "trigger.";
/// Actions per `t16.step` line in a [`Mode::Route`] request.
const ROUTE_STEP_ACTIONS: u8 = 2;

/// What one router call may emit, and what its line is read against. One value builds the grammar
/// and parses the reply, so the two cannot disagree on the request.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The command; word positions in the line run from 1 to its word count.
    pub transcript: &'a Transcript,
    /// The current element list. Without one (or with an empty one), skills that need an element
    /// are left out, an optional element argument cannot be given, and a `t16.step` line can only
    /// press Enter or scroll.
    pub list: Option<&'a ElementList>,
    pub mode: Mode,
    /// Chrome's bridge for the task's profile is connected. Without it, skills that act on a site
    /// through Chrome, and composites with such a step, are left out.
    pub bridge: bool,
    /// Resolves a clock time (`at 18:30`) to the next such moment.
    pub now: LocalNow,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Any admitted skill; `chain` allows plans of 2-3 lines, `triggers` a trigger line and the
    /// line it wraps.
    Route { chain: bool, triggers: bool },
    /// One `click` line on the current list.
    Click,
    /// One `t16.step` line of 1 to `max_actions` actions (at least 1) on the current list.
    Step { max_actions: u8 },
}

/// The local clock when the line is read: UTC now and the local offset from UTC in seconds.
/// A clock time resolves to its next occurrence at this offset; a daylight-saving change before
/// then is not accounted for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LocalNow {
    pub utc: SystemTime,
    pub offset_s: i32,
}

/// The part a line plays in its plan.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// The last line: any skill but a trigger.
    Last,
    /// A line another follows: a chainable skill that is not a trigger.
    Chain,
    /// A trigger, always the second-to-last line.
    Trigger,
    /// The line a trigger wraps, always the last: a `trigger_ok` skill.
    Wrapped,
}

impl Class {
    fn fits(self, m: &Manifest, set: &ManifestSet) -> bool {
        let trigger = is_trigger(m);
        match self {
            Class::Last => !trigger,
            Class::Chain => !trigger && m.is_chainable(set),
            Class::Trigger => trigger,
            Class::Wrapped => !trigger && m.trigger_ok,
        }
    }
}

/// The plan shapes a mode allows, as the class of each line in order. A plan of 2-3 lines needs a
/// chainable first line, and a trigger is followed by exactly the one line it wraps.
fn shapes(mode: Mode) -> Vec<&'static [Class]> {
    use Class::{Chain, Last, Trigger, Wrapped};
    let Mode::Route { chain, triggers } = mode else {
        return vec![&[Last]];
    };
    let mut out: Vec<&'static [Class]> = vec![&[Last]];
    if chain {
        out.extend([&[Chain, Last][..], &[Chain, Chain, Last]]);
    }
    if triggers {
        out.push(&[Trigger, Wrapped]);
    }
    if chain && triggers {
        out.push(&[Chain, Trigger, Wrapped]);
    }
    out
}

fn is_trigger(m: &Manifest) -> bool {
    m.id.0.starts_with(TRIGGER_PREFIX)
}

/// The current list's element ids as indexes into the id alphabet, sorted, without duplicates. An
/// id outside the alphabet is left out: the grammar could not name it.
fn elem_ids(req: &Request) -> Vec<u8> {
    let mut ids: Vec<u8> = req
        .list
        .map(|l| l.elems.iter().map(|e| e.id.0.0).collect())
        .unwrap_or_default();
    ids.retain(|&i| usize::from(i) < ID_ALPHABET.len());
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn has_list(req: &Request) -> bool {
    !elem_ids(req).is_empty()
}

/// May this request's lines name this skill at all? Position rules (refs) come on top. Only the
/// request's mode, its element ids and the bridge decide; page text never does.
fn admits(m: &Manifest, set: &ManifestSet, req: &Request) -> bool {
    let id = &*m.id.0;
    let needs_list = m
        .args
        .iter()
        .any(|(_, a)| a.kind == ArgKind::Elem && !a.optional);
    let mode_ok = match req.mode {
        Mode::Route { .. } => true,
        Mode::Click => id == CLICK,
        Mode::Step { .. } => id == STEP,
    };
    mode_ok && (!needs_list || has_list(req)) && (req.bridge || !needs_bridge(m, set))
}

/// Whether a skill acts on a site through Chrome, itself or through a composite's step, so it can
/// run only with the bridge connected. The rules router asks the same question.
pub(crate) fn needs_bridge(m: &Manifest, set: &ManifestSet) -> bool {
    let on_site = |m: &Manifest| m.route == Route::Extension;
    on_site(m)
        || m.steps
            .iter()
            .any(|s| set.get(&s.skill.0).is_some_and(on_site))
}

fn max_actions(mode: Mode) -> u8 {
    match mode {
        Mode::Step { max_actions } => max_actions.max(1),
        _ => ROUTE_STEP_ACTIONS,
    }
}

/// Does `>` end this skill's line? Only for a drafting skill whose `text` span is given.
fn drafts(m: &Manifest) -> bool {
    m.drafts && m.arg("text").is_some_and(|a| a.kind == ArgKind::Span)
}

/// An int argument's bounds: the manifest's, else from 0 (or the max, if below 0) to 999 (or the
/// min, if above 999). The rules router reads an int against the same bounds.
pub(crate) fn int_bounds(min: Option<i64>, max: Option<i64>) -> (i64, i64) {
    let lo = min.unwrap_or_else(|| max.map_or(0, |m| m.min(0)));
    (lo, max.unwrap_or(lo.max(999)))
}

/// The digits a duration's number may have (`30m`, `120m`), so the value cannot overflow.
const DUR_DIGITS: usize = 3;
