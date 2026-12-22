//! The command lines a model writes.

/// One line of a model's answer.
#[derive(Clone, PartialEq, Debug)]
pub(super) enum Line {
    Click(u8),
    /// `kept`: with the text kept earlier after it.
    Type {
        at: u8,
        text: String,
        kept: bool,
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
    Wait,
    /// A question, and answers to pick from.
    Ask(String, Vec<String>),
    Done(String),
}

/// The answer's command lines. Words around them are skipped, as small models add some.
pub(super) fn lines(reply: &str) -> Vec<Line> {
    reply.lines().filter_map(line).collect()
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
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                c => out.push(c),
            },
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
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            },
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
            Some(Line::Type {
                at: n,
                text,
                kept: after.trim().eq_ignore_ascii_case("kept"),
            })
        }
        "find" => text().map(Line::Find),
        "enter" => alone(Line::Enter),
        "back" => alone(Line::Back),
        "here" => alone(Line::Here),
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
                },
            ),
            (
                "type 3 \"\"",
                Line::Type {
                    at: 3,
                    text: String::new(),
                    kept: false,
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
                    kept: false
                },
                Line::Enter
            ]
        );
    }
}
