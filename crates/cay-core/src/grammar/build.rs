//! The GBNF text for one request, in the dialect llama-server's `grammar` field reads.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use cay_skill_api::ids::ID_ALPHABET;
use cay_skill_api::manifest::{ArgKind, ArgSpec, Manifest, ManifestSet};

use super::{
    Class, DUR_DIGITS, Mode, Request, STEP, admits, drafts, elem_ids, has_list, int_bounds,
    max_actions, shapes,
};

/// The grammar for one request: the `-` line, or a plan of the shapes its mode allows, each line
/// a skill the request admits with exactly its arguments in manifest order.
///
/// Rules are written once and shared: one per skill (one per position for a skill that takes a
/// reference, since `$n` must name an earlier line), one per line class and position, and one each
/// for word positions, durations, element ids and each int range used. The element ids are one
/// character class, so a 60-id list costs a few bytes.
pub fn build(set: &ManifestSet, req: &Request) -> String {
    let words = req.transcript.words.len();
    if words == 0 {
        return "root ::= \"-\" \"\\n\"?\n".into();
    }
    let mut g = Gbnf::new(set, req);
    let mut plans = vec!["\"-\"".to_string()];
    'shape: for shape in shapes(req.mode) {
        let mut lines = Vec::new();
        for (pos, &class) in shape.iter().enumerate() {
            match g.group(pos, class) {
                Some(rule) => lines.push(rule),
                None => continue 'shape,
            }
        }
        plans.push(lines.join(" \"\\n\" "));
    }
    let mut out = format!("root ::= ( {} ) \"\\n\"?\n", plans.join(" | "));
    g.finish(words, &mut out);
    out
}

struct Gbnf<'a> {
    set: &'a ManifestSet,
    req: &'a Request<'a>,
    /// Rules in the order they were made, after `root`.
    rules: Vec<(String, String)>,
    /// Body -> name, so a rule that would repeat another is the other.
    by_body: HashMap<String, String>,
    ints: BTreeMap<(i64, i64), String>,
    span: bool,
    dur: bool,
    elem: bool,
    act: bool,
}

impl<'a> Gbnf<'a> {
    fn new(set: &'a ManifestSet, req: &'a Request<'a>) -> Self {
        Gbnf {
            set,
            req,
            rules: Vec::new(),
            by_body: HashMap::new(),
            ints: BTreeMap::new(),
            span: false,
            dur: false,
            elem: false,
            act: false,
        }
    }

    /// The name of a rule with this body: an existing one with the same body, else `name`, or
    /// `name-<n>` when `name` is taken.
    fn rule(&mut self, name: String, body: String) -> String {
        if let Some(existing) = self.by_body.get(&body) {
            return existing.clone();
        }
        let taken = |n: &str, rules: &[(String, String)]| rules.iter().any(|(r, _)| r == n);
        let mut unique = name.clone();
        let mut n = 1;
        while taken(&unique, &self.rules) {
            unique = format!("{name}-{n}");
            n += 1;
        }
        self.by_body.insert(body.clone(), unique.clone());
        self.rules.push((unique.clone(), body));
        unique
    }

    /// The lines of one class at one position, or `None` when no admitted skill fits there.
    fn group(&mut self, pos: usize, class: Class) -> Option<String> {
        let mut items = Vec::new();
        // The last line is any chainable line or any other non-trigger line: reuse the chainable group.
        let factor =
            class == Class::Last && matches!(self.req.mode, Mode::Route { chain: true, .. });
        if factor && let Some(chain) = self.group(pos, Class::Chain) {
            items.push(chain);
        }
        let set = self.set;
        for m in set.iter() {
            if !admits(m, set, self.req)
                || !class.fits(m, set)
                || (factor && Class::Chain.fits(m, set))
            {
                continue;
            }
            if let Some(rule) = self.skill(m, pos) {
                items.push(rule);
            }
        }
        match items.len() {
            0 => None,
            1 => items.pop(),
            _ => {
                let tag = match class {
                    Class::Last => 'l',
                    Class::Chain => 'c',
                    Class::Trigger => 't',
                    Class::Wrapped => 'w',
                };
                Some(self.rule(format!("{tag}{pos}"), items.join(" | ")))
            }
        }
    }

