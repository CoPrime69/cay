//! The prefix for a router that was not fine-tuned on the format. The trained prefix in the parent module
//! names every skill and shows no route lines, which a fine-tuned model doesn't need; an unmodified model
//! given it writes no route line at all. This one names only the skills `cay.exe` can run and shows each
//! one's lines, read through its patterns. The same manifests give the same bytes.

use std::fmt::Write;

use cay_skill_api::manifest::{ArgKind, Manifest, ManifestSet};

const INTRO: &str = "You are Cay's router. Read the numbered command and output one route line \
and nothing else. Never explain. Choose the skill that does what the command asks, however it is \
worded. If no skill does, output -";

const RULES: &str = "## Rules
A line is the skill's id, then one |-separated field per argument given, in the order listed.
A name or span argument is the word positions of its words: 4, or 2-5 for several words. An enum argument is one of its values. An int argument is digits.
The positions point at the words that name the thing, wherever they are, never at the words around them: for a skill X with a name argument, transcript: 1:please 2:start 3:Vega 4:Studio 5:for 6:me gives X|3-4
Leave out an optional argument that was not said. A skill with no arguments given is its id alone.
A command no skill fits gives -
transcript: 1:what 2:is 3:the 4:weather gives -";

/// The instructions and one block per skill, in the set's order.
pub fn prefix(set: &ManifestSet) -> String {
    let mut out = format!("{INTRO}\n\n## Skills\n");
    for m in set.iter() {
        block(&mut out, m);
    }
    out.push_str(RULES);
    out
}

fn block(out: &mut String, m: &Manifest) {
    let args: Vec<String> = m
        .args
        .iter()
        .map(|(name, a)| {
            let kind = match a.kind {
                ArgKind::Enum => {
                    format!(
                        "one of {}",
                        a.values.as_deref().unwrap_or_default().join("/")
                    )
                }
                other => format!("{other:?}").to_lowercase(),
            };
            let optional = if a.optional { ", optional" } else { "" };
            format!("{name} ({kind}{optional})")
        })
        .collect();
    let _ = writeln!(
        out,
        "id {}: {}. Arguments: {}.",
        m.short,
        m.summary,
        if args.is_empty() {
            "none".to_string()
        } else {
            args.join(", ")
        }
    );
    for e in m.examples.iter().take(2) {
        if let Some(line) = example_line(m, e) {
            let _ = writeln!(out, "transcript: {} gives {line}", numbered(e));
        }
    }
    out.push('\n');
}

fn numbered(text: &str) -> String {
    text.split_whitespace()
        .enumerate()
        .map(|(n, w)| format!("{}:{w}", n + 1))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The route line of a manifest's example, read through its patterns; `None` when no pattern fits it,
/// and the prefix then leaves it out rather than show a guess.
fn example_line(m: &Manifest, example: &str) -> Option<String> {
    let words: Vec<&str> = example.split_whitespace().collect();
    m.patterns.iter().find_map(|p| line_through(m, p, &words))
}

fn line_through(m: &Manifest, pattern: &str, words: &[&str]) -> Option<String> {
    let parts: Vec<&str> = pattern.split_whitespace().collect();
    let mut slots: Vec<(&str, usize, usize)> = Vec::new();
    let mut at = 0;
    for (i, part) in parts.iter().enumerate() {
        match part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            Some(slot) => {
                // A slot runs up to the next fixed word, or to the end.
                let end = match parts.get(i + 1) {
                    Some(next) => {
                        (at + 1..words.len()).find(|&e| words[e].eq_ignore_ascii_case(next))?
                    }
                    None => words.len(),
                };
                if end <= at {
                    return None;
                }
                slots.push((slot, at, end));
                at = end;
            }
            None => {
                if !words.get(at)?.eq_ignore_ascii_case(part) {
                    return None;
                }
                at += 1;
            }
        }
    }
    if at != words.len() {
        return None;
    }
    let mut line = m.short.to_string();
    for (name, arg) in m.args.iter() {
        let Some(&(_, mut from, to)) = slots.iter().find(|(s, _, _)| *s == &**name) else {
            if arg.optional {
                continue;
            }
            return None;
        };
        // A name's span covers the entity's own words, not "my".
        if arg.kind == ArgKind::Name && to > from + 1 && words[from].eq_ignore_ascii_case("my") {
            from += 1;
        }
        let field = match arg.kind {
            ArgKind::Name | ArgKind::Span if to == from + 1 => (from + 1).to_string(),
            ArgKind::Name | ArgKind::Span => format!("{}-{to}", from + 1),
            ArgKind::Enum if to == from + 1 => {
                let word = words[from].to_lowercase();
                arg.values.as_ref()?.iter().find(|v| **v == word)?.clone()
            }
            _ => return None,
        };
        line.push('|');
        line.push_str(&field);
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(tomls: &[&str]) -> ManifestSet {
        ManifestSet::new(
            tomls
                .iter()
                .map(|t| Manifest::from_toml(t).unwrap())
                .collect(),
        )
        .unwrap()
    }

    const OPEN: &str = include_str!("../../../../skills/app.launch.toml");
    const SCREEN: &str = include_str!("../../../../skills/display.topology.toml");
    const FOLDER: &str = include_str!("../../../../skills/fs.mkdir.toml");
    const SOUND: &str = include_str!("../../../../skills/audio.output.toml");
    const EXAMPLES: &str = include_str!("../../tests/data/manifest_examples.tsv");

    #[test]
    fn each_skill_gets_its_id_summary_arguments_and_examples() {
        let p = prefix(&set(&[OPEN, SCREEN, FOLDER]));
        assert!(
            p.contains("id o: Open an app. Arguments: app (name)."),
            "{p}"
        );
        assert!(
            p.contains("mode (one of clone/extend/internal/external)"),
            "{p}"
        );
        assert!(p.contains("parent (name, optional)"), "{p}");
        assert!(p.contains("transcript: 1:open 2:Notion gives o|2"), "{p}");
    }

    #[test]
    fn an_example_line_agrees_with_the_table_of_expected_lines_or_is_left_out() {
        let set = set(&[OPEN, SCREEN, FOLDER, SOUND]);
        let mut shown = 0;
        for row in EXAMPLES.lines() {
            let f: Vec<&str> = row.split('\t').collect();
            let Some(m) = set.get(f[0]) else { continue };
            if let Some(line) = example_line(m, f[1]) {
                assert_eq!(line, f[3], "{}", f[1]);
                shown += 1;
            }
        }
        assert!(
            shown >= 4,
            "only {shown} examples read through their patterns"
        );
    }

    #[test]
    fn an_example_no_pattern_fits_gives_no_line() {
        let set = set(&[OPEN]);
        let m = set.get("app.launch").unwrap();
        assert_eq!(example_line(m, "please launch Notion"), None);
        assert_eq!(example_line(m, "open"), None);
    }

    #[test]
    fn the_same_manifests_give_the_same_bytes() {
        assert_eq!(prefix(&set(&[OPEN, FOLDER])), prefix(&set(&[OPEN, FOLDER])));
    }

    #[test]
    fn a_changed_manifest_changes_the_prefix() {
        assert_ne!(prefix(&set(&[OPEN])), prefix(&set(&[OPEN, FOLDER])));
    }
}
