//! Ways that worked before (docs/adr/0029-learned-ways.md): which goals one fits, what of a step may be
//! kept, and how its things are found again. A way only says what to try next: each step goes through the
//! same gate as one a model chose.

use std::ops::Range;

use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{ElemId, ShortId};
use cay_skill_api::memory::{Way, Went};
use cay_skill_api::skill::Element;

use super::line::words;
use crate::classifier::{classify_in_goal, press_name};

/// Words that change nothing about what is asked.
const FILLER: &[&str] = &[
    "a", "an", "can", "cay", "could", "for", "hey", "just", "kindly", "me", "please", "the",
    "would", "you",
];
/// Words that begin another part of a goal, so they are no part of a name or a search.
const JOINS: &[&str] = &[
    "after", "and", "at", "aur", "but", "from", "if", "in", "on", "phir", "then", "using", "when",
    "while", "with",
];
/// How many of the words around what changes must be the same.
const SAME_WORDS: usize = 2;
/// The longest search or name that may change, in words.
const MAX_CHANGED: usize = 8;
/// What controls are called everywhere. With the user's own words, these are the only ones kept of a name.
const CONTROLS: &[&str] = &[
    "all",
    "back",
    "calendar",
    "close",
    "continue",
    "dashboard",
    "details",
    "dismiss",
    "docs",
    "documents",
    "downloads",
    "drafts",
    "expand",
    "explore",
    "files",
    "filter",
    "filters",
    "history",
    "home",
    "inbox",
    "library",
    "list",
    "main",
    "menu",
    "more",
    "navigation",
    "new",
    "next",
    "notifications",
    "open",
    "options",
    "overview",
    "pause",
    "play",
    "playlists",
    "previous",
    "profile",
    "projects",
    "reports",
    "results",
    "resume",
    "search",
    "see",
    "settings",
    "show",
    "skip",
    "sort",
    "tab",
    "tasks",
    "tools",
    "view",
];

/// The words that count, each with where it stands in `text`.
fn tokens(text: &str) -> Vec<(String, Range<usize>)> {
    let mut out: Vec<(String, Range<usize>)> = Vec::new();
    let mut start = None;
    let ends = text.char_indices().chain([(text.len(), ' ')]);
    for (i, c) in ends {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                out.push((text[from..i].to_lowercase(), from..i));
                start = None;
            }
            _ => {}
        }
    }
    out.retain(|(w, _)| !FILLER.contains(&w.as_str()));
    out
}

fn only_words(text: &str) -> Vec<String> {
    tokens(text).into_iter().map(|(w, _)| w).collect()
}

/// Whether two goals ask for the same thing in the same words.
pub fn same_goal(a: &str, b: &str) -> bool {
    let a = only_words(a);
    !a.is_empty() && a == only_words(b)
}

/// The way for `goal`, if `way` fits it, and whether it was learned for the very same words. For others,
/// what was searched for or picked by name may differ, as another song on the same site does.
pub fn fit(way: &Way, goal: &str) -> Option<(Way, bool)> {
    if same_goal(&way.goal, goal) {
        return Some((way.clone(), true));
    }
    let (old, new) = (only_words(&way.goal), tokens(goal));
    let changes = changes(&way.steps, &old)?;
    let same: usize = old.len() - changes.iter().map(Range::len).sum::<usize>();
    if changes.is_empty() || same < SAME_WORDS {
        return None;
    }
    let said: Vec<&str> = new.iter().map(|(w, _)| w.as_str()).collect();
    let mut found = Vec::new();
    if !matches(&old, 0, &changes, &said, 0, &mut found) {
        return None;
    }
    let value = |text: &str| {
        let text = only_words(text);
        let at = changes.iter().position(|c| old[c.clone()] == text[..])?;
        let r: &Range<usize> = &found[at];
        Some(goal[new[r.start].1.start..new[r.end - 1].1.end].to_owned())
    };
    let mut steps = way.steps.clone();
    for step in &mut steps {
        if let Went::Type { text: t, .. } | Went::Search(t) | Went::Click { name: t, .. } = step
            && let Some(new) = value(t)
        {
            *t = new;
        }
    }
    let way = Way {
        goal: goal.to_owned(),
        also: Vec::new(),
        commands: Vec::new(),
        steps,
        whole: way.whole,
    };
    Some((way, false))
}

