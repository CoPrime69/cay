//! Commands about files and folders in the user's own words, and several steps in one sentence: "go to
//! project A, delete its venv and zip it". It runs where the rules missed and reads the whole sentence
//! or nothing, so a sentence it does not know still goes to the model unchanged.
//!
//! It only finds the verbs and which words are whose: what a name means is the skills' to look up. Every
//! argument is the user's own words, or the output of an earlier step ("zip it and move it to
//! Documents"), and a delete never takes the latter.

use std::ops::Range;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::files::{describe, tells};
use cay_skill_api::ids::SkillId;
use cay_skill_api::manifest::{ArgKind, ManifestSet};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::text::Transcript;
use cay_skill_api::web::is_address;

use super::alias::Aliases;
use super::l0::{self, Context, L0Result, Rules};
use super::normalise::{Lexicon, normalise};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Go,
    Open,
    Find,
    Delete,
    Zip,
    Move,
    Copy,
    Rename,
    Make,
}

/// Said before what it acts on. Longer ones first, so "zip up the notes" is not "up the notes".
const FIRST: &[(&str, Act)] = &[
    ("make a zip of", Act::Zip),
    ("create a zip of", Act::Zip),
    ("make a copy of", Act::Copy),
    ("get rid of", Act::Delete),
    ("navigate to", Act::Go),
    ("throw away", Act::Delete),
    ("look for", Act::Find),
    ("where is", Act::Find),
    ("where are", Act::Find),
    ("go into", Act::Go),
    ("go to", Act::Go),
    ("zip up", Act::Zip),
    ("show me", Act::Open),
    ("open up", Act::Open),
    ("inside", Act::Go),
    ("in", Act::Go),
    ("open", Act::Open),
    ("show", Act::Open),
    ("find me", Act::Find),
    ("find", Act::Find),
    ("get me", Act::Find),
    ("fetch me", Act::Find),
    ("fetch", Act::Find),
    ("wheres", Act::Find),
    ("locate", Act::Find),
    ("delete", Act::Delete),
    ("remove", Act::Delete),
    ("trash", Act::Delete),
    ("recycle", Act::Delete),
    ("zip", Act::Zip),
    ("compress", Act::Zip),
    ("move", Act::Move),
    ("copy", Act::Copy),
    ("duplicate", Act::Copy),
    ("rename", Act::Rename),
    ("create", Act::Make),
    ("make", Act::Make),
];

/// Said after it, as in Hindi.
const LAST: &[(&str, Act)] = &[
    ("mein jao", Act::Go),
    ("pe jao", Act::Go),
    ("kholo", Act::Open),
    ("khol do", Act::Open),
    ("open karo", Act::Open),
    ("open kar do", Act::Open),
    ("dikhao", Act::Open),
    ("kahan hai", Act::Find),
    ("dhundo", Act::Find),
    ("dhundho", Act::Find),
    ("hata do", Act::Delete),
    ("hatao", Act::Delete),
    ("hata ke", Act::Delete),
    ("uda do", Act::Delete),
    ("delete karo", Act::Delete),
    ("delete kar do", Act::Delete),
    ("delete kar ke", Act::Delete),
    ("delete karke", Act::Delete),
    ("zip karo", Act::Zip),
    ("zip kar do", Act::Zip),
    ("zip bana do", Act::Zip),
    ("move karo", Act::Move),
    ("move kar do", Act::Move),
    ("daal do", Act::Move),
    ("daalo", Act::Move),
    ("copy karo", Act::Copy),
    ("copy kar do", Act::Copy),
    ("rename karo", Act::Rename),
    ("rename kar do", Act::Rename),
    ("banao", Act::Make),
    ("bana do", Act::Make),
];

const BEFORE: &[&str] = &[
    "please",
    "hey",
    "ok",
    "cay",
    "now",
    "also",
    "just",
    "first",
    "can you",
    "could you",
    "zara",
    "ab",
    "i want you to",
];
const AFTER: &[&str] = &["please", "now", "for me", "abhi", "too", "as well"];

const JOINS: &[&str] = &["and", "then", "aur", "phir"];

/// A sentence with one of these says when, or what not to do: neither is read here.
const NOT_HERE: &[&str] = &[
    "after", "before", "when", "while", "if", "until", "unless", "once", "jab", "agar", "pehle",
    "baad", "dont", "not", "never", "except", "without", "but", "mat", "nahi", "minutes", "hours",
];

/// Verbs of other commands. One in the words an act would take means the sentence goes on elsewhere.
const OTHER_VERBS: &[&str] = &[
    "paste",
    "type",
    "send",
    "play",
    "search",
    "click",
    "press",
    "turn",
    "launch",
    "read",
    "tell",
    "ask",
    "email",
    "message",
    "whatsapp",
    "upload",
    "download",
    "submit",
    "run",
    "install",
    "summarise",
    "summarize",
];

/// What is on the screen or on a site rather than on the disk.
const NOT_FILES: &[&str] = &[
    "window",
    "windows",
    "screen",
    "monitor",
    "display",
    "tab",
    "tabs",
    "link",
    "url",
    "text",
    "description",
    "selection",
    "message",
    "chat",
    "email",
    "mail",
    "video",
    "song",
    "page",
    "website",
    "site",
    "profile",
    "chrome",
    "browser",
    "youtube",
    "classroom",
    "claude",
    "gmail",
    "github",
    "instagram",
    "steam",
    "game",
    "button",
    "settings",
];

