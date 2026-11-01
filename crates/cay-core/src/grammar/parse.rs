//! Reading a route line back into a [`Plan`], with every argument's provenance.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::{ElemId, ShortId};
use cay_skill_api::manifest::{ArgKind, ArgName, ArgSpec, Manifest, ManifestSet};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::text::{Transcript, WordSpan};

use super::{
    DUR_DIGITS, LocalNow, Request, STEP, admits, drafts, elem_ids, int_bounds, max_actions, shapes,
};

/// Why a reply is not a plan. Lines count from 0, as references do. No variant carries the
/// reply's text, so an error can be logged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// The router emitted `-`: no skill fits.
    NoSkill,
    /// Not 1-3 non-empty lines.
    Lines,
    /// No skill this request admits has the line's short id.
    Skill { line: usize },
    /// The fields do not fit the skill's arguments (or its actions) at this position.
    Fields { line: usize },
    /// `>` ends a line that is not the last, or a skill that does not draft.
    Draft { line: usize },
    /// The lines' skills are not in an order a plan allows (a send followed by a line, a trigger
    /// not followed by exactly one `trigger_ok` line).
    Order,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::NoSkill => f.write_str("the router chose no skill"),
            ParseError::Lines => f.write_str("a plan has 1 to 3 non-empty lines"),
            ParseError::Skill { line } => {
                write!(f, "line {line}: no skill this request allows has that id")
            }
            ParseError::Fields { line } => {
                write!(
                    f,
                    "line {line}: the fields do not fit the skill's arguments"
                )
            }
            ParseError::Draft { line } => {
                write!(
                    f,
                    "line {line}: '>' ends only the last line of a drafting skill"
                )
            }
            ParseError::Order => f.write_str("the lines are not in an order a plan allows"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Reads the router's reply (one optional trailing newline allowed) against the request its
/// grammar was built from, under the same rules.
///
/// Arguments carry their provenance: a span (a `name`, a `span` or a negated flag) is the
/// transcript's words as [`ArgValue::Text`] with [`ArgProvenance::Transcript`] of that span; a
/// reference is [`ArgValue::Ref`] with [`ArgProvenance::Ref`] of the same line, and is also listed
/// in [`PlanLine::refs`]; an element is [`ArgValue::Elem`] with [`ArgProvenance::AppList`] of the
/// element list, so it never passes as words the user gave; an enum value, int, duration or switch
/// flag (the flag as its own name in [`ArgValue::Flag`]) comes from the router's reading of the
/// whole command, so its provenance is the transcript span of every word. Where leaving out
/// different optional arguments would fit the same fields, each field goes to the earliest
/// argument that can take it.
///
/// A `t16.step` line has no manifest arguments; action `n` (from 1) is `act<n>` (`click`, `type`,
/// `enter`, `scroll_up` or `scroll_down` as an enum value), with `elem<n>` for a click or type and
/// `text<n>` for the words typed.
pub fn parse_plan(
    text: &str,
    set: &ManifestSet,
    req: &Request,
    source: PlanSource,
) -> Result<Plan, ParseError> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body == "-" {
        return Err(ParseError::NoSkill);
    }
    let raw: Vec<&str> = body.split('\n').collect();
    if raw.len() > 3 || raw.iter().any(|l| l.is_empty()) {
        return Err(ParseError::Lines);
    }
    let reader = Reader::new(req)?;
    let mut lines = Vec::with_capacity(raw.len());
    let mut skills = Vec::with_capacity(raw.len());
    let mut wants_draft = false;
    for (pos, raw_line) in raw.iter().enumerate() {
        let (line, draft) = match raw_line.strip_suffix('>') {
            Some(l) => (l, true),
            None => (*raw_line, false),
        };
        let mut chars = line.chars();
        let short = chars.next();
        let rest = chars.as_str();
        let m = set
            .iter()
            .find(|m| Some(m.short) == short && admits(m, set, req))
            .ok_or(ParseError::Skill { line: pos })?;
        if draft && (pos + 1 != raw.len() || !drafts(m)) {
            return Err(ParseError::Draft { line: pos });
        }
        let fields: Vec<&str> = match rest {
            "" => Vec::new(),
            _ => rest
                .strip_prefix('|')
                .ok_or(ParseError::Fields { line: pos })?
                .split('|')
                .collect(),
        };
        let parsed = if *m.id.0 == *STEP {
            reader.actions(&fields, max_actions(req.mode))
        } else {
            reader.args(m, &fields, pos, draft)
        };
        let (args, refs) = parsed.ok_or(ParseError::Fields { line: pos })?;
        lines.push(PlanLine {
            skill: m.id.clone(),
            args: Args(args),
            refs,
        });
        skills.push(m);
        wants_draft = draft;
    }
    let fits = |shape: &&[super::Class]| {
        shape.len() == skills.len() && shape.iter().zip(&skills).all(|(c, m)| c.fits(m, set))
    };
    if !shapes(req.mode).iter().any(fits) {
        return Err(ParseError::Order);
    }
    let uses_list = lines.iter().any(|l| {
        l.args
            .0
            .values()
            .any(|a| matches!(a.value(), ArgValue::Elem(..)))
    });
    Ok(Plan {
        source,
        lines,
        transcript: req.transcript.clone(),
        list_version: req.list.filter(|_| uses_list).map(|l| l.version),
        wants_draft,
    })
}

