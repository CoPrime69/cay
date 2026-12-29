//! Commands joined by conditions: "open the editor, mute when it opens, and unmute in an hour". Only
//! the joins are read here. Each command between them stays the user's own words, so it is routed,
//! checked and confirmed like any other line when its turn comes.

use std::time::Duration;

use cay_core::planner::way::follows;

/// What a step waits for, once the step before it is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Next,
    /// An app's window comes up. `None` is the app an earlier step opened.
    Opens(Option<String>),
    Closes(Option<String>),
    In(Duration),
    /// A time of day, in minutes.
    At(u32),
    /// "later": the user is asked when.
    Later,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub line: String,
    pub when: When,
    /// It runs even if a step before it failed: see [`apart`].
    pub apart: bool,
}

const OPENS: &[&str] = &[
    "open", "opens", "opened", "launch", "launches", "launched", "start", "starts", "started",
    "load", "loads", "loaded", "running", "khule", "khulne",
];
const CLOSES: &[&str] = &[
    "close", "closes", "closed", "end", "ends", "ended", "exit", "exits", "exited", "quit",
    "quits", "finish", "finishes", "finished", "stops", "over", "band",
];
/// What a command starts with. A piece of a line that starts with none of them is part of the one
/// before it, such as the second app of "open the editor and Spotify".
const COMMANDS: &[&str] = &[
    "open",
    "launch",
    "start",
    "run",
    "close",
    "quit",
    "turn",
    "switch",
    "set",
    "mute",
    "unmute",
    "play",
    "pause",
    "resume",
    "stop",
    "put",
    "move",
    "split",
    "arrange",
    "create",
    "make",
    "type",
    "press",
    "lock",
    "show",
    "mirror",
    "extend",
    "duplicate",
    "delete",
    "zip",
    "wifi",
    "wi-fi",
    "bluetooth",
    "volume",
    "brightness",
    "keep",
    "snap",
    "go",
    "scroll",
    "search",
    "save",
];
/// What follows one of these is the user's own text, where "at 5:30 pm" is a word like any other.
const TEXT_AFTER: &[&str] = &[
    "type", "write", "say", "tell", "send", "message", "reply", "search", "note", "remind",
];
const COMMAND_ENDS: &[&str] = &["karo", "kar", "kholo", "chalao", "chalu", "band", "do"];
const LITTLE: &[&str] = &[
    "the", "my", "a", "an", "is", "has", "have", "been", "up", "it", "that", "this", "game", "app",
    "program", "window", "once", "just", "comes", "gets", "of", "one",
];
/// Words that put one part of a line after another, or make it wait for something.
const ORDER: &[&str] = &[
    "after",
    "afterwards",
    "agar",
    "baad",
    "before",
    "finally",
    "first",
    "if",
    "jab",
    "last",
    "later",
    "next",
    "once",
    "pehle",
    "phir",
    "so",
    "then",
    "till",
    "unless",
    "until",
    "when",
    "whenever",
    "while",
];
/// Words that point back at what was said, beside those a new goal is searched for (`follows`).
const POINTS: &[&str] = &[
    "both", "here", "inko", "ise", "isko", "its", "their", "these", "they", "this", "unko", "usse",
    "wahan", "ye", "yeh",
];
const NUMBERS: &[&str] = &[
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
    "twelve",
];
const DAY: u64 = 24 * 60 * 60;

/// One word as said, and as compared.
type Said<'a> = (&'a str, String);

