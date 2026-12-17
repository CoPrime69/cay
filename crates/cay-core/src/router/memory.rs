//! Commands about Cay's own memory: "remember that ...", "my thesis folder is ...", "what do you know
//! about me", "forget my ...". Only words the user typed or said reach this, never a page's or an
//! agent's. It finds which words are the statement; the `memory` skills read it.

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::SkillId;
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::text::Transcript;

/// "My ... is ..." is something to keep by itself only when it names one of these, since "my screen is
/// frozen" is not.
const NAMED: &[&str] = &["folder", "directory", "profile", "account", "app"];

/// Which words are the skill's one argument, by position.
type Found = (&'static str, &'static str, Option<(usize, usize)>);

/// The plan that keeps a statement, whether or not it says "remember".
pub fn save(t: &Transcript) -> Option<Plan> {
    let told = plan(t).filter(|p| &*p.lines[0].skill.0 == "memory.save");
    told.or_else(|| finish(t, ("memory.save", "what", Some((0, t.words.len())))))
}

pub fn plan(t: &Transcript) -> Option<Plan> {
    let words: Vec<String> = t
        .words
        .iter()
        .map(|w| {
            let w = w.w.to_lowercase();
            w.trim_matches(|c: char| !c.is_alphanumeric()).to_string()
        })
        .collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    finish(t, read(&words)?)
}

fn finish(t: &Transcript, (skill, arg, at): Found) -> Option<Plan> {
    let mut args = Args::default();
    if let Some((from, to)) = at {
        let span = t.span(u16::try_from(from + 1).ok()?, u16::try_from(to).ok()?)?;
        let said: Vec<&str> = t.words[from..to].iter().map(|w| &*w.w).collect();
        let value = ArgValue::Text(said.join(" "));
        let heard = ArgProvenance::Transcript(span);
        args.0.insert(arg.into(), Arg::new(value, heard)?);
    } else if !arg.is_empty() {
        let span = t.span(1, u16::try_from(t.words.len()).ok()?)?;
        let value = ArgValue::Enum(arg.into());
        let heard = ArgProvenance::Transcript(span);
        args.0.insert("state".into(), Arg::new(value, heard)?);
    }
    Some(Plan {
        source: PlanSource::L0,
        lines: vec![PlanLine {
            skill: SkillId(skill.into()),
            args,
            refs: Vec::new(),
        }],
        transcript: t.clone(),
        list_version: None,
        wants_draft: false,
    })
}

/// The skill, the argument's name (or the state to set) and its words.
fn read(words: &[&str]) -> Option<Found> {
    let n = words.len();
    let save = |from| Some(("memory.save", "what", Some((from, n))));
    match words {
        ["please", rest @ ..] => {
            let (skill, arg, at) = read(rest)?;
            Some((skill, arg, at.map(|(from, to)| (from + 1, to + 1))))
        }
        ["remember", "to", ..] => None,
        ["remember" | "note", "that", _, _, ..] => save(2),
        ["remember", _, _, ..] => save(1),
        ["yaad", "rakhna" | "rakho", "ki" | "ke", _, _, ..] => save(3),
        ["yaad", "rakhna" | "rakho", _, _, ..] => save(2),
        ["when", "i", "say", _, _, _, ..] => save(0),
        [
            "i",
            "keep" | "put" | "save" | "store",
            "my",
            _,
            "in" | "inside" | "on",
            _,
            ..,
        ] => save(0),
        ["mere", "baare", "mein", "kya", ..] => Some(("memory.recall", "", None)),
        ["my" | "our" | "mera" | "meri" | "mere", rest @ ..] => {
            let is = rest.iter().position(|w| ["is", "hai"].contains(w))?;
            if is > 0 && matches!(rest[is + 1..], ["saved", "as", _, ..]) {
                return save(0);
            }
            let names = is > 0 && NAMED.contains(&rest[is - 1]) && is + 1 < rest.len();
            names.then(|| save(0)).flatten()
        }
        ["forget", "everything"]
        | ["forget", "everything", "you", "know", ..]
        | ["forget", "everything", "about", "me"]
        | ["sab", "bhool", "jao"] => Some(("memory.forget_all", "", None)),
        ["forget", "it" | "that" | "this"] => None,
        ["forget", "that" | "about", _, ..] => Some(("memory.forget", "what", Some((2, n)))),
        ["forget", "my", _, ..] => Some(("memory.forget", "what", Some((1, n)))),
        ["stop", "learning"] | ["stop", "learning", "about", "me"] => {
            Some(("memory.learning", "off", None))
        }
        ["start", "learning"] | ["start", "learning", "about", "me"] => {
            Some(("memory.learning", "on", None))
        }
        ["what", "do", "you", "know" | "remember"]
        | ["what", "do", "you", "know" | "remember", "about", "me"]
        | ["what", "have", "you", "learned", ..] => Some(("memory.recall", "", None)),
        ["what", "do", "you", "know" | "remember", "about", _, ..] => {
            Some(("memory.recall", "about", Some((5, n))))
        }
        ["do", "you", "remember", _, ..] => Some(("memory.recall", "about", Some((3, n)))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use cay_skill_api::text::Word;

    use super::*;

    fn read(text: &str) -> String {
        let t = Transcript {
            words: text
                .split_whitespace()
                .map(|w| Word {
                    w: w.into(),
                    t0: None,
                    t1: None,
                })
                .collect(),
            script_share: 1.0,
            utt_id: 0,
        };
        let Some(p) = plan(&t) else {
            return "-".into();
        };
        let arg = p.lines[0].args.0.values().next().map(|a| match a.value() {
            ArgValue::Text(s) | ArgValue::Enum(s) => s.clone(),
            _ => unreachable!(),
        });
        format!("{}({})", p.lines[0].skill.0, arg.unwrap_or_default())
    }

    #[test]
    fn what_is_said_to_memory_is_read_and_nothing_else_is() {
        for (text, want) in [
            ("Remember that I like tea.", "memory.save(I like tea.)"),
            (
                "please remember my bus is at 8",
                "memory.save(my bus is at 8)",
            ),
            (
                "yaad rakhna ki mera bus 8 baje hai",
                "memory.save(mera bus 8 baje hai)",
            ),
            (
                "my mummy's WhatsApp is saved as Mata Z",
                "memory.save(my mummy's WhatsApp is saved as Mata Z)",
            ),
            (
                "My thesis folder is documents/uni",
                "memory.save(My thesis folder is documents/uni)",
            ),
            (
                "when I say vs I mean visual studio",
                "memory.save(when I say vs I mean visual studio)",
            ),
            ("remember to call mom", "-"),
            ("my screen is frozen", "-"),
            ("what do you know about me?", "memory.recall()"),
            ("what do you know about my bus", "memory.recall(my bus)"),
            ("forget my bus", "memory.forget(my bus)"),
            ("forget that I like tea", "memory.forget(I like tea)"),
            ("forget that", "-"),
            ("forget everything", "memory.forget_all()"),
            ("stop learning", "memory.learning(off)"),
            ("open notepad", "-"),
        ] {
            assert_eq!(read(text), want, "{text}");
        }
    }
}
