//! The executor: what supervision a step gets, whether its arguments may be used, and the loop that
//! runs its steps (docs/architecture.md, "Executor"). `gate` and `provenance` are pure. The class
//! comes from the manifest or the classifier and the provenance from each `Arg`, so a model's output
//! decides neither.

use std::collections::BTreeSet;

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{AliasId, SkillId, TaskId};
use cay_skill_api::manifest::{Manifest, ManifestSet, SideEffect};
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::skill::Preview;
use cay_skill_api::text::{Transcript, UserText, WordSpan};

use crate::planner::{BROWSE, LAUNCH};
use crate::sched::Origin;

pub mod composite;
pub mod gate;
pub mod provenance;
pub mod screen;
pub mod step;

#[cfg(test)]
mod props;
#[cfg(test)]
mod step_tests;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;

/// The reads whose output is paths found on this PC. `route = "skill"` is not enough: `notion.search`
/// has it too.
const LOCAL_LISTINGS: &[&str] = &["fs.find_project", "py.find_venvs"];

/// One step about to run. Its class is computed here and cannot be set from outside.
#[derive(Clone, Debug)]
pub struct StepPlan {
    pub skill: SkillId,
    pub args: Args,
    class: ActionClass,
}

impl StepPlan {
    /// `classified` is the runtime classifier's answer for the element, if it looked. `unsure_elem`
    /// is true when the router picked the element under the click margin: the step then waits for
    /// "yes" even if its class would not. A composite has no class of its own: only its expanded
    /// steps run, so one that gets here is refused.
    pub fn new(
        m: &Manifest,
        args: Args,
        classified: Option<ActionClass>,
        unsure_elem: bool,
    ) -> StepPlan {
        let declared = match m.side_effect {
            None => ActionClass::Forbidden,
            Some(SideEffect::Runtime) => classified.unwrap_or(ActionClass::Unknown),
            Some(s) => gate::raise(
                ActionClass::from(s),
                classified.unwrap_or(ActionClass::Navigate),
            ),
        };
        let floor = if unsure_elem {
            ActionClass::Unknown
        } else {
            ActionClass::Navigate
        };
        StepPlan {
            skill: m.id.clone(),
            args,
            class: gate::raise(declared, floor),
        }
    }

    pub fn class(&self) -> ActionClass {
        self.class
    }
}

/// What one task may name: its own words, the aliases its plan names, the skills its plan holds.
/// The step loop builds one per task from the plan and keeps it on the task's worker for the life
/// of the task; the scheduler's task never sees it. After a restart it is built again from the
/// saved plan. Nothing a page or a skill writes can add to it, except that
/// [`TaskProvenance::record_output`] marks a local read's line.
#[derive(Clone, Debug)]
pub struct TaskProvenance {
    transcript: Transcript,
    alias_ids: BTreeSet<i64>,
    skills: BTreeSet<SkillId>,
    local_outputs: BTreeSet<usize>,
    origin: Origin,
    goal: bool,
}

/// Whether the user's own words ask for full screen.
pub(crate) fn asks_full_screen(said: &Transcript) -> bool {
    let said: Vec<String> = said.words.iter().map(|w| w.w.to_lowercase()).collect();
    let said = said.join(" ").replace('-', " ");
    said.contains("full screen") || said.contains("fullscreen")
}

impl TaskProvenance {
    pub fn new(plan: &Plan, set: &ManifestSet) -> TaskProvenance {
        let mut alias_ids = BTreeSet::new();
        let mut skills = BTreeSet::new();
        for line in &plan.lines {
            skills.insert(line.skill.clone());
            if let Some(m) = set.get(&line.skill.0) {
                skills.extend(m.steps.iter().map(|s| s.skill.clone()));
            }
            for arg in line.args.0.values() {
                // Only what the user's words or an alias row chose counts as named.
                match (arg.value(), arg.prov()) {
                    (ArgValue::Alias(AliasId(id), _), ArgProvenance::Transcript(_))
                    | (_, ArgProvenance::Alias(AliasId(id))) => {
                        alias_ids.insert(*id);
                    }
                    _ => {}
                }
            }
        }
        let origin = match plan.source {
            PlanSource::Trigger(_) => Origin::Trigger,
            PlanSource::L0 | PlanSource::L2 { .. } => Origin::Command,
        };
        TaskProvenance {
            transcript: plan.transcript.clone(),
            alias_ids,
            skills,
            local_outputs: BTreeSet::new(),
            origin,
            goal: false,
        }
    }