/// The parts of a goal its steps used as they stand, in order. `None` when changing one would leave
/// another step behind.
fn changes(steps: &[Went], goal: &[String]) -> Option<Vec<Range<usize>>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut fixed = Vec::new();
    for step in steps {
        let (text, needed) = match step {
            Went::Type { text, .. } | Went::Search(text) => (text, true),
            Went::Click { name, .. } => (name, false),
            Went::Open { what, account } => {
                fixed.extend(only_words(what));
                fixed.extend(only_words(account.as_deref().unwrap_or_default()));
                continue;
            }
            Went::Keep | Went::FullScreen(_) => continue,
        };
        let text = only_words(text);
        let n = text.len();
        match (0..=goal.len().saturating_sub(n)).find(|&i| n > 0 && goal[i..].starts_with(&text)) {
            Some(i) if !out.contains(&(i..i + n)) => out.push(i..i + n),
            Some(_) => {}
            None if needed => fixed.extend(text),
            None => {}
        }
    }
    out.sort_by_key(|r| r.start);
    let apart = out.windows(2).all(|w| w[0].end < w[1].start);
    let free = out
        .iter()
        .all(|r| goal[r.clone()].iter().all(|w| !fixed.contains(w)));
    (apart && free).then_some(out)
}

/// Whether `said` is `old` with something else in the places that may change, which `found` gets.
fn matches(
    old: &[String],
    at: usize,
    changes: &[Range<usize>],
    said: &[&str],
    from: usize,
    found: &mut Vec<Range<usize>>,
) -> bool {
    let Some(next) = changes.get(found.len()) else {
        return old[at..].iter().eq(&said[from..]);
    };
    let same = next.start - at;
    if said.len() < from + same || !old[at..next.start].iter().eq(&said[from..from + same]) {
        return false;
    }
    let start = from + same;
    for end in start + 1..=said.len().min(start + MAX_CHANGED) {
        if JOINS.contains(&said[end - 1]) && !old[next.clone()].iter().any(|w| w == said[end - 1]) {
            return false;
        }
        found.push(start..end);
        if matches(old, next.end, changes, said, end, found) {
            return true;
        }
        found.pop();
    }
    false
}

/// Whether a control's name is made of the user's words and what controls are called everywhere. Any other
/// name is what a page wrote: it is not kept, and what it stands for may be another thing next time.
pub(super) fn is_plain_name(name: &str, said: &[String]) -> bool {
    // "Billing" for the user's "bill".
    let near = |a: &str, b: &str| {
        let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
        short.len() >= 4 && long.len() - short.len() <= 3 && long.starts_with(short)
    };
    let letters = |w: &str| w.chars().all(char::is_alphabetic);
    let known = |w: &String| {
        said.contains(w)
            || CONTROLS.contains(&w.as_str())
            || letters(w) && said.iter().any(|s| near(s, w))
    };
    let name = words(name);
    !name.is_empty() && name.iter().all(known)
}

/// Whether a press goes on without asking, by its role and name alone.
pub(super) fn is_quiet(role: &str, name: &str) -> bool {
    let el = Element {
        id: ElemId(ShortId(0)),
        role: role.into(),
        name: press_name(role, name).into_owned(),
    };
    classify_in_goal(&el, None) == ActionClass::Navigate
}

/// One line of the list: its number, role and name, and what stands after them.
pub(super) fn thing(line: &str) -> Option<(u8, &str, &str, &str)> {
    let (n, rest) = line.split_once(' ')?;
    let (role, rest) = rest.split_once(" \"")?;
    let (name, rest) = rest.split_once('"')?;
    Some((n.parse().ok()?, role, name, rest))
}