type Fields = (BTreeMap<ArgName, Arg>, Vec<(ArgName, usize)>);

/// The [`ArgProvenance::AppList`] name of an element: an item of the list Cay read, which the page
/// labels, so it never passes as the user's own words.
const ELEMENTS: &str = "elements";

struct Reader<'a> {
    req: &'a Request<'a>,
    t: &'a Transcript,
    /// Every word, the provenance of a field that is not a span.
    whole: WordSpan,
    elems: Vec<u8>,
}

impl<'a> Reader<'a> {
    fn new(req: &'a Request<'a>) -> Result<Self, ParseError> {
        let t = req.transcript;
        let whole = u16::try_from(t.words.len())
            .ok()
            .and_then(|n| t.span(1, n))
            .ok_or(ParseError::Skill { line: 0 })?;
        Ok(Reader {
            req,
            t,
            whole,
            elems: elem_ids(req),
        })
    }

    /// The first reading that gives every field to an argument, in order, skipping only optional
    /// arguments, and taking a field before skipping. With `draft`, `text` must be given.
    fn args(&self, m: &Manifest, fields: &[&str], pos: usize, draft: bool) -> Option<Fields> {
        let mut out = Vec::new();
        self.assign(&m.args, fields, pos, draft, &mut out).then(|| {
            let refs = out
                .iter()
                .filter_map(|(n, a): &(ArgName, Arg)| match a.value() {
                    ArgValue::Ref(line) => Some((n.clone(), *line)),
                    _ => None,
                })
                .collect();
            (out.into_iter().collect(), refs)
        })
    }

    fn assign(
        &self,
        args: &[(ArgName, ArgSpec)],
        fields: &[&str],
        pos: usize,
        draft: bool,
        out: &mut Vec<(ArgName, Arg)>,
    ) -> bool {
        let Some(((name, spec), rest)) = args.split_first() else {
            return fields.is_empty();
        };
        if let Some((field, more)) = fields.split_first()
            && let Some(arg) = self.value(name, spec, field, pos)
        {
            out.push((name.clone(), arg));
            if self.assign(rest, more, pos, draft, out) {
                return true;
            }
            out.pop();
        }
        let skippable = spec.optional && !(draft && &**name == "text");
        skippable && self.assign(rest, fields, pos, draft, out)
    }

    fn value(&self, name: &str, spec: &ArgSpec, f: &str, pos: usize) -> Option<Arg> {
        let whole = ArgProvenance::Transcript(self.whole);
        match spec.kind {
            ArgKind::Span | ArgKind::Name => self.text(f),
            ArgKind::Flag if f == name => Arg::new(ArgValue::Flag(name.into()), whole),
            ArgKind::Flag => self.text(f.strip_prefix('-')?),
            ArgKind::Enum => {
                let values = spec.values.as_deref().unwrap_or_default();
                values
                    .iter()
                    .any(|v| v == f)
                    .then(|| Arg::new(ArgValue::Enum(f.into()), whole))?
            }
            ArgKind::Elem => self.elem(f),
            ArgKind::Int => {
                let (lo, hi) = int_bounds(spec.min, spec.max);
                let n = int(f).filter(|n| (lo..=hi).contains(n))?;
                Arg::new(ArgValue::Int(n), whole)
            }
            ArgKind::Dur => {
                let v = match f.strip_prefix("at ") {
                    Some(clock) => ArgValue::At(next_at(self.req.now, clock)?),
                    None => ArgValue::Dur(dur(f)?),
                };
                Arg::new(v, whole)
            }
            ArgKind::Ref => {
                let line = usize::from(single_digit(f.strip_prefix('$')?)?);
                (line < pos).then(|| Arg::new(ArgValue::Ref(line), ArgProvenance::Ref { line }))?
            }
        }
    }