/// Words that say a file or a folder is meant.
const FILES: &[&str] = &[
    "folder",
    "folders",
    "file",
    "files",
    "project",
    "directory",
    "dir",
    "repo",
    "pdf",
    "pdfs",
    "zip",
    "venv",
    "desktop",
    "downloads",
    "documents",
    "projects",
    "screenshots",
    "document",
];
const PLACES: &[&str] = &["desktop", "downloads", "documents", "projects"];

const IT: &[&str] = &[
    "it", "them", "that", "this", "isko", "usko", "ise", "use", "isse",
];
const THERE: &[&str] = &[
    "there", "here", "wahan", "yahan", "usme", "isme", "usmein", "ismein",
];
const ITS: &[&str] = &[
    "its", "their", "iska", "iski", "iske", "uska", "uski", "uske",
];
const FILLER: &[&str] = &[
    "the", "my", "a", "an", "new", "ek", "naya", "mera", "meri", "whole", "entire",
];

/// The plan for a transcript the rules missed, or `None` to leave it to the model. `missed` is what they
/// said; a hit stands unless it took a folder's name for an app's.
pub fn plan(
    t: &Transcript,
    missed: &L0Result,
    rules: &Rules,
    aliases: &Aliases,
    set: &ManifestSet,
) -> Option<Plan> {
    if t.words.len() > usize::from(u16::MAX) {
        return None;
    }
    let s = Sentence::new(t, rules.lexicon());
    match missed {
        L0Result::Miss => {}
        L0Result::Plan(p)
            if p.lines.len() == 1
                && &*p.lines[0].skill.0 == "app.launch"
                && s.words.len() > 1
                && PLACES.contains(&&*s.words[s.words.len() - 1]) => {}
        _ => return None,
    }
    let clauses = s.clauses(rules, aliases, set)?;
    Build::new(t, &s).all(&clauses)
}

struct Sentence<'t> {
    t: &'t Transcript,
    /// Each word normalised; one with nothing left is empty.
    words: Vec<String>,
    /// Whether each word is the last before a comma or a full stop.
    ends: Vec<bool>,
    verbs_first: Vec<(Vec<String>, Act)>,
    verbs_last: Vec<(Vec<String>, Act)>,
}

struct Clause {
    act: Option<Act>,
    /// The words it acts on.
    what: Range<usize>,
    /// For a move or a copy, where to; for a rename, the new name; for a new folder, its name.
    to: Option<Range<usize>>,
    /// Another command, as the rules read it alone.
    other: Option<PlanLine>,
}