/// The steps of a line that has at least one condition; `None` for any other line, which then means
/// what it always did.
pub fn parse(text: &str) -> Option<Vec<Step>> {
    let mut steps: Vec<Step> = Vec::new();
    // A condition said before its command: "when it opens, mute".
    let mut ahead = None;
    let mut in_text = false;
    for (join, piece) in pieces(text) {
        let (rest, when) = condition(&piece);
        let is_text = |w: &Said| TEXT_AFTER.contains(&w.1.as_str());
        // Where the text begins in this piece, if a condition follows it there: "when it opens, type".
        let verb = piece.iter().position(is_text);
        let after = piece.iter().zip(&rest).take_while(|(a, b)| a == b).count();
        if when.is_some() && (in_text || verb.is_some_and(|v| v < after)) {
            return None;
        }
        in_text |= verb.is_some();
        // One command cannot wait for two things.
        if when.is_some() && condition(&rest).1.is_some() {
            return None;
        }
        let line = join_words(&rest);
        if line.is_empty() {
            // Two conditions with no command between them make no sense.
            if when.is_none() || ahead.is_some() {
                return None;
            }
            ahead = when;
            continue;
        }
        let Some(line) = resolve(&rest, line, &steps)? else {
            // Not a command by itself.
            let last = steps.last_mut()?;
            if when.is_some() && last.when != When::Next {
                return None;
            }
            last.line = format!("{}{join}{}", last.line, join_words(&rest));
            last.when = when.unwrap_or(last.when.clone());
            continue;
        };
        let when = match (when, ahead.take()) {
            (Some(_), Some(_)) => return None,
            (one, two) => one.or(two).unwrap_or(When::Next),
        };
        steps.push(Step {
            line,
            when,
            apart: false,
        });
    }
    // "turn it down after the game closes" needs a game to mean.
    let mut opened = false;
    for s in &steps {
        if matches!(s.when, When::Opens(None) | When::Closes(None)) && !opened {
            return None;
        }
        opened |= opens_something(&s.line) || matches!(s.when, When::Opens(Some(_)));
    }
    (ahead.is_none() && steps.iter().any(|s| s.when != When::Next)).then_some(steps)
}

/// The commands of a line that joins them with no condition, as [`parse`] reads those with one. "Open Word
/// and Excel" is two. Whether each is a command Cay knows is the caller's to find out. `None` for a line of
/// one.
pub fn joined(text: &str) -> Option<Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    for (join, piece) in pieces(text) {
        let line = join_words(&piece);
        let Some(last) = lines.last_mut() else {
            lines.push(line);
            continue;
        };
        let first = piece.first()?.1.as_str();
        let last_word = piece.last()?.1.as_str();
        let verb = last.split_whitespace().next()?.to_owned();
        if COMMANDS.contains(&first) || COMMAND_ENDS.contains(&last_word) {
            lines.push(line);
        } else if matches!(
            verb.to_lowercase().as_str(),
            "open" | "launch" | "start" | "close" | "quit"
        ) {
            lines.push(format!("{verb} {line}"));
        } else {
            last.push_str(&join);
            last.push_str(&line);
        }
    }
    (lines.len() > 1).then_some(lines)
}

/// Of each command [`joined`] makes of a line, whether it would mean the same had those before it not been
/// said. In doubt it would not: nothing in the line may set an order, a time or a condition, and the command
/// may neither point back nor name a thing an earlier one named.
pub fn apart(text: &str) -> Vec<bool> {
    let lines = joined(text).unwrap_or_default();
    let words = |s: &str| -> Vec<String> {
        let all = s.split(|c: char| !c.is_alphanumeric() && c != '-');
        all.filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let is = |table: &[&str], w: &String| table.contains(&w.as_str());
    let plain = |(join, piece): &(String, Vec<Said>)| {
        matches!(&*join.trim().to_lowercase(), "" | "," | "and" | "aur")
            && condition(piece).1.is_none()
    };
    if words(text).iter().any(|w| is(ORDER, w)) || !pieces(text).iter().all(plain) {
        return vec![false; lines.len()];
    }
    let mut named: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for line in &lines {
        let mut said = words(line);
        // In "the calculator that you opened", "that" belongs to its own part.
        while let Some(i) = said
            .windows(2)
            .position(|w| w[0] == "that" && is(&["you", "i", "we"], &w[1]))
        {
            said.remove(i);
        }
        let points = follows(&said.join(" "), "", false) || said.iter().any(|w| is(POINTS, w));
        out.push(!out.is_empty() && !points && !said.iter().any(|w| named.contains(w)));
        // "Close Word and close Excel" names two things, and its verb is none of them.
        let names = said.into_iter().skip(1).filter(|w| {
            let joins = ["off", "for", "from", "with"];
            w.chars().count() > 2 && !is(LITTLE, w) && !is(COMMAND_ENDS, w) && !is(&joins, w)
        });
        named.extend(names);
    }
    out
}

/// The commands a line still being said is done with: each is followed by "and", "then" or a comma and by the
/// first word of another command, so no later word can be part of it.
pub fn first_parts(text: &str) -> Vec<String> {
    let pieces = pieces(text);
    let mut done = Vec::new();
    for two in pieces.windows(2) {
        let next = two[1].1.first().map(|w| w.1.as_str());
        if !next.is_some_and(|w| COMMANDS.contains(&w)) || condition(&two[0].1).1.is_some() {
            break;
        }
        done.push(join_words(&two[0].1));
    }
    done
}

/// What is left of a line after its first `done` commands.
pub fn after_parts(text: &str, done: usize) -> String {
    let mut left = String::new();
    for (i, (join, piece)) in pieces(text).iter().skip(done).enumerate() {
        if i > 0 {
            left.push_str(join);
        }
        left.push_str(&join_words(piece));
    }
    left
}

/// What people say before a command that says nothing of it: "Hi, could you please ...".
const OPENERS: &[&str] = &[
    "hi",
    "hii",
    "hey",
    "hello",
    "ok",
    "okay",
    "so",
    "cay",
    "please",
    "kindly",
    "just",
    "can you",
    "could you",
    "would you",
    "will you",
    "can u",
    "i want you to",
    "i need you to",
    "i would like you to",
    "id like you to",
    "go ahead and",
    "bro",
    "bhai",
    "yaar",
    "zara",
];
/// Ways to say "open" that would leave a word in the name of what to open.
const OPEN_UP: &[&str] = &["open up", "start up", "boot up", "fire up"];

/// The command in a line, without what was said around its start, so the rules read "Hi, could you open
/// up Chrome" as "open Chrome". A line that is nothing but those words is left as it is.
pub fn plainly(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    let lower: Vec<String> = words
        .iter()
        .map(|w| w.to_lowercase().replace(|c: char| !c.is_alphanumeric(), ""))
        .collect();
    let at = |from: usize, all: &[&str]| {
        let phrase = |p: &&&str| {
            let mut n = 0;
            let fits = p.split(' ').all(|w| {
                n += 1;
                lower.get(from + n - 1).is_some_and(|l| l == w)
            });
            fits && from + n < lower.len()
        };
        let found = all.iter().find(phrase);
        found.map(|p| p.split(' ').count())
    };
    let mut from = 0;
    while let Some(n) = at(from, OPENERS) {
        from += n;
    }
    match at(from, OPEN_UP) {
        Some(n) => format!("open {}", words[from + n..].join(" ")),
        None if from == 0 => text.to_owned(),
        None => words[from..].join(" "),
    }
}

/// Whether two texts say the same words, whatever their capitals and punctuation.
pub fn same_words(a: &str, b: &str) -> bool {
    let bare = |s: &str| -> Vec<String> {
        s.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| c.is_ascii_punctuation())
                    .to_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    };
    bare(a) == bare(b)
}

