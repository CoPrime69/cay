//! The command lines a model writes.

/// One line of a model's answer.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Line {
    Click(u8),
    /// `kept`: with the text kept earlier after it. `over`: in place of what the box holds.
    Type {
        at: u8,
        text: String,
        kept: bool,
        over: bool,
    },
    /// Remember the window's text.
    Keep,
    Enter,
    Scroll {
        down: bool,
    },
    Open {
        what: String,
        account: Option<String>,
    },
    Search(String),
    /// Look this up in the place just opened.
    Find(String),
    /// A command Cay's own rules or another goal take.
    Do(String),
    /// Fill the screen with the player in the window, or leave that.
    FullScreen {
        on: bool,
    },
    /// The browser's page before this one.
    Back,
    Here,
    /// The words were not meant for this PC.
    Ignore,
    Wait,
    /// A question, and answers to pick from.
    Ask(String, Vec<String>),
    Done(String),
}

/// The answer's command lines. Words around them are skipped, as small models add some, but a "type" or a
/// "click" that can't be read ends them: an "enter" after it would send what the box held before.
pub(super) fn lines(reply: &str) -> Vec<Line> {
    read(reply).0
}

/// What an answer ends with.
#[derive(PartialEq, Eq)]
enum End {
    Command,
    /// A text in quotes that goes on.
    Open,
    Words,
}

/// The commands of an answer, and what comes last in it. A text may be written over several lines.
fn read(reply: &str) -> (Vec<Line>, End) {
    let (mut out, mut end) = (Vec::new(), End::Words);
    // A blank last line counts, which `lines` leaves out.
    let mut rest = reply.split('\n').map(|l| l.trim_end_matches('\r'));
    while let Some(first) = rest.next() {
        let mut whole = first.to_owned();
        let mut found = line(first);
        while found.is_none() && goes_on(&whole) {
            // A command inside what was never closed is one, not part of the text.
            let Some(next) = rest.next().filter(|l| line(l).is_none()) else {
                return (out, End::Open);
            };
            whole = format!("{whole}\n{next}");
            found = line(&whole);
        }
        end = match found {
            Some(l) => {
                out.push(l);
                End::Command
            }
            None if acts_on_a_thing(first) => return (out, End::Words),
            None => End::Words,
        };
    }
    (out, end)
}

/// Whether a command that ends in a text has opened its quotes and not closed them.
fn goes_on(s: &str) -> bool {
    let s = s.trim_start().trim_start_matches('`');
    let Some((before, text)) = s.split_once('"') else {
        return false;
    };
    let mut before = before.split_whitespace();
    let (word, n) = (before.next().map(str::to_lowercase), before.next());
    let opens = match word.as_deref() {
        Some("type") => n.is_some_and(|n| number(n).is_some_and(|(_, after)| after.is_empty())),
        Some("done" | "ask") => n.is_none(),
        _ => false,
    };
    opens && before.next().is_none() && !text.contains('"')
}

fn acts_on_a_thing(s: &str) -> bool {
    let s = s.trim().trim_matches('`').trim().to_lowercase();
    let after = s.strip_prefix("type ").or_else(|| s.strip_prefix("click "));
    after.is_some_and(|a| {
        a.trim_start()
            .trim_start_matches('#')
            .starts_with(|c: char| c.is_ascii_digit())
    })
}

/// What the character after a backslash stands for, put at the end of `out`. Only a quote and another
/// backslash need one, so any other is a real one, and in a path "\n" is the start of a name.
fn unescape(c: char, out: &mut String) {
    let word = out.rsplit(char::is_whitespace).next().unwrap_or_default();
    let in_path = word.contains(":\\") || word.ends_with(':') || word.starts_with('\\');
    match c {
        '"' | '\\' => out.push(c),
        'n' if !in_path => out.push('\n'),
        c => out.extend(['\\', c]),
    }
}

/// How each line that may come after another begins.
const NEXT: [&str; 6] = ["click", "type", "enter", "fullscreen", "open", "done"];