    /// For a goal a planner works out step by step: it may use the window in front, go back a page and
    /// open apps and pages, and nothing else, whatever a page says. A player's own button is one more only if the user's
    /// words ask for full screen.
    pub fn for_goal(plan: &Plan) -> TaskProvenance {
        let mut skills = vec!["t16.step", LAUNCH, BROWSE, screen::KEYS];
        if asks_full_screen(&plan.transcript) {
            skills.push(screen::MEDIA);
        }
        TaskProvenance {
            transcript: plan.transcript.clone(),
            alias_ids: BTreeSet::new(),
            skills: skills.into_iter().map(|s| SkillId(s.into())).collect(),
            local_outputs: BTreeSet::new(),
            origin: Origin::Command,
            goal: true,
        }
    }

    /// What the user answered to a question of this task: from then on their words like the rest.
    fn answered(&mut self, text: &UserText) {
        self.transcript.add(text);
    }

    /// Whether the user's own words hold every word of `name`.
    fn said(&self, name: &str) -> bool {
        let word = |w: &str| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        };
        let said = |n: &str| self.transcript.words.iter().any(|w| word(&w.w) == word(n));
        name.split_whitespace().all(said)
    }

    /// Adds an alias row the plan's own composites name, such as `alias:me`.
    pub fn name_alias(&mut self, id: i64) {
        self.alias_ids.insert(id);
    }

    /// Notes that a step has run; `line` counts the steps of the expanded plan, as an output's `Ref`
    /// does. Its output may name what a later delete touches only if it is a listing of this PC's own
    /// files: a page or a web API never chooses what is deleted.
    pub fn record_output(&mut self, line: usize, m: &Manifest) {
        if LOCAL_LISTINGS.contains(&&*m.id.0) {
            self.local_outputs.insert(line);
        }
    }

    fn holds_skill(&self, skill: &SkillId) -> bool {
        self.skills.contains(skill)
    }

    /// A goal the user gave in their own words, which a planner works out step by step.
    fn is_goal(&self) -> bool {
        self.goal
    }

    fn is_trigger(&self) -> bool {
        self.origin == Origin::Trigger
    }

    fn is_local_output(&self, line: usize) -> bool {
        self.local_outputs.contains(&line)
    }

    fn words(&self, span: WordSpan) -> Option<String> {
        let words = self
            .transcript
            .words
            .get(usize::from(span.from()) - 1..usize::from(span.to()))?;
        let words: Vec<&str> = words.iter().map(|w| w.w.as_str()).collect();
        Some(words.join(" "))
    }

    /// Whether this argument truly came from this task's user. A `Transcript` label on text must
    /// match the words at that span, so nothing else passes as what the user said. No wildcard: a
    /// new provenance must be placed here before it compiles.
    fn user_gave(&self, arg: &Arg) -> bool {
        if let ArgValue::Alias(AliasId(id), _) = arg.value()
            && !self.alias_ids.contains(id)
        {
            return false;
        }
        match arg.prov() {
            ArgProvenance::Transcript(span) => {
                self.words(*span).is_some_and(|said| match arg.value() {
                    ArgValue::Text(text) => *text == said,
                    _ => true,
                })
            }
            ArgProvenance::Alias(AliasId(id)) => {
                self.alias_ids.contains(id)
                    && !matches!(arg.value(), ArgValue::Alias(AliasId(v), _) if v != id)
            }
            // A chain's own fixed value. A recipient must also pass `provenance_ok_for_send`, which
            // refuses this one.
            ArgProvenance::Memory { .. } | ArgProvenance::Manifest => true,
            ArgProvenance::Ref { .. }
            | ArgProvenance::Page
            | ArgProvenance::AppList { .. }
            | ArgProvenance::Trigger(_) => false,
        }
    }
}

/// Everything both decisions read about one step.
#[derive(Clone, Copy)]
pub struct StepContext<'a> {
    pub task: TaskId,
    pub prov: &'a TaskProvenance,
    pub step: &'a StepPlan,
    pub manifest: &'a Manifest,
    pub preview: &'a Preview,
}

impl StepContext<'_> {
    /// The step's class. A preview can raise it (`git switch` with changes), never lower it.
    pub fn class(&self) -> ActionClass {
        gate::raise(self.step.class(), self.preview.class)
    }
}
