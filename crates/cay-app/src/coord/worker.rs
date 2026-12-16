//! One task's thread. A plan runs through the executor; an undo reaches the scheduler the same way,
//! so a stop ends it like any other task.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use cay_core::exec::TaskProvenance;
use cay_core::exec::step::{Executor, TaskEvent, TaskRun, WorkerCmd};
use cay_core::sched::SchedCmd;
use cay_core::skills::SkillRegistry;
use cay_platform::{Platform, WindowId};
use cay_skill_api::ids::{SkillId, TaskId};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{CancelToken, Ctx, MemoryView, UndoRecord};
use cay_skill_api::text::UserText;

/// How long an undo may take.
const UNDO_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(super) enum Job {
    Plan(Plan),
    Undo(SkillId, UndoRecord),
}

pub(super) struct Spawn {
    pub task: TaskId,
    pub step: usize,
    pub job: Job,
    pub platform: Arc<Platform>,
    pub registry: Arc<SkillRegistry>,
    pub memory: Arc<dyn MemoryView>,
    pub preview: Arc<AtomicBool>,
    pub target: Option<WindowId>,
    pub cancel: CancelToken,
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
        Job::Plan(ref plan) => {
            let exec = Executor {
                reg: &s.registry,
                platform: &s.platform,
                memory: &*s.memory,
                ext: None,
                to_coord: s.to_coord.clone(),
                from_coord: s.from_coord,
                waited: Default::default(),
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
            let mut prov = TaskProvenance::new(plan, s.registry.manifests());
            exec.run_task(&run, &mut prov);
        }
        Job::Undo(ref skill, ref record) => undo(&s, skill, record),
    }
}

fn undo(s: &Spawn, skill: &SkillId, record: &UndoRecord) {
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
    let Some(object) = s.registry.get(skill) else {
        return;
    };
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
    match object.undo(record, &ctx) {
        Ok(()) => {
            send(SchedCmd::StepEnded { task });
            send(SchedCmd::TaskDone { task });
        }
        Err(e) => {
            let why = match e {
                cay_skill_api::skill::SkillError::Precondition(u)
                | cay_skill_api::skill::SkillError::Verify(u) => u,
                _ => UserText("I couldn't undo that.".into()),
            };
            let _ = s.to_coord.send(TaskEvent::Failed {
                task,
                line: 0,
                why,
                choice: None,
            });
            send(SchedCmd::TaskFailed { task });
        }
    }
}
