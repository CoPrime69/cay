//! The screen loop for an app with no adapter: read, choose one action, gate and act through the same
//! step as every other skill, read back, repeat. It stops at 15 steps or 60 s, after two steps in a row
//! that changed nothing, or when an element it was told to use is gone after one more read
//! (docs/architecture.md, "Screen path"). Who chooses is behind [`StepChooser`]; a chooser only ever
//! gets the list, and the gate decides what a choice may do, whatever the page says.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::{ElemId, SkillId};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::plan::PlanLine;
use cay_skill_api::text::UserText;

use super::TaskProvenance;
use super::composite::Step;
use super::step::{Executor, Stop, TaskEvent, TaskRun};
use crate::perception::{ScreenRead, clean};
use crate::sched::{LOOP_STEP_LIMIT, LOOP_TIME_LIMIT, SchedCmd};
use crate::screen::{SCREEN_LIST, Screens};

const STEP_SKILL: &str = "t16.step";
/// Steps in a row that may change nothing before the loop asks.
const STUCK_AFTER: u32 = 2;
/// How long a chooser's read may be planned for: only the first look uses it.
const READ_LIMIT: Duration = Duration::from_secs(8);

/// What a chooser gets: the goal, the last three steps, and the list as text. All of it is data, and
/// what came from the screen has had control characters and the grammar's symbols taken out.
pub struct Seen<'a> {
    pub goal: &'a str,
    pub recent: &'a [UserText],
    pub title: String,
    pub list: String,
}

// All of it is what the user said or the screen showed.
impl fmt::Debug for Seen<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Seen")
            .field("recent", &self.recent.len())
            .finish_non_exhaustive()
    }
}

/// One action on the list a chooser was given.
#[derive(Clone, Debug)]
pub enum Action {
    Click(ElemId),
    /// `text` carries where it came from: the user's words or, for a draft, a page.
    Type(ElemId, Arg),
    Enter,
    ScrollUp,
    ScrollDown,
}

#[derive(Clone, Debug)]
pub enum Choice {
    Act(Action),
    /// The goal is met.
    Done,
    /// It isn't sure, and says why.
    Ask(UserText),
}

/// Picks the next step. The router path fills this with the model; tests script it. It runs with no
/// lock held.
pub trait StepChooser {
    fn choose(&mut self, seen: &Seen) -> Choice;
}

/// How a loop ended, once its events are out.
enum End {
    Done,
    Asked(UserText),
    Quiet,
}

impl Executor<'_> {
    /// Runs a screen task: the plan's one `t16.step` line with its goal in the transcript. Every action
    /// is its own step of the executor, so its gate, re-check and locks are the same as any skill's.
    pub fn run_screen_task(
        &self,
        run: &TaskRun,
        prov: &mut TaskProvenance,
        screens: &Screens,
        chooser: &mut dyn StepChooser,
    ) {
        let mut did = Vec::new();
        let none = HeldLocks::none();
        let start = Instant::now();
        let waited_before = self.waited.get();
        let mut steps = 0;
        let mut still = 0;
        let mut looked_again = false;
        let goal = run.plan.transcript.words.iter().map(|w| w.w.as_str());
        let goal = goal.collect::<Vec<_>>().join(" ");
        let spent = || {
            start
                .elapsed()
                .saturating_sub(self.waited.get() - waited_before)
        };
        let far_enough = || End::Asked(UserText("I got this far. Keep going?".into()));
        let end = loop {
            if run.cancel.is_cancelled() {
                break End::Quiet;
            }
            let ctx = self.ctx(run, &none, Instant::now() + READ_LIMIT);
            if over_limit(steps, spent()) {
                break far_enough();
            }
            let read = match screens.seen(&ctx) {
                Ok(r) => r,
                Err(e) => break end_of(e.into()),
            };
            if read.list.is_empty() {
                break End::Asked(UserText("I can't see anything clickable here.".into()));
            }
            let recent = &did[did.len().saturating_sub(3)..];
            let seen = Seen {
                goal: &goal,
                recent,
                title: clean(read.title.as_str()),
                list: read.render(),
            };
            let action = match chooser.choose(&seen) {
                Choice::Done => break End::Done,
                Choice::Ask(why) => break End::Asked(why),
                // A chooser that used up the time does not get to act on what it read back then.
                Choice::Act(_) if over_limit(steps, spent()) => break far_enough(),
                Choice::Act(a) => a,
            };
            let Some(line) = line_for(run, &action, &read) else {
                // Its list went out of date while it chose, or it named no such element.
                if std::mem::replace(&mut looked_again, true) {
                    break End::Asked(UserText("I can't find that on the screen.".into()));
                }
                if let Err(e) = screens.reread(&ctx) {
                    break end_of(e.into());
                }
                continue;
            };
            looked_again = false;
            screens.choose(run.id, chosen(&action, &read));
            let step = Step {
                line,
                fields: BTreeMap::new(),
            };
            match self.run_line(run, prov, steps as usize, &step, &[]) {
                // It did nothing, so the next look would see the same screen and choose the same step.
                Ok(_) if self.previewing() => break End::Done,
                Ok(_) => {}
                Err(stop) => break end_of(stop),
            }
            steps += 1;
            did.push(UserText(summary(&action, &read)));
            still = if screens.changed(run.id) {
                0
            } else {
                still + 1
            };
            if still >= STUCK_AFTER {
                break End::Asked(UserText("The screen isn't changing, so I stopped.".into()));
            }
        };
        let ctx = self.ctx(run, &none, Instant::now());
        screens.end(&ctx);
        match end {
            End::Done => self.send(TaskEvent::Sched(SchedCmd::TaskDone { task: run.id })),
            End::Quiet => {}
            End::Asked(why) => {
                self.send(TaskEvent::Asked {
                    task: run.id,
                    why,
                    did,
                });
                self.send(TaskEvent::Sched(SchedCmd::TaskFailed { task: run.id }));
            }
        }
    }
}