/// One command that stands alone, such as a planner wrote, with the condition it waits for. "It" is the
/// app an earlier command opened.
pub fn one(text: &str) -> Step {
    let words: Vec<Said> = text
        .split_whitespace()
        .map(|w| (w, w.to_lowercase()))
        .collect();
    let (rest, when) = condition(&words);
    match when {
        Some(when) if !rest.is_empty() => Step {
            line: join_words(&rest),
            when,
            apart: false,
        },
        _ => Step {
            line: text.to_owned(),
            when: When::Next,
            apart: false,
        },
    }
}

fn opens_something(line: &str) -> bool {
    let lower = line.to_lowercase();
    let mut words = lower.split_whitespace();
    matches!(
        words.next(),
        Some("open" | "launch" | "start" | "play" | "run")
    ) || matches!(words.last(), Some("kholo" | "chalao"))
}

/// The line cut at commas, "and" and "then", each piece with what joined it to the one before.
fn pieces(text: &str) -> Vec<(String, Vec<Said<'_>>)> {
    let mut out: Vec<(String, Vec<Said>)> = vec![(String::new(), Vec::new())];
    for raw in text.split_whitespace() {
        let bare = raw.trim_matches(|c: char| matches!(c, ',' | ';' | '.' | '!' | '?' | '"'));
        let lower = bare.to_lowercase();
        let joins = matches!(lower.as_str(), "and" | "then" | "aur" | "phir" | "but");
        if joins {
            match out.last_mut() {
                Some((join, piece)) if piece.is_empty() => *join = format!(" {bare} "),
                _ => out.push((format!(" {bare} "), Vec::new())),
            }
            continue;
        }
        if !bare.is_empty()
            && let Some((_, piece)) = out.last_mut()
        {
            piece.push((bare, lower));
        }
        if raw.ends_with([',', ';', '.']) && out.last().is_some_and(|(_, p)| !p.is_empty()) {
            out.push((", ".into(), Vec::new()));
        }
    }
    for (_, piece) in &mut out {
        // "off for now" is off.
        let now = piece
            .windows(2)
            .position(|w| w[0].1 == "for" && w[1].1 == "now");
        if let Some(i) = now {
            piece.drain(i..i + 2);
        }
    }
    out.retain(|(_, p)| !p.is_empty());
    out
}

