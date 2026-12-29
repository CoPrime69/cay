//! One task's thread. A plan runs through the executor; an undo reaches the scheduler the same way,
//! so a stop ends it like any other task.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use cay_core::exec::TaskProvenance;
use cay_core::exec::step::{Executor, TaskEvent, TaskRun, WorkerCmd};
use cay_core::planner::{Earlier, Planner};
use cay_core::sched::SchedCmd;
use cay_core::screen::Screens;
use cay_core::skills::SkillRegistry;
use cay_platform::{Platform, WindowId};
use cay_skill_api::ids::{SkillId, TaskId};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::memory::Way;
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{CancelToken, Ctx, MemoryView, SkillError, UndoRecord, Unheard};
use cay_skill_api::text::UserText;

use crate::planner::Minds;

/// How long an undo may take.
const UNDO_LIMIT: Duration = Duration::from_secs(30);

/// What a goal's planner is told besides the goal. It holds the user's words, so it has no `Debug`.
#[derive(Clone)]
pub(super) struct Known {
    /// Examples of the commands it may hand back; none, and it may not.
    pub examples: Vec<String>,
    /// Commands that ran while the user was still saying the goal.
    pub before: Vec<String>,
    /// The user's names in the goal, and what each means.
    pub names: Vec<(String, String)>,
    /// It came over an open microphone, so it may be nobody's.
    pub overheard: bool,
    /// What the user asked before, the latest last, as this may lean on it.
    pub earlier: Vec<Earlier>,
    /// The command this one puts right.
    pub fixes: Option<String>,
    /// A way that worked before, and whether for the same words.
    pub way: Option<(Way, bool)>,
}

#[derive(Clone)]
pub(super) enum Job {
    Plan(Plan),
    /// What the user asked for, which a planner works out step by step.
    Goal(Plan, Arc<Minds>, Box<Known>),
    /// Steps to undo, from the last.
    Undo(Vec<Undo>),
}

/// How to undo one step, and its row in the undo log if it has one. It can hold paths, so it has no
/// `Debug`.
#[derive(Clone)]
pub(super) struct Undo {
    pub skill: SkillId,
    pub record: UndoRecord,
    pub log: Option<i64>,
}

impl Undo {
    pub(super) fn now(skill: SkillId, record: UndoRecord) -> Undo {
        Undo {
            skill,
            record,
            log: None,
        }
    }
}

pub(super) struct Spawn {
    pub task: TaskId,
    pub step: usize,
    pub job: Job,
    pub platform: Arc<Platform>,
    pub registry: Arc<SkillRegistry>,
    pub screens: Arc<Screens>,
    pub memory: Arc<dyn MemoryView>,
    pub preview: Arc<AtomicBool>,
    pub target: Option<WindowId>,
    pub cancel: CancelToken,
    pub unheard: Unheard,
    pub to_coord: Sender<TaskEvent>,
    pub from_coord: Receiver<WorkerCmd>,
}

pub(super) fn spawn(s: Spawn) {
    let name = format!("task-{}", s.task.0);
    // A thread that cannot start leaves the task running with no step, until its time limit parks it
    // and the coordinator ends it.
    let _ = std::thread::Builder::new().name(name).spawn(move || run(s));
}

fn run(s: Spawn) {
    match s.job {
        Job::Plan(ref plan) | Job::Goal(ref plan, ..) => {
            let exec = Executor {
                reg: &s.registry,
                platform: &s.platform,
                memory: &*s.memory,
                ext: None,
                to_coord: s.to_coord.clone(),
                from_coord: s.from_coord,
                waited: Default::default(),
                added: Default::default(),
                preview: &s.preview,
            };
            let run = TaskRun {
                id: s.task,
                plan,
                profile: None,
                target: s.target,
                cancel: s.cancel.clone(),
                start: s.step,
            };
            if let Job::Goal(_, minds, known) = &s.job {
                let (goal, cancel) = (&plan.transcript, s.cancel.clone());
                let mut planner = Planner::new(&*minds.planner, &*minds.checker, goal, cancel)
                    .handing(&known.examples)
                    .after(&known.before)
                    .knowing(&known.names)
                    .overheard(known.overheard)
                    .hearing(&s.unheard)
                    .since(known.earlier.clone())
                    .going(known.way.clone());
                return exec.run_goal(&run, &s.screens, &mut planner);
            }
            let mut prov = TaskProvenance::new(plan, s.registry.manifests());
            exec.run_task(&run, &mut prov);
        }
        Job::Undo(ref steps) => undo(&s, steps),
    }
}

fn undo(s: &Spawn, steps: &[Undo]) {
    let send = |c| {
        let _ = s.to_coord.send(TaskEvent::Sched(c));
    };
    let task = s.task;
    send(SchedCmd::StepStarted {
        task,
        timeout: UNDO_LIMIT,
        side_effect: true,
    });
    send(SchedCmd::NeedLocks {
        task,
        locks: Vec::new(),
    });
    loop {
        match s.from_coord.recv() {
            Ok(WorkerCmd::Granted { .. }) => break,
            Ok(WorkerCmd::Cancel) | Err(_) => return,
            Ok(_) => {}
        }
    }
    let none = HeldLocks::none();
    let ctx = Ctx {
        task,
        platform: &s.platform,
        memory: &*s.memory,
        ext: None,
        cancel: s.cancel.clone(),
        deadline: Instant::now() + UNDO_LIMIT,
        locks: &none,
        bench: false,
        profile: None,
        target: s.target,
        turns: None,
    };
    let back: Result<(), SkillError> = steps.iter().rev().try_for_each(|u| {
        let skill = s.registry.get(&u.skill);
        skill
            .ok_or(SkillError::Precondition(UserText(
                "I can't undo that any more.".into(),
            )))?
            .undo(&u.record, &ctx)?;
        if let Some(log) = u.log {
            s.memory.step_undone(log);
        }
        Ok(())
    });
    match back {
        Ok(()) => {
            send(SchedCmd::StepEnded { task });
            send(SchedCmd::TaskDone { task });
        }
        Err(e) => {
            let code = e.code();
            let why = match e {
                SkillError::Precondition(u) | SkillError::Verify(u) => u,
                _ => UserText("I couldn't undo that.".into()),
            };
            let _ = s.to_coord.send(TaskEvent::Failed {
                task,
                line: 0,
                why,
                code,
                skill: None,
                choice: None,
            });
            send(SchedCmd::TaskFailed { task });
        }
    }
}