    /// A word span, as its words.
    fn text(&self, f: &str) -> Option<Arg> {
        let (a, b) = f.split_once('-').unwrap_or((f, f));
        let span = self.t.span(word(a)?, word(b)?)?;
        let words = &self.t.words[usize::from(span.from()) - 1..usize::from(span.to())];
        let text = words
            .iter()
            .map(|w| w.w.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        Arg::new(ArgValue::Text(text), ArgProvenance::Transcript(span))
    }

    fn elem(&self, f: &str) -> Option<Arg> {
        let mut chars = f.chars();
        let id = ShortId::parse(chars.next()?)?;
        if !chars.as_str().is_empty() || self.elems.binary_search(&id.0).is_err() {
            return None;
        }
        let version = self.req.list?.version;
        let list = ArgProvenance::AppList {
            list: ELEMENTS.into(),
        };
        Arg::new(ArgValue::Elem(ElemId(id), version), list)
    }

    /// `t16.step` actions: `k<id>` click, `t<id>` then a span (type), `e` Enter, `su`/`sd` scroll.
    fn actions(&self, fields: &[&str], max: u8) -> Option<Fields> {
        let whole = || ArgProvenance::Transcript(self.whole);
        let mut args = BTreeMap::new();
        let mut put = |name: String, arg: Option<Arg>| -> Option<()> {
            args.insert(ArgName::from(name), arg?);
            Some(())
        };
        let mut n = 0;
        let mut k = 0;
        while k < fields.len() {
            n += 1;
            let f = fields[k];
            let op = match f {
                "e" => "enter",
                "su" => "scroll_up",
                "sd" => "scroll_down",
                _ => {
                    let (op, id) = match f.strip_prefix('k') {
                        Some(id) => ("click", id),
                        None => ("type", f.strip_prefix('t')?),
                    };
                    put(format!("elem{n}"), self.elem(id))?;
                    if op == "type" {
                        k += 1;
                        put(format!("text{n}"), self.text(fields.get(k)?))?;
                    }
                    op
                }
            };
            put(
                format!("act{n}"),
                Arg::new(ArgValue::Enum(op.into()), whole()),
            )?;
            k += 1;
        }
        (1..=usize::from(max))
            .contains(&n)
            .then(|| (args, Vec::new()))
    }
}

/// Digits only, without a leading zero (but `0` itself).
pub(crate) fn natural(s: &str) -> Option<u64> {
    let ok =
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().ok()).flatten()
}

/// A word position: from 1, written as the grammar writes it.
fn word(s: &str) -> Option<u16> {
    natural(s).and_then(|n| u16::try_from(n).ok())
}

fn single_digit(s: &str) -> Option<u8> {
    match s.as_bytes() {
        [d @ b'0'..=b'9'] => Some(d - b'0'),
        _ => None,
    }
}

/// An int: a natural, or `-` and a natural above 0.
fn int(s: &str) -> Option<i64> {
    match s.strip_prefix('-') {
        Some(m) => natural(m)
            .filter(|&n| n > 0)
            .and_then(|n| 0i64.checked_sub_unsigned(n)),
        None => natural(s).and_then(|n| i64::try_from(n).ok()),
    }
}

/// `30m`, `1h`, `3d`: a number of up to three digits from 1, then the unit.
fn dur(s: &str) -> Option<Duration> {
    let unit = match s.as_bytes().last()? {
        b'm' => 60,
        b'h' => 3600,
        b'd' => 86_400,
        _ => return None,
    };
    let digits = &s[..s.len() - 1];
    let n = natural(digits).filter(|&n| n > 0 && digits.len() <= DUR_DIGITS)?;
    Some(Duration::from_secs(n * unit))
}

/// The next moment the local clock reads `HH:MM` (00:00 to 23:59), after `now`.
fn next_at(now: LocalNow, clock: &str) -> Option<SystemTime> {
    let [h1, h2, b':', m1, m2] = *clock.as_bytes() else {
        return None;
    };
    let digit = |d: u8| d.is_ascii_digit().then(|| i64::from(d - b'0'));
    let (hour, minute) = (digit(h1)? * 10 + digit(h2)?, digit(m1)? * 10 + digit(m2)?);
    if hour > 23 || minute > 59 {
        return None;
    }
    let utc = now
        .utc
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0));
    let local = utc + i64::from(now.offset_s);
    let mut target = local - local.rem_euclid(86_400) + hour * 3600 + minute * 60;
    if target <= local {
        target += 86_400;
    }
    let secs = u64::try_from(target - i64::from(now.offset_s)).unwrap_or(0);
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}