fn join_words(words: &[Said]) -> String {
    let words: Vec<&str> = words.iter().map(|w| w.0).collect();
    words.join(" ")
}

/// Takes the condition out of a piece.
fn condition<'a>(piece: &[Said<'a>]) -> (Vec<Said<'a>>, Option<When>) {
    for at in 0..piece.len() {
        let found = timed(&piece[at..]).or_else(|| event(&piece[at..]));
        if let Some((when, n)) = found {
            let mut rest = piece[..at].to_vec();
            rest.extend_from_slice(&piece[at + n..]);
            return (rest, Some(when));
        }
    }
    (piece.to_vec(), None)
}

/// "in 10 minutes", "an hour later", "at 10:30 pm", "later", and how many words it takes.
fn timed(w: &[Said]) -> Option<(When, usize)> {
    let word = |i: usize| w.get(i).map(|w| w.1.as_str());
    let lead = usize::from(matches!(word(0), Some("in" | "after")));
    if let Some((long, n)) = duration(&w[lead..]) {
        let tail = matches!(word(lead + n), Some("later" | "baad"));
        if lead == 1 || tail {
            return Some((When::In(long), lead + n + usize::from(tail)));
        }
    }
    match word(0)? {
        "at" => clock(word(1)?, word(2)).map(|(m, n)| (When::At(m), n + 1)),
        "later" | "afterwards" => Some((When::Later, 1)),
        "baad" if matches!(word(1), Some("mein" | "me")) => Some((When::Later, 2)),
        _ => None,
    }
}

fn duration(w: &[Said]) -> Option<(Duration, usize)> {
    let word = |i: usize| w.get(i).map(|w| w.1.as_str());
    let (number, mut n) = match (word(0)?, word(1)) {
        ("half", Some("an" | "a")) => (0.5, 2),
        ("a" | "an", _) => (1.0, 1),
        (one, _) => {
            let spelled = NUMBERS
                .iter()
                .position(|x| *x == one)
                .map(|i| i as f64 + 1.0);
            (spelled.or_else(|| one.parse().ok())?, 1)
        }
    };
    let unit = match word(n)? {
        "second" | "seconds" | "sec" | "secs" => 1.0,
        "minute" | "minutes" | "min" | "mins" => 60.0,
        "hour" | "hours" | "hr" | "hrs" | "ghante" | "ghanta" => 3600.0,
        _ => return None,
    };
    n += 1;
    let long = number * unit;
    (long >= 1.0 && long <= DAY as f64).then(|| (Duration::from_secs_f64(long), n))
}

/// Minutes into the day. A bare number is not a time: "at 10" may be a volume.
fn clock(time: &str, next: Option<&str>) -> Option<(u32, usize)> {
    let glued = ["am", "pm"]
        .iter()
        .find_map(|s| Some((time.strip_suffix(s)?, *s)));
    let (digits, half, n) = match (glued, next) {
        (Some((digits, half)), _) => (digits, Some(half), 1),
        (None, Some(half @ ("am" | "pm"))) => (time, Some(half), 2),
        (None, _) => (time, None, 1),
    };
    let (hour, minute) = match digits.split_once(':') {
        Some((h, m)) if m.len() == 2 => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None if half.is_some() => (digits.parse().ok()?, 0),
        _ => return None,
    };
    let hour = match half {
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some("pm") => hour % 12 + 12,
        Some(_) => hour % 12,
        None => hour,
    };
    (hour < 24 && minute < 60).then_some((hour * 60 + minute, n))
}

/// "when chrome closes", "after the game launches", "as soon as it opens".
fn event(w: &[Said]) -> Option<(When, usize)> {
    let words: Vec<&str> = w.iter().map(|w| w.1.as_str()).collect();
    let lead = match words.as_slice() {
        ["as", "soon", "as", ..] => 3,
        ["after" | "when" | "once" | "whenever" | "jab" | "until", ..] => 1,
        _ => return None,
    };
    if words[0] == "until" {
        return None;
    }
    let verb = lead
        + words[lead..]
            .iter()
            .position(|v| OPENS.contains(v) || CLOSES.contains(v))?;
    let name: Vec<&str> = words[lead..verb]
        .iter()
        .filter(|v| !LITTLE.contains(v))
        .copied()
        .collect();
    let name = (!name.is_empty()).then(|| name.join(" "));
    let when = if OPENS.contains(&words[verb]) {
        When::Opens(name)
    } else {
        When::Closes(name)
    };
    // "has opened up"
    let up = usize::from(words.get(verb + 1) == Some(&"up"));
    Some((when, verb + 1 + up))
}

