//! The router's prompt: the cached prefix, built only from the skill manifests, and the suffix each
//! call adds (docs/training.md, "The router's prompt"). The fine-tune trains on exactly these bytes.
//! `evals/router/prefix.txt` holds the current prefix for the Python tools, and a test keeps it equal.

pub mod plain;

use std::fmt::Write as _;

use cay_skill_api::manifest::{ArgKind, ArgSpec, Manifest, ManifestSet};
use cay_skill_api::skill::ElementList;
use cay_skill_api::text::Transcript;

const HEAD: &str = "You are Cay's router. Output exactly one line in the grammar. Never explain.
## Skills (id | name | summary | args | 2 examples)
";

const RULES: &str = "## Rules
A line is the id, then one |-separated field per argument given, in the order listed; ? marks an optional argument.
name and span fields are word positions in the transcript: 4 or 2-5. Names as heard; a span covers only the entity's own words.
enum fields are one of the listed values. int fields are the number. dur fields are 30m, 1h, 3d or at 18:30.
ref fields are $n, the output of plan line n, from 0. elem fields are an id from the elements. flag fields are -<span> to negate, or the switch's name.
t16.step takes one or two actions instead: k<id> click, t<id>|<span> type, e Enter, su and sd scroll.
End the last line with > when Cay must write the text from the words given.
A plan has 1 to 3 lines. A trigger line comes just before the line it runs. Only a chainable skill may be followed by another line.
If nothing fits or you are unsure, output -.
";

/// The cached part of every router call: instructions, one line per skill and the rules. The same
/// manifests always give the same bytes, so its hash can key a slot file.
pub fn prefix(set: &ManifestSet) -> String {
    let mut skills: Vec<&Manifest> = set.iter().collect();
    skills.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    let mut out = String::from(HEAD);
    for m in skills {
        let args: Vec<String> = m.args.iter().map(|(name, spec)| arg(name, spec)).collect();
        let args = if args.is_empty() {
            "-".to_string()
        } else {
            args.join(", ")
        };
        let examples: Vec<String> = m
            .examples
            .iter()
            .take(2)
            .map(|e| format!("\"{e}\""))
            .collect();
        let _ = writeln!(
            out,
            "{} | {} | {} | {args} | {}",
            m.short,
            m.id.0,
            m.summary,
            examples.join("; ")
        );
    }
    out.push_str(RULES);
    out
}

fn arg(name: &str, spec: &ArgSpec) -> String {
    let optional = if spec.optional { "?" } else { "" };
    let kind = match spec.kind {
        ArgKind::Span => "span".to_string(),
        ArgKind::Name => "name".to_string(),
        ArgKind::Enum => spec.values.as_deref().unwrap_or_default().join("/"),
        ArgKind::Elem => "elem".to_string(),
        ArgKind::Int => match (spec.min, spec.max) {
            (Some(lo), Some(hi)) => format!("int {lo}-{hi}"),
            _ => "int".to_string(),
        },
        ArgKind::Dur => "dur".to_string(),
        ArgKind::Ref => "ref".to_string(),
        ArgKind::Flag => "flag".to_string(),
    };
    format!("{name}{optional}:{kind}")
}

/// What one router call adds after the prefix: the context and the numbered transcript. App and
/// window are not known here yet, so they stay `-`, which is also what the fine-tune sees.
pub fn suffix(transcript: &Transcript, list: Option<&ElementList>) -> String {
    let elems = list.map_or(&[][..], |l| &l.elems[..]);
    let mut out = format!("context: app=- window=- list={} | ", elems.len());
    if !elems.is_empty() {
        let items: Vec<String> = elems
            .iter()
            .map(|e| format!("{} {} {}", e.id.0.symbol(), e.role, e.name))
            .collect();
        let _ = write!(out, "elements: {} | ", items.join("; "));
    }
    let words: Vec<String> = transcript
        .words
        .iter()
        .enumerate()
        .map(|(i, w)| format!("{}:{}", i + 1, w.w))
        .collect();
    let _ = write!(out, "transcript: {}", words.join(" "));
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use cay_skill_api::ids::{ElemId, ListVersion, ShortId};
    use cay_skill_api::skill::Element;
    use cay_skill_api::text::Word;
    use serde_json::Value;

    use super::*;

    fn root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
    }

    fn set() -> ManifestSet {
        ManifestSet::load_dir(&root().join("skills")).unwrap()
    }

    fn transcript(words: &[&str]) -> Transcript {
        Transcript {
            words: words
                .iter()
                .map(|w| Word {
                    w: (*w).to_string(),
                    t0: None,
                    t1: None,
                })
                .collect(),
            script_share: 1.0,
            utt_id: 0,
        }
    }

    #[test]
    fn the_prefix_has_a_line_per_skill_with_its_id_arguments_and_two_examples() {
        let text = prefix(&set());
        assert!(text.starts_with("You are Cay's router."), "{text}");
        let line = r#"w | net.wifi | Turn Wi-Fi on or off | state:on/off | "turn wifi off"; "wifi band karo""#;
        assert!(text.lines().any(|l| l == line), "{text}");
        let skills = text
            .lines()
            .filter(|l| !l.starts_with('#') && l.contains(" | "))
            .count();
        assert_eq!(skills, set().len());
    }

    #[test]
    fn optional_and_bounded_arguments_say_so() {
        let text = prefix(&set());
        let volume = text
            .lines()
            .find(|l| l.contains("| audio.volume |"))
            .unwrap();
        assert!(volume.contains(":int 0-100"), "{volume}");
        let optional = text.lines().filter(|l| l.contains("?:")).count();
        assert!(optional > 0, "{text}");
    }

    #[test]
    fn the_committed_prefix_is_the_built_one() {
        let committed = std::fs::read_to_string(root().join("evals/router/prefix.txt")).unwrap();
        assert!(
            committed == prefix(&set()),
            "evals/router/prefix.txt is stale: run `cay-bench router-assets --prefix evals/router/prefix.txt`"
        );
    }

    /// The cases the Python tools' test reads too, so both sides build the same bytes.
    #[test]
    fn the_suffix_matches_the_shared_cases() {
        let path = root().join("evals/router/suffix_cases.json");
        let cases: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for case in cases.as_array().unwrap() {
            let words: Vec<&str> = case["words"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w.as_str().unwrap())
                .collect();
            let elems: Vec<Element> = case["elements"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| Element {
                    id: ElemId(
                        ShortId::parse(e["id"].as_str().unwrap().chars().next().unwrap()).unwrap(),
                    ),
                    role: e["role"].as_str().unwrap().into(),
                    name: e["name"].as_str().unwrap().into(),
                })
                .collect();
            let list = (!elems.is_empty()).then(|| ElementList {
                version: ListVersion(1),
                url: String::new(),
                elems,
            });
            assert_eq!(
                suffix(&transcript(&words), list.as_ref()),
                case["suffix"].as_str().unwrap()
            );
        }
    }
}