/// Whether pressing it again would take back what the first press did.
pub(super) fn has_state(rest: &str) -> bool {
    rest.contains(" [")
}

/// The one thing on the list with this role and name.
pub(super) fn find<'a>(list: &'a str, role: &str, name: &str) -> Option<(u8, &'a str)> {
    let want = words(name);
    let same = |n: &str| n == name || !want.is_empty() && words(n) == want;
    let mut all = list
        .lines()
        .filter_map(thing)
        .filter(|(_, r, n, _)| *r == role && same(n));
    let (n, _, _, rest) = all.next()?;
    all.next().is_none().then_some((n, rest))
}

/// Whether the words put right what was just done, rather than ask for something new.
pub fn corrects(text: &str) -> bool {
    let w = words(text);
    let w: Vec<&str> = w.iter().map(String::as_str).collect();
    match w.as_slice() {
        [
            "no" | "nope" | "nah" | "nahi" | "nahin" | "wrong" | "galat" | "actually" | "not",
            _,
            ..,
        ] => true,
        ["i", "meant" | "said" | "wanted", ..] => true,
        [
            "that" | "this" | "it",
            "s" | "is" | "was",
            "wrong" | "not",
            ..,
        ] => true,
        ["thats" | "its", "wrong" | "not", ..] => true,
        _ => w.contains(&"instead"),
    }
}

/// Whether the words may lean on what was asked just before: they put it right, point back at it, or say it
/// another way after it failed.
pub fn follows(text: &str, before: &str, failed: bool) -> bool {
    const POINTS: &[&str] = &[
        "again", "dusra", "dusri", "her", "him", "it", "one", "other", "same", "that", "them",
        "there", "those", "usko", "wahi", "wo",
    ];
    let now = words(text);
    let long = |w: &&String| w.chars().count() > 3;
    let before = words(before);
    let shared = now.iter().filter(long).filter(|w| before.contains(w));
    corrects(text)
        || now.iter().any(|w| POINTS.contains(&w.as_str()))
        || failed && shared.count() > 1
}