/// The command a piece is. `Some(None)`: it is none by itself. `None`: it points back at something
/// that is not there.
fn resolve(words: &[Said], line: String, before: &[Step]) -> Option<Option<String>> {
    let lower: Vec<&str> = words.iter().map(|w| w.1.as_str()).collect();
    let bare: Vec<&str> = lower
        .iter()
        .filter(|w| {
            !matches!(
                **w,
                "back" | "again" | "it" | "turn" | "switch" | "wapas" | "karo"
            )
        })
        .copied()
        .collect();
    // "back on": what an earlier step turned the other way.
    if let [to @ ("on" | "off" | "chalu")] = bare[..] {
        let earlier = before.iter().rev().find_map(|s| {
            let mut words: Vec<&str> = s.line.split_whitespace().collect();
            let i = words.iter().position(|w| {
                matches!(w.to_lowercase().as_str(), "on" | "off" | "band" | "chalu")
            })?;
            words[i] = to;
            Some(words.join(" "))
        })?;
        return Some(Some(earlier));
    }
    let is_one = lower.first().is_some_and(|w| COMMANDS.contains(w))
        || lower.last().is_some_and(|w| COMMAND_ENDS.contains(w));
    Some(is_one.then_some(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_around_a_command_is_no_part_of_it() {
        for (said, command) in [
            ("Hi, could you open Chrome", "open Chrome"),
            ("hey cay please zip my notes", "zip my notes"),
            (
                "start up Star Farm from my other account",
                "open Star Farm from my other account",
            ),
            ("Can you open up Notepad?", "open Notepad?"),
            ("open Chrome", "open Chrome"),
            ("start up", "start up"),
            ("please", "please"),
            ("type hi there", "type hi there"),
            ("cayenne recipe", "cayenne recipe"),
        ] {
            assert_eq!(plainly(said), command, "{said}");
        }
    }

    #[test]
    fn a_command_is_done_with_once_another_begins() {
        for (text, done) in [
            ("open chrome", vec![]),
            ("open chrome and", vec![]),
            ("open chrome and go", vec!["open chrome"]),
            (
                "Open Chrome, open word and mute",
                vec!["Open Chrome", "open word"],
            ),
            // "Excel" may still get a condition that is for both.
            ("open word and excel", vec![]),
            ("open word in 10 minutes and open excel", vec![]),
        ] {
            assert_eq!(first_parts(text), done, "{text}");
        }
        assert_eq!(
            after_parts("Open Chrome, go to x and mute", 1),
            "go to x and mute"
        );
        assert!(same_words("Open Chrome,", "open chrome"));
        assert!(!same_words("open chrome", "open chromium"));
    }

    #[test]
    fn one_command_keeps_its_words_and_gives_up_its_condition() {
        for (text, line, when) in [
            (
                "turn wifi on when it closes",
                "turn wifi on",
                When::Closes(None),
            ),
            (
                "open youtube and play jazz",
                "open youtube and play jazz",
                When::Next,
            ),
            (
                "mute in 10 minutes",
                "mute",
                When::In(Duration::from_secs(600)),
            ),
        ] {
            let step = one(text);
            assert_eq!((step.line.as_str(), step.when), (line, when));
        }
    }

    const MINUTE: u64 = 60;

    fn opens(name: &str) -> When {
        When::Opens((!name.is_empty()).then(|| name.into()))
    }

    fn closes(name: &str) -> When {
        When::Closes((!name.is_empty()).then(|| name.into()))
    }

    fn within(minutes: u64) -> When {
        When::In(Duration::from_secs(minutes * MINUTE))
    }

    #[test]
    fn any_command_takes_any_condition() {
        let cases: Vec<(&str, Vec<(&str, When)>)> = vec![
            (
                "Launch 404, turn Wi-Fi off after the game launches, back on later.",
                vec![
                    ("Launch 404", When::Next),
                    ("turn Wi-Fi off", opens("")),
                    ("turn Wi-Fi on", When::Later),
                ],
            ),
            (
                "turn bluetooth off when Spotify closes",
                vec![("turn bluetooth off", closes("spotify"))],
            ),
            (
                "when chrome closes, mute and then open Notepad",
                vec![("mute", closes("chrome")), ("open Notepad", When::Next)],
            ),
            (
                "when the video editor opens set volume to 20",
                vec![("set volume to 20", opens("video editor"))],
            ),
            (
                "open Word and as soon as it opens put it on the left",
                vec![("open Word", When::Next), ("put it on the left", opens(""))],
            ),
            ("mute in half an hour", vec![("mute", within(30))]),
            (
                "when Word opens type hello there",
                vec![("type hello there", opens("word"))],
            ),
            (
                "turn wifi off for now and back on after 2 hours",
                vec![("turn wifi off", When::Next), ("turn wifi on", within(120))],
            ),
            (
                "ten minutes later open Spotify",
                vec![("open Spotify", within(10))],
            ),
            (
                "open Spotify at 10:30 pm",
                vec![("open Spotify", When::At(22 * 60 + 30))],
            ),
            ("mute at 7am", vec![("mute", When::At(7 * 60))]),
            (
                "wifi band karo aur baad mein chalu karo",
                vec![
                    ("wifi band karo", When::Next),
                    ("wifi chalu karo", When::Later),
                ],
            ),
            (
                "open chrome and spotify after discord opens",
                vec![("open chrome and spotify", opens("discord"))],
            ),
        ];
        for (text, want) in cases {
            let want: Vec<Step> = want
                .into_iter()
                .map(|(line, when)| Step {
                    line: line.into(),
                    when,
                    apart: false,
                })
                .collect();
            assert_eq!(parse(text), Some(want), "{text}");
        }
    }

    #[test]
    fn plain_commands_are_taken_apart() {
        for (text, want) in [
            (
                "set the volume to 30 and turn bluetooth off",
                &["set the volume to 30", "turn bluetooth off"][..],
            ),
            (
                "open Word, Excel and Paint",
                &["open Word", "open Excel", "open Paint"],
            ),
            (
                "mute, then open Tom and Jerry",
                &["mute", "open Tom", "open Jerry"],
            ),
            ("close Word and Excel", &["close Word", "close Excel"]),
            (
                "wifi band karo aur Word kholo",
                &["wifi band karo", "Word kholo"],
            ),
        ] {
            let got = joined(text).unwrap();
            assert_eq!(got, want, "{text}");
        }
        for text in ["open Word", "find salt and pepper", ""] {
            assert_eq!(joined(text), None, "{text}");
        }
    }

    #[test]
    fn a_command_stands_apart_only_when_nothing_ties_it_to_those_before() {
        for (text, want) in [
            (
                "start a maths video and close the calculator",
                &[false, true][..],
            ),
            (
                "start a maths video and close the calculator that you opened up",
                &[false, true],
            ),
            (
                "Open Word, mute and turn bluetooth off",
                &[false, true, true],
            ),
            ("close Word and Excel", &[false, true]),
            ("wifi band karo aur Word kholo", &[false, true]),
            // Only the part that points back does.
            (
                "open Word, put it on the left and mute",
                &[false, false, true],
            ),
            ("zip the folder and delete it", &[false, false]),
            ("open Word and close that", &[false, false]),
            ("open Word and close this", &[false, false]),
            ("zip the report and move the report", &[false, false]),
            ("close vlc and open vlc", &[false, false]),
            ("turn wifi off and turn bluetooth off", &[false, true]),
            ("download the song, then turn wifi off", &[false, false]),
            ("open Word and then mute", &[false, false]),
            ("open Word then mute and close Excel", &[false; 3]),
            ("open Word but mute", &[false, false]),
            ("open Word and mute once done", &[false, false]),
            ("open Word and mute in 5 minutes", &[false, false]),
            ("open Word and mute at 10:30 pm", &[false, false]),
            ("open Word phir mute", &[false, false]),
            ("open Word", &[]),
        ] {
            assert_eq!(apart(text), want, "{text}");
        }
    }

    #[test]
    fn lines_with_no_condition_or_no_sense_are_left_alone() {
        for text in [
            "open chrome and spotify",
            "open notepad, then type hello",
            "go to project a, delete its venv and zip it",
            "what happens when chrome closes",
            "turn it down after the game closes",
            "set volume at 10",
            "when chrome closes",
            "back on later",
            "remind me later",
            "mute when chrome opens in 5 minutes when spotify closes",
            "mute in 0 minutes",
            "mute at 25:00",
            "type The last train is at 17:55",
            "open Notepad and type lunch is at 1:30 pm",
            "open the chat and tell them I will be there in 10 minutes",
            "type one, two and back when it opens",
            "mute in 99999999999999999999 hours",
            "",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