    /// The rule for one skill's line at a position, or `None` when it cannot be there (it needs a
    /// reference and nothing comes before it).
    fn skill(&mut self, m: &Manifest, pos: usize) -> Option<String> {
        let short = m.short;
        let body = if *m.id.0 == *STEP {
            self.act = true;
            let more = " ( \"|\" act )?".repeat(usize::from(max_actions(self.req.mode)) - 1);
            format!("\"{short}|\" act{more}")
        } else {
            let mut fields = Vec::new();
            for (name, spec) in &m.args {
                if let Some(piece) = self.field(name, spec, pos) {
                    fields.push((spec.optional, &**name == "text", piece));
                } else if !spec.optional {
                    return None;
                }
            }
            let line = |text_required: bool| {
                let mut out = format!("\"{short}");
                let mut open = true;
                for (optional, is_text, piece) in &fields {
                    let required = !optional || (text_required && *is_text);
                    if open {
                        open = false;
                        if required {
                            let _ = write!(out, "|\" {piece}");
                            continue;
                        }
                        out.push('"');
                    }
                    if required {
                        let _ = write!(out, " \"|\" {piece}");
                    } else {
                        let _ = write!(out, " ( \"|\" {piece} )?");
                    }
                }
                if open {
                    out.push('"');
                }
                out
            };
            match m.arg("text") {
                // `>` asks for a draft from the text given, so it needs the text.
                Some(text) if drafts(m) && text.optional => {
                    format!("{} | {} \">\"", line(false), line(true))
                }
                Some(_) if drafts(m) => format!("{} \">\"?", line(false)),
                _ => line(false),
            }
        };
        Some(self.rule(format!("s{short}"), body))
    }

    /// One argument's field, or `None` when this request cannot give it here.
    fn field(&mut self, name: &str, spec: &ArgSpec, pos: usize) -> Option<String> {
        Some(match spec.kind {
            ArgKind::Span | ArgKind::Name => self.span(),
            ArgKind::Flag => format!("( \"-\" {} | {} )", self.span(), quote(name)),
            ArgKind::Enum => {
                let values = spec.values.as_deref().unwrap_or_default();
                let alts: Vec<String> = values.iter().map(|v| quote(v)).collect();
                format!("( {} )", alts.join(" | "))
            }
            ArgKind::Elem if has_list(self.req) => {
                self.elem = true;
                "elem".into()
            }
            ArgKind::Elem => return None,
            ArgKind::Int => {
                let bounds = int_bounds(spec.min, spec.max);
                let next = format!("int{}", self.ints.len() + 1);
                self.ints.entry(bounds).or_insert(next).clone()
            }
            ArgKind::Dur => {
                self.dur = true;
                "dur".into()
            }
            ArgKind::Ref => match pos {
                0 => return None,
                1 => "\"$0\"".into(),
                _ => format!("\"$\" [0-{}]", pos - 1),
            },
        })
    }

    fn span(&mut self) -> String {
        self.span = true;
        "span".into()
    }

    /// Appends the rules made so far and the shared ones they use.
    fn finish(mut self, words: usize, out: &mut String) {
        if self.act && has_list(self.req) {
            self.span = true;
            self.elem = true;
        }
        let mut shared = Vec::new();
        if self.act {
            let on_elems = if self.elem {
                "\"k\" elem | \"t\" elem \"|\" span | "
            } else {
                ""
            };
            shared.push(("act".into(), format!("{on_elems}\"e\" | \"s\" [ud]")));
        }
        if self.span {
            shared.push(("span".into(), "wn ( \"-\" wn )?".into()));
            let top = i64::try_from(words).unwrap_or(i64::MAX);
            shared.push(("wn".into(), number_range(1, top)));
        }
        if self.elem {
            shared.push(("elem".into(), elem_class(&elem_ids(self.req))));
        }
        if self.dur {
            let digits = " [0-9]?".repeat(DUR_DIGITS - 1);
            let clock = "\"at \" ( [01] [0-9] | \"2\" [0-3] ) \":\" [0-5] [0-9]";
            shared.push(("dur".into(), format!("[1-9]{digits} [mhd] | {clock}")));
        }
        for (&(lo, hi), name) in &self.ints {
            shared.push((name.clone(), number_range(lo, hi)));
        }
        self.rules.extend(shared);
        for (name, body) in &self.rules {
            let _ = writeln!(out, "{name} ::= {body}");
        }
    }
}

/// A GBNF string literal.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A character class of the ids (indexes into the id alphabet, sorted), with runs as ranges. A run
/// breaks where the alphabet leaves ASCII order: after `9` and after `z`.
fn elem_class(ids: &[u8]) -> String {
    let symbol = |i: u8| char::from(ID_ALPHABET[usize::from(i)]);
    let mut out = String::from("[");
    let mut k = 0;
    while k < ids.len() {
        let start = ids[k];
        while k + 1 < ids.len() && ids[k + 1] == ids[k] + 1 && !matches!(ids[k], 9 | 35) {
            k += 1;
        }
        out.push(symbol(start));
        if ids[k] != start {
            if ids[k] > start + 1 {
                out.push('-');
            }
            out.push(symbol(ids[k]));
        }
        k += 1;
    }
    out.push(']');
    out
}

