//! What "Show details" on an Error card holds: an error code and the step. Both are Cay's own words
//! and numbers, so nothing the user said, wrote or has ever gets there.

use cay_core::sched::FailWhy;
use cay_core::skills::SkillRegistry;
use cay_skill_api::ids::SkillId;

use super::{Job, Running};
use crate::island::Details;

/// What the worker said about the step that failed.
pub(super) struct Failed {
    pub line: usize,
    pub code: String,
    pub skill: Option<SkillId>,
}

pub(super) fn details(t: &Running, why: FailWhy, registry: &SkillRegistry) -> Details {
    let code = match (why, &t.failed) {
        (FailWhy::StepFailed, Some(f)) => f.code.clone(),
        // A planner that can't go on says why, and no step of its failed.
        (FailWhy::StepFailed, None) if t.why.is_some() => "stopped".into(),
        // A task past its limit fails with no word from its worker.
        (FailWhy::StepFailed | FailWhy::StepTimedOut, _) => "timed out".into(),
        (FailWhy::MayHaveRun, _) => "may have run".into(),
    };
    let failed = t.failed.as_ref().filter(|_| why == FailWhy::StepFailed);
    // An undo has no steps the user saw.
    let step = matches!(t.job, Some(Job::Plan(_))).then(|| {
        let skill = failed.and_then(|f| f.skill.as_ref());
        // The manifest's own summary. A name no manifest has could be anything, so it is left out.
        let what = skill.and_then(|id| registry.manifests().get(&id.0));
        (
            failed.map_or(t.step, |f| f.line) + 1,
            what.map(|m| m.summary.clone()),
        )
    });
    Details { code, step }
}
