//! Shared test helpers: the shipped manifests and small builders.

use std::sync::OnceLock;
use std::time::Instant;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::card::{Card, Fingerprint};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{CardId, SkillId, TaskId};
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::skill::{Preview, PreviewLine, TargetDesc};
use cay_skill_api::text::{Transcript, UserText, Word};

use super::gate::{Gate, gate_for};
use super::{StepContext, StepPlan, TaskProvenance};

pub fn set() -> &'static ManifestSet {
    static SET: OnceLock<ManifestSet> = OnceLock::new();
    SET.get_or_init(|| {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
        ManifestSet::load_dir(dir.as_ref()).expect("the shipped skills load")
    })
}

pub fn m(id: &str) -> &'static Manifest {
    set().get(id).expect("a shipped skill")
}

pub fn transcript(s: &str) -> Transcript {
    let words = s
        .split(' ')
        .map(|w| Word {
            w: w.into(),
            t0: None,
            t1: None,
        })
        .collect();
    Transcript {
        words,
        script_share: 1.0,
        utt_id: 1,
    }
}

/// The words `from..=to` of `t`, as the router builds them.
pub fn said(t: &Transcript, from: u16, to: u16) -> Arg {
    let span = t.span(from, to).unwrap();
    let words: Vec<&str> = t.words[usize::from(from) - 1..usize::from(to)]
        .iter()
        .map(|w| w.w.as_str())
        .collect();
    text(&words.join(" "), ArgProvenance::Transcript(span))
}

pub fn arg(v: ArgValue, p: ArgProvenance) -> Arg {
    Arg::new(v, p).unwrap()
}

pub fn text(s: &str, p: ArgProvenance) -> Arg {
    arg(ArgValue::Text(s.into()), p)
}

pub fn args(items: Vec<(&str, Arg)>) -> Args {
    Args(items.into_iter().map(|(n, a)| (n.into(), a)).collect())
}

pub fn line(skill: &str, a: Args) -> PlanLine {
    PlanLine {
        skill: SkillId(skill.into()),
        args: a,
        refs: Vec::new(),
    }
}

pub fn plan(source: PlanSource, t: &Transcript, lines: Vec<PlanLine>) -> Plan {
    Plan {
        source,
        lines,
        transcript: t.clone(),
        list_version: None,
        wants_draft: false,
    }
}

pub fn prov(p: &Plan) -> TaskProvenance {
    TaskProvenance::new(p, set())
}

pub fn send_preview(full: &str) -> Preview {
    Preview {
        title: UserText("from the skill".into()),
        lines: Vec::new(),
        full_text: Some(UserText(full.into())),
        target: Some(TargetDesc {
            channel: "WhatsApp".into(),
            recipient: "Mom".into(),
            account: "college".into(),
        }),
        class: ActionClass::ExternalSend,
    }
}

pub fn plain_preview(class: ActionClass) -> Preview {
    Preview {
        title: UserText("title".into()),
        lines: vec![PreviewLine::Path("C:/notes".into(), 42)],
        full_text: None,
        target: None,
        class,
    }
}

pub fn chat() -> Fingerprint {
    Fingerprint::Chat {
        channel: "WhatsApp".into(),
        recipient_hash: [1; 32],
        account_hash: [2; 32],
        compose_empty: true,
    }
}

pub fn ctx<'a>(p: &'a TaskProvenance, step: &'a StepPlan, preview: &'a Preview) -> StepContext<'a> {
    StepContext {
        task: TaskId(1),
        prov: p,
        step,
        manifest: m(&step.skill.0),
        preview,
    }
}

pub fn gate(p: &TaskProvenance, step: &StepPlan, preview: &Preview, now: Instant) -> Gate {
    gate_for(&ctx(p, step, preview), chat(), CardId(1), now)
}

pub fn card_of(g: Gate) -> Card {
    match g {
        Gate::Card(c) => *c,
        other => panic!("expected a card, got {other:?}"),
    }
}
