//! A plan: the skill lines the router built from one command, before the executor runs them.

use crate::args::Args;
use crate::ids::{ListVersion, SkillId, TriggerId};
use crate::manifest::ArgName;
use crate::text::Transcript;

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub source: PlanSource,
    pub lines: Vec<PlanLine>,
    /// The command this plan was built from; every `Transcript` provenance points into it.
    pub transcript: Transcript,
    /// The element list this plan's `Elem` arguments were read from, if any.
    pub list_version: Option<ListVersion>,
    /// The command ended in the draft suffix: Cay writes the text, then waits for "send it".
    pub wants_draft: bool,
}

/// One step: a skill and its arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanLine {
    pub skill: SkillId,
    pub args: Args,
    /// Arguments filled from an earlier line's output: the argument and that line's index.
    pub refs: Vec<(ArgName, usize)>,
}

/// Who built this plan.
#[derive(Clone, Debug, PartialEq)]
pub enum PlanSource {
    /// The rules router.
    L0,
    /// The model router, with its margin over the next guess and the backend it ran on.
    L2 { margin: f32, backend: Backend },
    /// A saved trigger.
    Trigger(TriggerId),
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Backend {
    Cuda,
    Vulkan,
    Cpu,
}