/// Whether what a goal came down to rests on what was asked before it: words of that are in it, or none of
/// the goal's `own`. Such a goal, as "continue", would mean something else the next time.
pub fn leans(own: &str, before: &str, did: &[&str]) -> bool {
    let (own, before) = (words(own), words(before));
    let did: Vec<String> = did.iter().flat_map(|d| words(d)).collect();
    let only_before = |w: &String| before.contains(w) && !own.contains(w);
    !before.is_empty() && (!did.iter().any(|w| own.contains(w)) || did.iter().any(only_before))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_that_names_nothing_it_came_down_to_leans_on_what_was_before() {
        let email = "check my email";
        assert!(leans("continue", email, &["gmail.com"]));
        assert!(leans(
            "carry on",
            "quiet sound and wifi off",
            &["mute", "turn wifi off"]
        ));
        let jazz = ["youtube.com", "jazz"];
        assert!(leans("play jazz", "play lofi on youtube", &jazz));
        assert!(!leans(
            "play jazz on youtube",
            "play lofi on youtube",
            &jazz
        ));
        assert!(!leans("play jazz", "", &jazz));
        assert!(!leans(
            "find a kettle",
            email,
            &["kettleshop.example", "kettle"]
        ));
    }

    fn open(what: &str) -> Went {
        Went::Open {
            what: what.into(),
            account: None,
        }
    }

    fn typed(text: &str) -> Went {
        Went::Type {
            role: "textbox".into(),
            name: "Search".into(),
            text: text.into(),
            enter: true,
        }
    }

    fn click(name: &str) -> Went {
        Went::Click {
            role: "link".into(),
            name: name.into(),
        }
    }

    fn way(goal: &str, steps: Vec<Went>) -> Way {
        Way {
            goal: goal.into(),
            steps,
            whole: true,
            ..Way::default()
        }
    }

    #[test]
    fn a_way_fits_the_same_goal_and_one_that_only_looks_for_something_else() {
        let songs = way(
            "Play lofi beats on YouTube",
            vec![
                open("youtube.com"),
                typed("lofi beats"),
                click("Lofi beats"),
            ],
        );
        for (goal, want) in [
            (
                "hey can you play Lofi Beats on youtube please",
                Some("lofi beats"),
            ),
            ("play The Weeknd on youtube", Some("Weeknd")),
            ("play lofi beats on spotify", None),
            ("play jazz and turn off wifi on youtube", None),
            ("stop lofi beats on youtube", None),
            ("play on youtube", None),
        ] {
            let got = fit(&songs, goal).map(|(w, _)| w.steps);
            let want = want.map(|t| {
                let name = if t == "lofi beats" { "Lofi beats" } else { t };
                vec![open("youtube.com"), typed(t), click(name)]
            });
            assert!(got == want, "{goal}");
        }
        assert!(fit(&songs, "play lofi beats on youtube").unwrap().1);
        assert!(!fit(&songs, "play jazz on youtube").unwrap().1);
    }

    #[test]
    fn a_way_stays_with_its_goal_when_a_change_would_leave_a_step_behind() {
        // The whole goal could be anything.
        let bare = way("play jazz", vec![open("youtube.com"), typed("jazz")]);
        assert!(fit(&bare, "play chess").is_none());
        // What to open is part of what would change.
        let site = way(
            "find youtube music and tell me what it is",
            vec![open("youtube.com"), typed("youtube music")],
        );
        assert!(fit(&site, "find apple music and tell me what it is").is_none());
        // A second search made from the same words, in another order.
        let two = way(
            "find red kettles on the shop",
            vec![
                open("shop.test"),
                typed("red kettles"),
                typed("kettles shop"),
            ],
        );
        assert!(fit(&two, "find blue cups on the shop").is_none());
        let commands = Way {
            commands: vec!["set volume to 30".into()],
            ..way("make it quieter", Vec::new())
        };
        assert!(fit(&commands, "make it louder").is_none());
        assert!(fit(&commands, "Make it quieter.").unwrap().1);
    }

    #[test]
    fn only_the_users_words_and_common_ones_are_kept_of_a_name() {
        let said = words("tell me the cloud bill for the last 3 days");
        for (name, want) in [
            ("Billing", true),
            ("Reports", true),
            ("Last 3 days", true),
            ("Last 7 days", false),
            ("Dinner on Friday?", false),
            ("Rahul", false),
            ("", false),
        ] {
            assert_eq!(is_plain_name(name, &said), want, "{name}");
        }
    }

    #[test]
    fn a_thing_is_found_only_when_it_is_the_only_one() {
        let list = "3 link \"Billing\"\n4 button \"Play\" [on]\n5 link \"Mail\"\n6 link \"mail\"";
        assert_eq!(find(list, "link", "billing"), Some((3, "")));
        assert_eq!(find(list, "button", "Billing"), None);
        assert_eq!(find(list, "link", "Mail"), None);
        assert!(has_state(find(list, "button", "Play").unwrap().1));
    }

    #[test]
    fn a_correction_is_told_from_a_new_goal() {
        for (text, want) in [
            ("no, the other one", true),
            ("not the work account", true),
            ("I meant the live version", true),
            ("that's wrong, open the second", true),
            ("use the campus profile instead", true),
            ("nahi, dusra wala", true),
            ("no", false),
            ("open github", false),
        ] {
            assert_eq!(corrects(text), want, "{text}");
        }
        let before = "check my zoom invitation on mail and join the meeting";
        let again = "open mail in chrome and join the zoom meeting";
        assert!(follows(again, before, true));
        assert!(!follows(again, before, false));
        assert!(follows("now play the other one", before, false));
        assert!(!follows("open github", before, true));
    }
}