/// Whether an answer still being written holds all the steps that are read of it. More may follow a press
/// or typed text; after any other command, or once the model goes on to explain, nothing does.
pub(super) fn all_steps(reply: &str) -> bool {
    let (written, begun) = reply.rsplit_once('\n').unwrap_or(("", reply));
    let more = |l: &Line| {
        matches!(
            l,
            Line::Click(_) | Line::Type { .. } | Line::Enter | Line::FullScreen { .. } | Line::Keep
        )
    };
    let (read, end) = read(written);
    let Some(last) = read.last().filter(|_| end != End::Open) else {
        return false;
    };
    let explains = end == End::Words;
    let begun = begun.trim_start().trim_matches('`').to_lowercase();
    let word = begun.split_once(char::is_whitespace).map(|(w, _)| w);
    !more(last) || explains || word.is_some_and(|w| !NEXT.contains(&w))
}

/// Whether an answer still being written holds a whole yes, or a no with a sentence that says why. Some
/// models go on for a paragraph after either.
pub(super) fn a_verdict(reply: &str) -> bool {
    let reply = reply.trim_start().to_lowercase();
    let after = |word| {
        let after = reply.strip_prefix(word)?;
        after
            .starts_with(|c: char| !c.is_alphanumeric())
            .then_some(after)
    };
    let sentence = |s: &str| {
        let s = s.trim_start_matches(|c: char| !c.is_alphanumeric());
        s.contains(". ") || s.contains('\n')
    };
    after("yes").is_some() || after("no").is_some_and(sentence)
}

pub(super) fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The words in the double quotes `s` starts with, and what follows them.
fn quoted(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &s[i + 1..])),
            '\\' => unescape(chars.next()?.1, &mut out),
            c => out.push(c),
        }
    }
    None
}

/// The same up to the last quote: models forget to escape the ones inside, and half a message must not
/// be typed for the whole.
fn quoted_whole(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let end = s.rfind('"').filter(|&i| i > 0)?;
    let inside = s.strip_prefix('"')?.get(..end - 1)?;
    let mut out = String::new();
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(c) = chars.next() {
                    unescape(c, &mut out);
                }
            }
            c => out.push(c),
        }
    }
    Some((out, &s[end + 1..]))
}

/// Every quoted text in `s`, one after the other. Quotes inside one may be unescaped, as above.
fn quotes(s: &str) -> Vec<String> {
    let parts = s.trim().replace("\", \"", "\" \"");
    let parts = parts.split("\" \"").map(|p| p.trim_matches('"'));
    let text = parts.filter_map(|p| {
        let (text, _) = quoted_whole(&format!("\"{p}\""))?;
        Some(text.trim().to_owned())
    });
    text.filter(|t| !t.is_empty()).collect()
}

/// The number `s` starts with, and what follows it.
fn number(s: &str) -> Option<(u8, &str)> {
    let s = s.trim_start_matches('#');
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    Some((s[..end].parse().ok()?, &s[end..]))
}