/// Whether a loop has used its steps or its own time, which leaves out waits on cards and locks.
pub(crate) fn over_limit(steps: u32, active: Duration) -> bool {
    steps >= LOOP_STEP_LIMIT || active >= LOOP_TIME_LIMIT
}

fn end_of(stop: Stop) -> End {
    match stop {
        Stop::Quiet => End::Quiet,
        Stop::Failed(why) => End::Asked(why),
        Stop::Choose(choice) => End::Asked(choice.question),
    }
}

fn chosen(action: &Action, read: &ScreenRead) -> Option<crate::perception::ListElem> {
    match action {
        Action::Click(id) | Action::Type(id, _) => read.find(*id).cloned(),
        Action::Enter | Action::ScrollUp | Action::ScrollDown => None,
    }
}

fn summary(action: &Action, read: &ScreenRead) -> String {
    let name = |id: &ElemId| {
        read.find(*id)
            .map_or(String::new(), |e| clean(e.name.as_str()))
    };
    match action {
        Action::Click(id) => format!("Clicked {}", name(id)),
        Action::Type(id, _) => format!("Typed into {}", name(id)),
        Action::Enter => "Pressed Enter".into(),
        Action::ScrollUp | Action::ScrollDown => "Scrolled".into(),
    }
}

/// The step as the route line would name it, `act1`, `elem1` and `text1`. The action word and the
/// element carry the same provenance a parsed route line gives them. `None` for an id not on the list.
fn line_for(run: &TaskRun, action: &Action, read: &ScreenRead) -> Option<PlanLine> {
    let words = u16::try_from(run.plan.transcript.words.len()).ok()?;
    let whole = run.plan.transcript.span(1, words)?;
    let act = |name: &str| {
        Arg::new(
            ArgValue::Enum(name.into()),
            ArgProvenance::Transcript(whole),
        )
    };
    let elem = |id: ElemId| {
        read.find(id)?;
        Arg::new(
            ArgValue::Elem(id, read.version),
            ArgProvenance::AppList {
                list: SCREEN_LIST.into(),
            },
        )
    };
    let mut args = BTreeMap::new();
    match action {
        Action::Click(id) => {
            args.insert("act1".into(), act("click")?);
            args.insert("elem1".into(), elem(*id)?);
        }
        Action::Type(id, text) => {
            args.insert("act1".into(), act("type")?);
            args.insert("elem1".into(), elem(*id)?);
            args.insert("text1".into(), text.clone());
        }
        Action::Enter => {
            args.insert("act1".into(), act("enter")?);
        }
        Action::ScrollUp => {
            args.insert("act1".into(), act("scroll_up")?);
        }
        Action::ScrollDown => {
            args.insert("act1".into(), act("scroll_down")?);
        }
    }
    Some(PlanLine {
        skill: SkillId(STEP_SKILL.into()),
        args: Args(args),
        refs: Vec::new(),
    })
}