impl<'t> Sentence<'t> {
    fn new(t: &'t Transcript, lexicon: &Lexicon) -> Sentence<'t> {
        let table = |all: &[(&str, Act)]| {
            all.iter()
                .map(|(v, act)| (normalise(v, lexicon), *act))
                .collect()
        };
        Sentence {
            t,
            words: t
                .words
                .iter()
                .map(|w| normalise(&w.w, lexicon).join(" "))
                .collect(),
            ends: t
                .words
                .iter()
                .map(|w| w.w.ends_with([',', ';']) || (w.w.len() > 2 && w.w.ends_with('.')))
                .collect(),
            verbs_first: table(FIRST),
            verbs_last: table(LAST),
        }
    }

    fn has(&self, at: &Range<usize>, list: &[&str]) -> bool {
        self.words[at.clone()].iter().any(|w| list.contains(&&**w))
    }

    fn starts(&self, at: &Range<usize>, phrase: &[String]) -> bool {
        self.words[at.clone()].starts_with(phrase)
    }

    /// `at` without the words said around a command.
    fn bare(&self, mut at: Range<usize>) -> Range<usize> {
        let split = |p: &&str| p.split(' ').map(str::to_string).collect::<Vec<_>>();
        while let Some(p) = BEFORE.iter().map(&split).find(|p| self.starts(&at, p)) {
            at.start += p.len();
        }
        while let Some(p) = AFTER
            .iter()
            .map(&split)
            .find(|p| self.words[at.clone()].ends_with(p))
        {
            at.end -= p.len();
        }
        at
    }

    /// The sentence cut where a new command begins. Words after "and" or a comma that begin none are
    /// more of what the command before them names: "delete a, b and c".
    fn clauses(&self, rules: &Rules, aliases: &Aliases, set: &ManifestSet) -> Option<Vec<Clause>> {
        let all = 0..self.words.len();
        if all.is_empty() || self.has(&all, NOT_HERE) || all.clone().any(|i| self.is_site(i)) {
            return None;
        }
        let mut cuts: Vec<Range<usize>> = Vec::new();
        let mut from = 0;
        for i in 0..self.words.len() {
            let join = JOINS.contains(&&*self.words[i]) || self.words[i].is_empty();
            let verb_ends = self.verbs_last.iter().any(|(v, _)| {
                v.last().is_some_and(|w| w == "ke" || w == "karke")
                    && self.words[from..=i].ends_with(v)
            });
            if join {
                cuts.push(from..i);
                from = i + 1;
            } else if self.ends[i] || verb_ends {
                cuts.push(from..i + 1);
                from = i + 1;
            }
        }
        cuts.push(from..self.words.len());
        cuts.retain(|c| !c.is_empty());
        let cuts = cuts.into_iter().flat_map(|c| self.go_then(c));

        let mut spans: Vec<(Range<usize>, Option<Clause>)> = Vec::new();
        for cut in cuts {
            let alone = self.clause(cut.clone(), rules, aliases, set);
            match spans.last_mut() {
                Some((span, clause)) if alone.is_none() || clause.is_none() => {
                    // It begins a command nothing here can read, which is no more of a name.
                    if self.begins(&cut) {
                        return None;
                    }
                    *span = span.start..cut.end;
                    *clause = self.clause(span.clone(), rules, aliases, set);
                }
                _ => spans.push((cut, alone)),
            }
        }
        let clauses: Vec<Clause> = spans.into_iter().map(|(_, c)| c).collect::<Option<_>>()?;
        // With no file in it at all, the sentence is the model's.
        let ours = clauses.iter().any(|c| c.act.is_some());
        ours.then_some(clauses)
    }

    /// Whether a new command begins here, and not a folder's name: "and create ...", "and copy folder".
    fn begins(&self, cut: &Range<usize>) -> bool {
        let at = self.bare(cut.clone());
        let mut verbs = self.verbs_first.iter();
        verbs.any(|(v, act)| {
            let next = at.start + v.len();
            *act != Act::Go
                && self.starts(&at, v)
                && next < at.end
                && !self.has(&(next..next + 1), FILES)
        })
    }

    /// "In project A delete its venv" is two commands, and speech has no comma to say so.
    fn go_then(&self, cut: Range<usize>) -> Vec<Range<usize>> {
        let verb = |at: &Range<usize>| {
            let mut first = self.verbs_first.iter();
            first.find(|(v, _)| self.starts(at, v))
        };
        let Some((go, Act::Go)) = verb(&self.bare(cut.clone())) else {
            return vec![cut];
        };
        let from = self.bare(cut.clone()).start + go.len() + 1;
        // Not "go to the copy folder".
        let begins = |i: &usize| {
            verb(&(*i..cut.end)).is_some_and(|(v, act)| {
                let next = i + v.len();
                *act != Act::Go && next < cut.end && !self.has(&(next..next + 1), FILES)
            })
        };
        match (from..cut.end).find(begins) {
            Some(i) => vec![cut.start..i, i..cut.end],
            None => vec![cut],
        }
    }

    fn clause(
        &self,
        at: Range<usize>,
        rules: &Rules,
        aliases: &Aliases,
        set: &ManifestSet,
    ) -> Option<Clause> {
        let at = self.bare(at);
        let act = self.act(at.clone());
        // "open notepad" is an app's unless a file is named.
        let maybe_app = |c: &Clause| c.act == Some(Act::Open) && !self.names_files(&c.what);
        if act.as_ref().is_some_and(|c| !maybe_app(c)) {
            return act;
        }
        let Some(other) = self.other(at.clone(), rules, aliases, set) else {
            return act;
        };
        Some(Clause {
            act: None,
            what: at,
            to: None,
            other: Some(other),
        })
    }

    /// Whether word `i` is a web address. One with no path, such as "my.site", is one only where it is
    /// opened and nothing beside it calls it a file: "github.com", and not "the my.site folder".
    fn is_site(&self, i: usize) -> bool {
        let w = &self.t.words[i].w;
        if !is_address(w) {
            return false;
        }
        if w.contains('/') {
            return true;
        }
        let opens = |act: &Act| matches!(act, Act::Open | Act::Go);
        let before = |(v, act): &(Vec<String>, Act)| {
            opens(act) && v != &["in"] && v != &["inside"] && self.words[..i].ends_with(v)
        };
        let after =
            |(v, act): &(Vec<String>, Act)| opens(act) && self.words[i + 1..].starts_with(v);
        (self.verbs_first.iter().any(before) || self.verbs_last.iter().any(after))
            && !self.has(&(i + 1..(i + 2).min(self.words.len())), FILES)
    }

    /// Whether the words say a file or a folder is meant, by a noun, a path or an extension.
    fn names_files(&self, at: &Range<usize>) -> bool {
        let shaped = |w: &str| w.contains(['\\', '/']) || has_extension(w);
        let downloaded = || describe(&self.text(at)).is_some_and(|d| d.downloaded);
        self.has(at, FILES) || self.t.words[at.clone()].iter().any(|w| shaped(&w.w)) || downloaded()
    }

    fn text(&self, at: &Range<usize>) -> String {
        let words: Vec<&str> = self.t.words[at.clone()].iter().map(|w| &*w.w).collect();
        words.join(" ")
    }

    /// A verb of another command, and not "download" in "my download folder".
    fn other_verb(&self, at: &Range<usize>) -> bool {
        at.clone().any(|i| {
            let w = &*self.words[i];
            let folder = self.words.get(i + 1).is_some_and(|w| w == "folder");
            OTHER_VERBS.contains(&w) && !(w == "download" && (folder || self.came(i)))
        })
    }

    /// "Downloaded", which the lexicon may have cut short.
    fn came(&self, i: usize) -> bool {
        self.t.words[i].w.to_lowercase().starts_with("downloaded")
    }

    fn act(&self, at: Range<usize>) -> Option<Clause> {
        let last = |(v, _): &&(Vec<String>, Act)| self.words[at.clone()].ends_with(v);
        let last = self.verbs_last.iter().find(last);
        let hindi = last.is_some();
        let (act, what) = match last {
            Some((v, act)) => (*act, at.start..at.end - v.len()),
            None => {
                let mut first = self.verbs_first.iter();
                let (v, act) = first.find(|(v, _)| self.starts(&at, v))?;
                (*act, at.start + v.len()..at.end)
            }
        };
        let mut c = Clause {
            act: Some(act),
            what,
            to: None,
            other: None,
        };
        match act {
            Act::Make => {
                c.to = Some(self.new_name(c.what.clone(), hindi)?);
                return Some(c);
            }
            Act::Move | Act::Copy | Act::Rename if hindi => {
                // "X ko Y mein daalo", "X ko Y rename karo"
                if let Some(ko) = self.find(&c.what, &["ko"]) {
                    let mut to = ko + 1..c.what.end;
                    if self.has(&(to.end.saturating_sub(1)..to.end), &["mein", "pe", "par"]) {
                        to.end -= 1;
                    }
                    c.to = Some(to).filter(|r| !r.is_empty());
                    c.what.end = ko;
                }
            }
            Act::Move | Act::Copy | Act::Rename => {
                let joints: &[&str] = match act {
                    Act::Rename => &["to", "as"],
                    _ => &["to", "into"],
                };
                let joint = self.find(&c.what, joints).or_else(|| {
                    (act == Act::Move)
                        .then(|| self.find(&c.what, &["in"]))
                        .flatten()
                });
                let last = c.what.end.wrapping_sub(1);
                let there = act != Act::Rename
                    && c.what.len() > 1
                    && THERE.contains(&&*self.words[last])
                    && !["in", "from", "to"].contains(&&*self.words[last - 1]);
                if there {
                    // "move the pngs in downloads there"
                    c.to = Some(last..last + 1);
                    c.what.end = last;
                } else if let Some(i) = joint {
                    c.to = Some(i + 1..c.what.end);
                    c.what.end = i;
                }
            }
            _ if hindi && self.words[c.what.clone()].last().is_some_and(|w| w == "ko") => {
                c.what.end -= 1;
            }
            _ => {}
        }
        let needs_to = matches!(act, Act::Move | Act::Rename);
        // Hindi leaves "it" out: "venv hata do aur zip karo".
        if (c.what.is_empty() && !hindi) || (needs_to && c.to.as_ref().is_none_or(Range::is_empty))
        {
            return None;
        }
        let whole = c.what.start..c.to.as_ref().map_or(c.what.end, |t| t.end.max(c.what.end));
        if self.other_verb(&whole) {
            return None;
        }
        // "Copy the link", "move this window", "delete the message".
        if !self.names_files(&whole) && self.has(&whole, NOT_FILES) {
            return None;
        }
        // It tells of a file in words the skills can't follow, so it is no file's name either.
        let what = self.text(&c.what);
        if tells(&what) && describe(&what).is_none() {
            return None;
        }
        Some(c)
    }

    /// The last of `list` in `at`, with words on both sides of it.
    fn find(&self, at: &Range<usize>, list: &[&str]) -> Option<usize> {
        (at.start + 1..at.end.saturating_sub(1))
            .rev()
            .find(|i| list.contains(&&*self.words[*i]))
            .or_else(|| {
                // "isko documents" leaves one word after, and Hindi may drop the last.
                (at.len() >= 2 && list.contains(&&*self.words[at.end - 1])).then_some(at.end - 1)
            })
    }

    /// The name in "a new folder called X", "project X", "X naam ka folder".
    fn new_name(&self, at: Range<usize>, hindi: bool) -> Option<Range<usize>> {
        let kinds = ["folder", "project", "directory"];
        let mut at = at;
        while self.has(&(at.start..(at.start + 1).min(at.end)), FILLER) {
            at.start += 1;
        }
        if hindi {
            let kind = at.end.checked_sub(1).filter(|i| *i >= at.start)?;
            if !kinds.contains(&&*self.words[kind]) {
                return None;
            }
            at.end = kind;
            for tail in ["ka", "naam"] {
                if at.len() > 1 && self.words[at.end - 1] == tail {
                    at.end -= 1;
                }
            }
        } else {
            let kind = at
                .clone()
                .take(1)
                .find(|i| kinds.contains(&&*self.words[*i]))?;
            let new = kind.checked_sub(1).filter(|i| self.words[*i] == "new");
            at.start = kind + 1;
            // With no name it is called what Windows calls one, and what follows says where: "a new
            // folder on the desktop".
            let where_to = ["in", "on", "at", "inside", "here", "there"];
            if at.is_empty() || self.has(&(at.start..at.start + 1), &where_to) {
                let named = self.words[kind] == "folder";
                return new.filter(|_| named).map(|i| i..at.end);
            }
            if self.has(
                &(at.start..(at.start + 1).min(at.end)),
                &["called", "named"],
            ) {
                at.start += 1;
            }
        }
        (!at.is_empty()).then_some(at)
    }

    /// Another command the rules know alone. One that takes free text might have meant the rest of the
    /// sentence too, so it is not cut out of it.
    fn other(
        &self,
        at: Range<usize>,
        rules: &Rules,
        aliases: &Aliases,
        set: &ManifestSet,
    ) -> Option<PlanLine> {
        if at.is_empty() {
            return None;
        }
        let part = Transcript {
            words: self.t.words[at.clone()].to_vec(),
            ..self.t.clone()
        };
        let L0Result::Plan(mut p) = l0::route(&part, rules, aliases, &Context::default()) else {
            return None;
        };
        let mut line = p.lines.pop().filter(|_| p.lines.is_empty())?;
        let m = set.get(&line.skill.0)?;
        let free = m.args.iter().any(|(_, a)| a.kind == ArgKind::Span);
        if free || m.chainable == Some(false) || m.is_composite() {
            return None;
        }
        for arg in line.args.0.values_mut() {
            if let ArgProvenance::Transcript(span) = arg.prov() {
                let by = u16::try_from(at.start).ok()?;
                let span = self.t.span(span.from() + by, span.to() + by)?;
                *arg = Arg::new(arg.value().clone(), ArgProvenance::Transcript(span))?;
            }
        }
        Some(line)
    }
}

/// "notes.txt", and not "v2." or "e.g".
fn has_extension(word: &str) -> bool {
    let word = word.trim_end_matches([',', '.', '"', '?']);
    word.rsplit_once('.').is_some_and(|(name, ext)| {
        name.len() > 1 && (2..=5).contains(&ext.len()) && ext.chars().all(char::is_alphanumeric)
    })
}

/// A file or folder an earlier clause named or made.
#[derive(Clone)]
enum Thing {
    Said {
        what: Range<usize>,
        within: Option<Box<Thing>>,
    },
    Made(usize),
}

struct Build<'t> {
    t: &'t Transcript,
    s: &'t Sentence<'t>,
    lines: Vec<PlanLine>,
    /// The folder "go to" named, where everything after it is.
    here: Option<Thing>,
    /// What "it" is.
    last: Option<Thing>,
    /// What the step before made, which "it" is for a step that puts or opens it.
    made: Option<Thing>,
}