fn line(s: &str) -> Option<Line> {
    let s = s.trim().trim_matches('`').trim();
    let (word, rest) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
    let rest = rest.trim();
    let text = || {
        quoted_whole(rest)
            .map(|(t, _)| t)
            .filter(|t| !t.trim().is_empty())
    };
    // A word alone is a command only with nothing after it: "Wait for the page" is not one.
    let alone = |l: Line| rest.is_empty().then_some(l);
    match word.to_lowercase().as_str() {
        "click" => {
            // The thing's role and name may follow, but "click 0 is not needed" is no click.
            let (n, after) = number(rest)?;
            let (role, name) = after.split_once('"').unwrap_or((after, ""));
            let named = name.ends_with('"') && role.split_whitespace().count() < 2;
            let bare = after.trim_matches(['.', ' ']).is_empty();
            (named || bare).then_some(Line::Click(n))
        }
        "type" => {
            let (n, after) = number(rest)?;
            let (text, after) = quoted_whole(after)?;
            let after = after.trim().trim_end_matches('.');
            let kept = after.eq_ignore_ascii_case("kept");
            let over = after.eq_ignore_ascii_case("over");
            // Anything else says the text went on, and a part of it must not pass for all of it.
            (kept || over || after.is_empty()).then_some(Line::Type {
                at: n,
                text,
                kept,
                over,
            })
        }
        "find" => text().map(Line::Find),
        "enter" => alone(Line::Enter),
        "back" => alone(Line::Back),
        "here" => alone(Line::Here),
        "ignore" => alone(Line::Ignore),
        "keep" => alone(Line::Keep),
        "wait" => alone(Line::Wait),
        "fullscreen" => match rest.to_lowercase().as_str() {
            "on" => Some(Line::FullScreen { on: true }),
            "off" => Some(Line::FullScreen { on: false }),
            _ => None,
        },
        "scroll" => match rest.to_lowercase().as_str() {
            "up" => Some(Line::Scroll { down: false }),
            "down" | "" => Some(Line::Scroll { down: true }),
            _ => None,
        },
        "open" => {
            let (what, after) = quoted(rest).filter(|(t, _)| !t.trim().is_empty())?;
            let after = after.trim_start();
            let account = after.strip_prefix("as ").and_then(quoted);
            // Never without the profile it began to name.
            if after.starts_with("as") && account.is_none() {
                return None;
            }
            Some(Line::Open {
                what,
                account: account.map(|(a, _)| a).filter(|a| !a.trim().is_empty()),
            })
        }
        "search" => Some(Line::Search(text()?)),
        "do" => Some(Line::Do(text()?)),
        "ask" => {
            let mut parts = quotes(rest);
            (!parts.is_empty()).then(|| Line::Ask(parts.remove(0), parts))
        }
        "done" => Some(Line::Done(text()?)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_still_being_written_is_enough_once_its_command_is_whole() {
        for (reply, want) in [
            ("click 1", false),
            ("click 12\n", false),
            ("click 12\ndone \"It", false),
            ("click 12\ndone \"It is on.\"\n", true),
            ("click 12\n\n", true),
            ("click 12\nThis opens", true),
            ("back\n", true),
            ("keep\nopen \"a.test\"\n", true),
            ("I'll look.\n", false),
            ("type 3 \"hi\"\n", false),
            ("type 3 \"hi\"\nenter\n", false),
            ("done \"It is \nstill", false),
            ("click 1\ntype 3 \"eggs\nmilk\n", false),
            ("type 3 \"eggs\nmilk\"\nenter\n", false),
            ("type 3 \"eggs\nmilk\"\nThis is", true),
        ] {
            assert_eq!(all_steps(reply), want, "{reply}");
        }
        for (reply, want) in [
            ("Yes", false),
            ("yes, it", true),
            ("yesterday ", false),
            ("no. The page", false),
            ("No. The page is empty. The", true),
        ] {
            assert_eq!(a_verdict(reply), want, "{reply}");
        }
    }

    #[test]
    fn nothing_after_a_command_that_cannot_be_read_runs() {
        for reply in [
            "type 3 hello\nenter",
            "click 3 or 4\nenter",
            // A text that is never closed.
            "type 3 \"eggs\nmilk",
            "type 3 \"eggs\nclick 4 button \"Send\"",
            // An answer cut off at its limit.
            "click 1…",
            "type 3 \"say \"hi\" to…",
            "open \"github.com\" as \"coll…",
        ] {
            assert_eq!(lines(reply), [], "{reply}");
        }
        let list = |text: &str, over| Line::Type {
            at: 3,
            text: text.into(),
            kept: false,
            over,
        };
        assert_eq!(
            lines("type 3 \"eggs\nmilk\"\nenter"),
            [list("eggs\nmilk", false), Line::Enter]
        );
        assert_eq!(
            lines("type 3 \"eggs\n\nmilk\" over\ndone \"Both\nare in.\""),
            [
                list("eggs\n\nmilk", true),
                Line::Done("Both\nare in.".into())
            ]
        );
        assert_eq!(
            lines("Type the name first.\nclick 4"),
            [Line::Click(4)],
            "words are no command"
        );
    }

    #[test]
    fn a_path_keeps_its_backslashes() {
        for (said, want) in [
            (r#""C:\Temp\new.txt""#, r"C:\Temp\new.txt"),
            (r#""C:\\Temp\\new.txt""#, r"C:\Temp\new.txt"),
            (r#""C:\new folder""#, r"C:\new folder"),
            (r#""see D:\notes\nov.md""#, r"see D:\notes\nov.md"),
            (r#""one\ntwo""#, "one\ntwo"),
            (r#""a \"b\" c""#, "a \"b\" c"),
        ] {
            assert_eq!(quoted_whole(said).map(|t| t.0).as_deref(), Some(want));
            assert_eq!(quoted(said).map(|t| t.0).as_deref(), Some(want), "{said}");
        }
    }

    #[test]
    fn every_command_reads_and_prose_does_not() {
        let open = |what: &str, account: Option<&str>| Line::Open {
            what: what.into(),
            account: account.map(Into::into),
        };
        for (said, want) in [
            ("click 12", Line::Click(12)),
            ("Click #130 \"Next\"", Line::Click(130)),
            ("click 4 link \"Next\"", Line::Click(4)),
            ("`enter`", Line::Enter),
            (
                "type 3 \"a \\\"b\\\" c\"",
                Line::Type {
                    at: 3,
                    text: "a \"b\" c".into(),
                    kept: false,
                    over: false,
                },
            ),
            (
                "type 3 \"\"",
                Line::Type {
                    at: 3,
                    text: String::new(),
                    kept: false,
                    over: false,
                },
            ),
            (
                "type 3 \"7 pm\" over",
                Line::Type {
                    at: 3,
                    text: "7 pm".into(),
                    kept: false,
                    over: true,
                },
            ),
            ("fullscreen on", Line::FullScreen { on: true }),
            ("scroll up", Line::Scroll { down: false }),
            ("scroll down", Line::Scroll { down: true }),
            ("open \"github.com\"", open("github.com", None)),
            (
                "open \"a.org\" as \"college\"",
                open("a.org", Some("college")),
            ),
            ("search \"red kettle\"", Line::Search("red kettle".into())),
            ("back", Line::Back),
            ("here", Line::Here),
            ("ignore", Line::Ignore),
            ("find \"red cups\"", Line::Find("red cups".into())),
            ("wait", Line::Wait),
            ("ask \"Which one?\"", Line::Ask("Which one?".into(), vec![])),
            (
                "ask \"Which Rahul?\" \"Rahul Sharma\" \"Rahul \\\"RV\\\" Verma\"",
                Line::Ask(
                    "Which Rahul?".into(),
                    vec!["Rahul Sharma".into(), "Rahul \"RV\" Verma".into()],
                ),
            ),
            ("done \"It is 4.\"", Line::Done("It is 4.".into())),
            // Quotes inside that nobody escaped.
            (
                "ask \"No \"green kettle\" here.\"",
                Line::Ask("No \"green kettle\" here.".into(), vec![]),
            ),
            (
                "type 3 \"say \"hi\" to\" kept",
                Line::Type {
                    at: 3,
                    text: "say \"hi\" to".into(),
                    kept: true,
                    over: false,
                },
            ),
        ] {
            assert_eq!(lines(said), [want], "{said}");
        }
        for not in [
            "I will click the button",
            "wait for the page",
            "click next",
            "click 0 is not needed; go back",
            "click 0 is not \"Next\"",
            "click 900",
            "type 3 hello",
            "open \"\"",
            "done",
            "done \"",
            "scroll sideways",
            "back to the list",
            "ignore the noise",
            "",
        ] {
            assert!(lines(not).is_empty(), "{not}");
        }
    }

    #[test]
    fn commands_are_found_between_other_words() {
        let reply = "Sure:\n```\ntype 2 \"otters\"\nenter\n```";
        assert_eq!(
            lines(reply),
            [
                Line::Type {
                    at: 2,
                    text: "otters".into(),
                    kept: false,
                    over: false,
                },
                Line::Enter
            ]
        );
    }
}
