//! The model router's reading of a reply (docs/architecture.md, "Route lines"): the suffix it is sent,
//! the margin it had, and what a returned line means. A line is decoded first with no grammar; one that
//! does not parse is decoded once more under the grammar, and nothing is acted on from an unparsed line.

use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::text::Transcript;

use crate::grammar::{ParseError, Request, parse_plan};
use crate::llm::{StopReason, TokenProbs};

/// Which decode of the line this was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// No grammar: the fast path, for a model trained on the format.
    Free,
    /// Under the request's grammar: the one retry.
    Grammar,
}

/// What a reply means.
#[derive(Debug, PartialEq)]
pub enum Verdict {
    Plan(Plan),
    /// The model said no skill fits.
    NoSkill,
    /// Decode once more under the grammar.
    Retry,
    /// The grammar's decode did not parse either: say so, never loop.
    GiveUp,
}

/// The command with each word numbered from 1, as the line's spans count them.
pub fn suffix(t: &Transcript) -> String {
    let words: Vec<String> = t
        .words
        .iter()
        .enumerate()
        .map(|(n, w)| format!("{}:{}", n + 1, w.w))
        .collect();
    format!("transcript: {}", words.join(" "))
}

/// How far the first token's choice stood above the next best, as a probability difference. 1.0 when
/// the server sent no alternatives, which only a request without `n_probs` gets.
pub fn margin(first: Option<&TokenProbs>) -> f32 {
    let Some(p) = first else {
        return 1.0;
    };
    let chosen = p.token.logprob.exp();
    let next = p
        .top
        .iter()
        .filter(|t| t.id != p.token.id)
        .map(|t| t.logprob.exp())
        .fold(0.0f32, f32::max);
    (chosen - next).clamp(0.0, 1.0)
}

/// Reads a reply. A line cut off by its token cap never counts, even if what arrived parses: the
/// model had more to say.
pub fn read(
    text: &str,
    stop: StopReason,
    set: &ManifestSet,
    req: &Request,
    source: PlanSource,
    attempt: Attempt,
) -> Verdict {
    let parsed = if stop == StopReason::Length {
        None
    } else {
        Some(parse_plan(text, set, req, source))
    };
    match (parsed, attempt) {
        (Some(Ok(plan)), _) => Verdict::Plan(plan),
        (Some(Err(ParseError::NoSkill)), _) => Verdict::NoSkill,
        (_, Attempt::Free) => Verdict::Retry,
        (_, Attempt::Grammar) => Verdict::GiveUp,
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use cay_skill_api::manifest::Manifest;
    use cay_skill_api::plan::Backend;
    use cay_skill_api::text::Word;

    use super::*;
    use crate::grammar::{LocalNow, Mode};
    use crate::llm::{ModelText, TokenProb};

    fn set() -> ManifestSet {
        let m = Manifest::from_toml(include_str!("../../../../skills/app.launch.toml")).unwrap();
        ManifestSet::new(vec![m]).unwrap()
    }

    fn transcript(text: &str) -> Transcript {
        Transcript {
            words: text
                .split(' ')
                .map(|w| Word {
                    w: w.into(),
                    t0: None,
                    t1: None,
                })
                .collect(),
            script_share: 1.0,
            utt_id: 0,
        }
    }

    fn verdict(line: &str, stop: StopReason, attempt: Attempt) -> Verdict {
        let t = transcript("please open notepad");
        let req = Request {
            transcript: &t,
            list: None,
            mode: Mode::Route {
                chain: true,
                triggers: false,
            },
            bridge: false,
            now: LocalNow {
                utc: UNIX_EPOCH,
                offset_s: 0,
            },
        };
        let source = PlanSource::L2 {
            margin: 0.5,
            backend: Backend::Cpu,
        };
        read(line, stop, &set(), &req, source, attempt)
    }

    #[test]
    fn a_line_that_parses_is_a_plan_on_either_attempt() {
        for a in [Attempt::Free, Attempt::Grammar] {
            assert!(matches!(
                verdict("o|3", StopReason::Stop, a),
                Verdict::Plan(_)
            ));
        }
    }

    #[test]
    fn no_skill_is_an_answer_and_is_not_retried() {
        assert_eq!(
            verdict("-", StopReason::Stop, Attempt::Free),
            Verdict::NoSkill
        );
    }

    #[test]
    fn an_unparsed_line_is_retried_once_then_given_up() {
        let chat = "Sure, I can open that for you.";
        assert_eq!(
            verdict(chat, StopReason::Stop, Attempt::Free),
            Verdict::Retry
        );
        assert_eq!(
            verdict(chat, StopReason::Stop, Attempt::Grammar),
            Verdict::GiveUp
        );
    }

    #[test]
    fn a_span_past_the_command_is_not_acted_on() {
        assert_eq!(
            verdict("o|9", StopReason::Stop, Attempt::Free),
            Verdict::Retry
        );
    }

    #[test]
    fn a_line_cut_off_by_the_cap_is_not_acted_on_even_if_it_parses() {
        assert_eq!(
            verdict("o|3", StopReason::Length, Attempt::Free),
            Verdict::Retry
        );
        assert_eq!(
            verdict("o|3", StopReason::Length, Attempt::Grammar),
            Verdict::GiveUp
        );
    }

    #[test]
    fn the_suffix_numbers_words_from_one() {
        assert_eq!(
            suffix(&transcript("open note pad")),
            "transcript: 1:open 2:note 3:pad"
        );
    }

    fn prob(id: u32, p: f32) -> TokenProb {
        TokenProb {
            id,
            text: ModelText::default(),
            logprob: p.ln(),
        }
    }

    #[test]
    fn the_margin_is_the_lead_over_the_next_best_token() {
        let p = TokenProbs {
            token: prob(1, 0.75),
            top: vec![prob(1, 0.75), prob(2, 0.25), prob(3, 0.1)],
        };
        assert!((margin(Some(&p)) - 0.5).abs() < 1e-5);
        assert_eq!(margin(None), 1.0);
    }
}