/// Alternatives matching exactly the decimal numbers `lo..=hi`, written without leading zeros and
/// with `-` before a negative one.
fn number_range(lo: i64, hi: i64) -> String {
    let mut alts = Vec::new();
    if lo < 0 {
        let least = if hi < 0 { hi.unsigned_abs() } else { 1 };
        let mut negative = Vec::new();
        naturals(least, lo.unsigned_abs(), &mut negative);
        alts.extend(negative.into_iter().map(|a| format!("\"-\" {a}")));
    }
    if hi >= 0 {
        naturals(lo.max(0).unsigned_abs(), hi.unsigned_abs(), &mut alts);
    }
    alts.join(" | ")
}

fn naturals(lo: u64, hi: u64, out: &mut Vec<String>) {
    let mut start = lo;
    while start <= hi {
        let width = start.to_string().len();
        let widest = u32::try_from(width)
            .ok()
            .and_then(|w| 10u64.checked_pow(w))
            .map_or(u64::MAX, |p| p - 1);
        let end = hi.min(widest);
        same_width(&start.to_string(), &end.to_string(), Vec::new(), out);
        match end.checked_add(1) {
            Some(next) => start = next,
            None => break,
        }
    }
}

/// Alternatives for the digit strings `a..=b` of one width (`a <= b`), after `prefix`.
fn same_width(a: &str, b: &str, prefix: Vec<String>, out: &mut Vec<String>) {
    let (Some(fa), Some(fb)) = (a.bytes().next(), b.bytes().next()) else {
        out.push(prefix.join(" "));
        return;
    };
    let (ra, rb) = (&a[1..], &b[1..]);
    let with = |piece: String| {
        let mut p = prefix.clone();
        match p.last_mut() {
            // Two literals in a row are one: "1" "0" is "10".
            Some(last) if last.ends_with('"') && piece.starts_with('"') => {
                last.pop();
                last.push_str(&piece[1..]);
            }
            _ => p.push(piece),
        }
        p
    };
    let digit = |d: u8| format!("\"{}\"", char::from(d));
    if fa == fb {
        return same_width(ra, rb, with(digit(fa)), out);
    }
    let rest = ra.len();
    let low_whole = ra.bytes().all(|c| c == b'0');
    let high_whole = rb.bytes().all(|c| c == b'9');
    let (mut first, mut last) = (fa, fb);
    if !low_whole {
        same_width(ra, &"9".repeat(rest), with(digit(fa)), out);
        first += 1;
    }
    if !high_whole {
        last -= 1;
    }
    if first <= last {
        let class = if first == last {
            digit(first)
        } else {
            format!("[{}-{}]", char::from(first), char::from(last))
        };
        let mut p = with(class);
        p.extend(std::iter::repeat_n("[0-9]".to_string(), rest));
        out.push(p.join(" "));
    }
    if !high_whole {
        same_width(&"0".repeat(rest), rb, with(digit(fb)), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_ranges_are_compact() {
        assert_eq!(number_range(1, 9), "[1-9]");
        assert_eq!(number_range(1, 1), "\"1\"");
        assert_eq!(number_range(0, 100), "[0-9] | [1-9] [0-9] | \"100\"");
        assert_eq!(number_range(1, 30), "[1-9] | [1-2] [0-9] | \"30\"");
        assert_eq!(
            number_range(15, 42),
            "\"1\" [5-9] | [2-3] [0-9] | \"4\" [0-2]"
        );
        assert_eq!(number_range(-3, 2), "\"-\" [1-3] | [0-2]");
        assert_eq!(number_range(-20, -10), "\"-\" \"1\" [0-9] | \"-\" \"20\"");
    }

    #[test]
    fn element_ids_are_one_class_with_ranges() {
        assert_eq!(elem_class(&[10, 11, 12]), "[a-c]");
        assert_eq!(elem_class(&[10, 11]), "[ab]");
        assert_eq!(elem_class(&[10, 12]), "[ac]");
        assert_eq!(elem_class(&(0..62).collect::<Vec<_>>()), "[0-9a-zA-Z]");
        assert_eq!(elem_class(&(8..38).collect::<Vec<_>>()), "[89a-zAB]");
    }

    #[test]
    fn literals_are_escaped() {
        assert_eq!(quote("on"), "\"on\"");
        assert_eq!(quote("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
    }
}