impl<'t> Build<'t> {
    fn new(t: &'t Transcript, s: &'t Sentence<'t>) -> Build<'t> {
        Build {
            t,
            s,
            lines: Vec::new(),
            here: None,
            last: None,
            made: None,
        }
    }

    fn all(mut self, clauses: &[Clause]) -> Option<Plan> {
        for c in clauses {
            self.add(c, clauses.len() == 1)?;
        }
        Some(Plan {
            source: PlanSource::L0,
            lines: self.lines,
            transcript: self.t.clone(),
            list_version: None,
            wants_draft: false,
        })
        .filter(|p| !p.lines.is_empty())
    }

    fn add(&mut self, c: &Clause, alone: bool) -> Option<()> {
        let Some(act) = c.act else {
            self.lines.push(c.other.clone()?);
            return Some(());
        };
        if act == Act::Make {
            return self.make(c.to.clone()?);
        }
        let hands_on = matches!(act, Act::Move | Act::Copy | Act::Rename | Act::Open);
        let thing = self.thing(c.what.clone(), hands_on)?;
        let says_files = self.s.names_files(&c.what);
        let pointed = !matches!(&thing, Thing::Said { what, .. } if *what == c.what);
        if matches!(act, Act::Open | Act::Find | Act::Go)
            && !says_files
            && !pointed
            && (alone || self.here.is_none() && act != Act::Go)
        {
            return None;
        }
        match act {
            Act::Go if !alone => {
                self.here = Some(thing.clone());
                self.last = Some(thing);
                self.made = None;
                return Some(());
            }
            Act::Go | Act::Open | Act::Find => {
                let op = if act == Act::Find { "find" } else { "open" };
                self.step("file.open", Some(op), &thing, None)?;
                self.last = Some(thing);
            }
            Act::Delete => {
                // Only the user's own words name a delete.
                if matches!(thing, Thing::Made(_)) {
                    return None;
                }
                self.step("file.delete", None, &thing, None)?;
                self.last = self.place_of(&thing);
                self.made = None;
            }
            Act::Zip => {
                self.step("file.zip", None, &thing, None)?;
                self.last = Some(thing);
                self.made = Some(Thing::Made(self.lines.len() - 1));
            }
            Act::Move | Act::Copy | Act::Rename => {
                let (op, arg) = match act {
                    Act::Move => ("move", "to"),
                    Act::Copy => ("copy", "to"),
                    _ => ("rename", "name"),
                };
                let to = match &c.to {
                    None => None,
                    Some(to) if act == Act::Rename => Some((arg, self.said(to)?)),
                    Some(to) => Some((arg, self.destination(to)?)),
                };
                self.step("file.put", Some(op), &thing, to)?;
                self.last = None;
                self.made = Some(Thing::Made(self.lines.len() - 1));
            }
            Act::Make => unreachable!("made above"),
        }
        Some(())
    }

    /// What a clause's words name: "it", something of it ("its venv", "the venv in it"), or a name, which
    /// is in the folder "go to" named if there is one.
    fn thing(&self, at: Range<usize>, hands_on: bool) -> Option<Thing> {
        let words = &self.s.words[at.clone()];
        let it = || {
            let made = self.made.clone().filter(|_| hands_on);
            made.or_else(|| self.last.clone())
        };
        let Some(first) = words.first() else {
            return it();
        };
        if words.len() == 1 && (IT.contains(&&**first) || THERE.contains(&&**first)) {
            return it();
        }
        if words.len() == 2 && IT.contains(&&**first) && FILES.contains(&&*words[1]) {
            return it();
        }
        if ITS.contains(&&**first) {
            return self.inside(at.start + 1..at.end);
        }
        for (tail, in_it) in [(2, true), (1, false)] {
            if at.len() <= tail {
                continue;
            }
            let cut = at.end - tail;
            let end = &self.s.words[cut..at.end];
            let points = if in_it {
                ["in", "inside", "from", "of"].contains(&&*end[0])
                    && (IT.contains(&&*end[1]) || THERE.contains(&&*end[1]))
            } else {
                THERE.contains(&&*end[0])
            };
            if points {
                return self.inside(at.start..cut);
            }
        }
        if THERE.contains(&&**first) {
            return self.inside(at.start + 1..at.end);
        }
        Some(Thing::Said {
            what: at,
            within: self.here.clone().map(Box::new),
        })
    }

    fn inside(&self, what: Range<usize>) -> Option<Thing> {
        let place = self.made.clone().filter(|_| self.last.is_none());
        let place = place.or_else(|| self.last.clone())?;
        (!what.is_empty()).then(|| Thing::Said {
            what,
            within: Some(Box::new(place)),
        })
    }

    /// The folder a thing is in, if the words said it.
    fn place_of(&self, thing: &Thing) -> Option<Thing> {
        let Thing::Said { what, within } = thing else {
            return None;
        };
        if let Some(w) = within {
            return Some((**w).clone());
        }
        let said = |at: Range<usize>| {
            (!at.is_empty()).then_some(Thing::Said {
                what: at,
                within: None,
            })
        };
        let after = ["in", "inside", "from", "of", "within", "under"];
        if let Some(i) = self.s.find(what, &after) {
            return said(i + 1..what.end);
        }
        if let Some(i) = self.s.find(what, &["ka", "ki", "ke", "se", "mein"]) {
            return said(what.start..i);
        }
        let owner =
            |i: &usize| self.t.words[*i].w.ends_with("'s") || self.t.words[*i].w.ends_with("’s");
        let i = what.clone().rev().skip(1).find(owner)?;
        said(what.start..i + 1)
    }

    fn make(&mut self, name: Range<usize>) -> Option<()> {
        // "Open downloads and make a new folder" means there too.
        let opened = self.lines.last().is_some_and(|l| {
            let op = l.args.get("op").map(Arg::value);
            &*l.skill.0 == "file.open" && op == Some(&ArgValue::Enum("open".into()))
        });
        let folder = |t: &Thing| match t {
            Thing::Said { what, within } => {
                within.is_none()
                    && !self.t.words[what.clone()]
                        .iter()
                        .any(|w| has_extension(&w.w))
            }
            Thing::Made(_) => false,
        };
        let shown = self.last.clone().filter(|t| opened && folder(t));
        let (mut name, mut parent) = (name, self.here.clone().or(shown));
        let n = name.len();
        let last = &self.s.words[name.end - 1];
        if n > 1 && THERE.contains(&&**last) {
            name.end -= 1;
            if n > 2 && self.s.words[name.end - 1] == "in" {
                name.end -= 1;
            }
            parent = self.made.clone().or_else(|| self.last.clone());
        } else if n > 2
            && IT.contains(&&**last)
            && ["in", "inside"].contains(&&*self.s.words[name.end - 2])
        {
            name.end -= 2;
            parent = self.made.clone().or_else(|| self.last.clone());
        }
        let mut args = Args::default();
        args.0.insert("name".into(), self.said(&name)?);
        if let Some(p) = &parent {
            args.0.insert("parent".into(), self.folder(p)?);
        }
        self.push("fs.mkdir", args);
        self.last = None;
        self.made = Some(Thing::Made(self.lines.len() - 1));
        Some(())
    }

    fn destination(&self, to: &Range<usize>) -> Option<Arg> {
        let words = &self.s.words[to.clone()];
        if words.len() == 1 && (IT.contains(&&*words[0]) || THERE.contains(&&*words[0])) {
            let place = self.made.as_ref().or(self.last.as_ref())?;
            return self.folder(place);
        }
        self.said(to)
    }

    /// A folder as one argument. One inside another has no single name, so it is left to the model.
    fn folder(&self, thing: &Thing) -> Option<Arg> {
        match thing {
            Thing::Said { what, within: None } => self.said(what),
            Thing::Said { .. } => None,
            Thing::Made(line) => made(*line),
        }
    }

    fn step(
        &mut self,
        skill: &str,
        op: Option<&str>,
        thing: &Thing,
        to: Option<(&str, Arg)>,
    ) -> Option<()> {
        let mut args = Args::default();
        match thing {
            Thing::Said { what, within } => {
                args.0.insert("what".into(), self.said(what)?);
                if let Some(w) = within {
                    args.0.insert("within".into(), self.folder(w)?);
                }
            }
            Thing::Made(line) => {
                args.0.insert("what".into(), made(*line)?);
                // Where a name in this step is looked for is still the folder being worked in.
                if let (Some(here), Some(_)) = (&self.here, &to) {
                    args.0.insert("within".into(), self.folder(here)?);
                }
            }
        }
        if let Some(op) = op {
            let op = ArgValue::Enum(op.into());
            let words = self.t.span(1, u16::try_from(self.t.words.len()).ok()?)?;
            args.0
                .insert("op".into(), Arg::new(op, ArgProvenance::Transcript(words))?);
        }
        if let Some((name, arg)) = to {
            args.0.insert(name.into(), arg);
        }
        self.push(skill, args);
        Some(())
    }

    fn push(&mut self, skill: &str, args: Args) {
        self.lines.push(PlanLine {
            skill: SkillId(skill.into()),
            args,
            refs: Vec::new(),
        });
    }

    /// The user's own words, which the executor checks against the transcript.
    fn said(&self, at: &Range<usize>) -> Option<Arg> {
        let span = self.t.span(
            u16::try_from(at.start + 1).ok()?,
            u16::try_from(at.end).ok()?,
        )?;
        Arg::new(
            ArgValue::Text(self.s.text(at)),
            ArgProvenance::Transcript(span),
        )
    }
}

fn made(line: usize) -> Option<Arg> {
    Arg::new(ArgValue::Ref(line), ArgProvenance::Ref { line })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cay_skill_api::manifest::Manifest;
    use cay_skill_api::text::Word;

    use super::*;

    const LAUNCH: &str = include_str!("../../../../skills/app.launch.toml");
    const VOLUME: &str = include_str!("../../../../skills/audio.volume.toml");
    const WIFI: &str = include_str!("../../../../skills/net.wifi.toml");
    const MKDIR: &str = include_str!("../../../../skills/fs.mkdir.toml");
    const SEND: &str = include_str!("../../../../skills/whatsapp.send.toml");
    const RECYCLE: &str = include_str!("../../../../skills/fs.recycle.toml");
    const ZIP: &str = include_str!("../../../../skills/fs.zip.toml");

    /// The plan as text: each step with its arguments, `$n` for an earlier step's output.
    fn read(text: &str) -> String {
        let all = [LAUNCH, VOLUME, WIFI, MKDIR, SEND, RECYCLE, ZIP];
        let all = all.map(|m| Manifest::from_toml(m).unwrap()).to_vec();
        let set = ManifestSet::new(all).unwrap();
        let lexicon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/lexicon.tsv");
        let rules = Rules::new(&set, Lexicon::load(&lexicon).unwrap());
        let words = text.split_whitespace().map(|w| Word {
            w: w.into(),
            t0: None,
            t1: None,
        });
        let t = Transcript {
            words: words.collect(),
            script_share: 1.0,
            utt_id: 0,
        };
        let aliases = Aliases::empty();
        let l0 = l0::route(&t, &rules, &aliases, &Context::default());
        let Some(p) = plan(&t, &l0, &rules, &aliases, &set) else {
            return match l0 {
                L0Result::Plan(_) => "rules".into(),
                _ => "model".into(),
            };
        };
        let line = |l: &PlanLine| {
            let args = l.args.0.iter().map(|(n, a)| match a.value() {
                ArgValue::Text(s) => format!("{n}={s}"),
                ArgValue::Enum(s) => format!("{n}={s}"),
                ArgValue::Ref(i) => format!("{n}=${i}"),
                other => format!("{n}={other:?}"),
            });
            let args: Vec<String> = args.collect();
            format!("{}({})", l.skill.0, args.join(" | "))
        };
        let lines: Vec<String> = p.lines.iter().map(line).collect();
        lines.join("; ")
    }

    #[track_caller]
    fn check(cases: &[(&str, &str)]) {
        for (text, want) in cases {
            assert_eq!(read(text), *want, "{text}");
        }
    }

    #[test]
    fn steps_in_one_sentence_share_the_folder_it_began_in() {
        check(&[
            (
                "Go to project A, delete its venv, zip it",
                "file.delete(what=venv, | within=project A,); file.zip(what=project A,)",
            ),
            (
                "in project alpha delete the build folder then zip it",
                "file.delete(what=the build folder | within=project alpha); \
                 file.zip(what=project alpha)",
            ),
            (
                "go to the copy folder and zip it",
                "file.zip(what=the copy folder)",
            ),
            (
                "go to the weather bot folder and remove the venv and then compress it",
                "file.delete(what=the venv | within=the weather bot folder); \
                 file.zip(what=the weather bot folder)",
            ),
            (
                "in my thesis folder, rename draft to final and copy it to documents",
                "file.put(name=final | op=rename | what=draft | within=my thesis folder,); \
                 file.put(op=copy | to=documents | what=$0 | within=my thesis folder,)",
            ),
            (
                "project A mein jao, uska venv hata do aur zip karo",
                "file.delete(what=venv | within=project A); file.zip(what=project A)",
            ),
            (
                "project A mein jao, uska venv hata do aur usko zip karo",
                "file.delete(what=venv | within=project A); file.zip(what=project A)",
            ),
        ]);
    }

    #[test]
    fn it_is_what_the_step_before_left() {
        check(&[
            (
                "delete the venv from project A and zip it",
                "file.delete(what=the venv from project A); file.zip(what=project A)",
            ),
            (
                "delete alpha's build folder then zip it",
                "file.delete(what=alpha's build folder); file.zip(what=alpha's)",
            ),
            (
                "zip the notes folder and move it to downloads",
                "file.zip(what=the notes folder); file.put(op=move | to=downloads | what=$0)",
            ),
            (
                "zip the notes folder and delete it",
                "file.zip(what=the notes folder); file.delete(what=the notes folder)",
            ),
            (
                "make a folder called bills in documents and move all the pdfs in downloads to it",
                "fs.mkdir(name=bills in documents); \
                 file.put(op=move | to=$0 | what=all the pdfs in downloads)",
            ),
            (
                "go to desktop and create a new folder for me",
                "fs.mkdir(name=new folder | parent=desktop)",
            ),
            (
                "open downloads and make a new folder called bills",
                "file.open(op=open | what=downloads); fs.mkdir(name=bills | parent=downloads)",
            ),
            (
                "create a new folder on the desktop",
                "fs.mkdir(name=new folder on the desktop)",
            ),
            ("go to desktop and create a folder", "model"),
            (
                "go to my notes and rename the third one after the first",
                "model",
            ),
            (
                "create a project called bot and create a folder called tests in it",
                "fs.mkdir(name=bot); fs.mkdir(name=tests | parent=$0)",
            ),
        ]);
    }

    #[test]
    fn one_step_in_any_words() {
        check(&[
            (
                "delete a.txt, b.txt and c.txt from downloads",
                "file.delete(what=a.txt, b.txt and c.txt from downloads)",
            ),
            (
                "please get rid of the old screenshots folder",
                "file.delete(what=the old screenshots folder)",
            ),
            (
                "move my resume.pdf to documents",
                "file.put(op=move | to=documents | what=my resume.pdf)",
            ),
            (
                "rename the notes folder to old notes",
                "file.put(name=old notes | op=rename | what=the notes folder)",
            ),
            (
                "where is my tax file",
                "file.open(op=find | what=my tax file)",
            ),
            (
                "open the weather bot folder",
                "file.open(op=open | what=the weather bot folder)",
            ),
            ("open downloads", "file.open(op=open | what=downloads)"),
            (
                "go to the weather bot folder",
                "file.open(op=open | what=the weather bot folder)",
            ),
            (
                "resume.pdf ko documents mein daalo",
                "file.put(op=move | to=documents | what=resume.pdf)",
            ),
            (
                "purana notes folder delete karo",
                "file.delete(what=purana notes folder)",
            ),
        ]);
    }

    #[test]
    fn a_file_may_be_told_by_its_kind_place_and_day() {
        check(&[
            (
                "find me the zip I downloaded on 2 November",
                "file.open(op=find | what=the zip I downloaded on 2 November)",
            ),
            (
                "open the second zip file in my download folder",
                "file.open(op=open | what=the second zip file in my download folder)",
            ),
            (
                "open the photo I downloaded yesterday",
                "file.open(op=open | what=the photo I downloaded yesterday)",
            ),
            (
                "move the latest pdf in downloads to documents",
                "file.put(op=move | to=documents | what=the latest pdf in downloads)",
            ),
            (
                "find me zip present in my downloads folder downloaded at checkin number",
                "model",
            ),
            ("get me the latest news", "model"),
            ("find the latest video on youtube", "model"),
        ]);
    }

    #[test]
    fn another_command_joins_in_when_the_rules_know_it_alone() {
        check(&[
            ("zip the notes folder and turn off wifi", "model"),
            (
                "open notepad and zip the notes folder",
                "app.launch(app=notepad); file.zip(what=the notes folder)",
            ),
            (
                "delete the old folder in downloads and volume 30 karo",
                "file.delete(what=the old folder in downloads); audio.volume(level=Int(30))",
            ),
        ]);
    }

    #[test]
    fn what_is_not_about_files_or_not_plain_stays_the_models() {
        check(&[
            ("open notepad", "rules"),
            ("move this window to the second monitor", "model"),
            ("copy the link", "model"),
            ("copy that", "model"),
            ("zip it and send it to rahul", "model"),
            ("find a good song", "model"),
            ("go to youtube and find lofi", "model"),
            ("don't delete the notes folder", "model"),
            ("delete the venv when the zip is done", "model"),
            ("zip the notes folder but not the venv", "model"),
            (
                "go to classroom, open the assignment, copy the description and paste it into claude",
                "model",
            ),
            ("message mom on my way and delete the notes folder", "model"),
            ("delete karo", "model"),
            ("delete its venv", "rules"),
        ]);
    }

    #[test]
    fn a_web_address_is_no_file() {
        for text in [
            "open homecook.example/lentil-soup and write the ingredients into Notepad",
            "open https://news.example.org/a/b.html, find the date and zip the notes folder",
            "go to github.com and write the top story into Notepad",
            "zip the notes folder and open github.com",
            "copy example.com/a/b into Notepad",
            "github.com kholo aur top story copy karo",
        ] {
            assert_eq!(read(text), "model", "{text}");
        }
        check(&[
            (
                "open main.cpp and zip it",
                "file.open(op=open | what=main.cpp); file.zip(what=main.cpp)",
            ),
            (
                "open documents/uni/notes.txt and zip it",
                "file.open(op=open | what=documents/uni/notes.txt); file.zip(what=documents/uni/notes.txt)",
            ),
            (
                "open the my.site folder and zip it",
                "file.open(op=open | what=the my.site folder); file.zip(what=the my.site folder)",
            ),
            (
                "move data.parquet to documents",
                "file.put(op=move | to=documents | what=data.parquet)",
            ),
        ]);
    }
}
