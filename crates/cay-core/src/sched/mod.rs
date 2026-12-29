//! The scheduler: which tasks run, and which step holds which lock (docs/architecture.md, "Scheduler").
//!
//! Pure logic. The coordinator passes each command with the current time to [`Scheduler::handle`] and
//! carries out the events it returns, in order; the scheduler does no I/O and reads no clock.

use std::sync::Arc;
use std::time::{Duration, Instant};

use cay_skill_api::ids::{CardId, TaskId};
use cay_skill_api::lock::{HeldLocks, Lock};

#[cfg(test)]
mod invariants;
#[cfg(test)]
mod props;
#[cfg(test)]
mod testkit;
#[cfg(test)]
mod tests;

/// Tasks that run at once; the rest wait in the queue.
pub const MAX_RUNNING: usize = 4;
/// The longest a step holds `input` before the scheduler takes it back.
pub const INPUT_BATCH: Duration = Duration::from_millis(40);
/// A foreground step waits until the user's own input is this old, unless it [only opens](SchedCmd::OnlyOpens)
/// something.
pub const TYPING_QUIET: Duration = Duration::from_millis(1500);
/// Input this soon after Cay's own is Cay's echo, not the user typing.
pub const OWN_INPUT_ECHO: Duration = Duration::from_millis(50);
/// The longest a stop may take to release every lock. [`SchedCmd::StopAll`] releases them at once.
pub const STOP_DEADLINE: Duration = Duration::from_millis(200);
/// Steps a loop task runs before it asks whether to keep going.
pub const LOOP_STEP_LIMIT: u32 = 25;
/// Running time of a loop task before it asks whether to keep going.
pub const LOOP_TIME_LIMIT: Duration = Duration::from_secs(240); // (est.)
/// Running time of any other task before it asks whether to keep going.
pub const TASK_TIME_LIMIT: Duration = Duration::from_secs(600);

/// Where a task came from. Only a command is ever the newest command.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Origin {
    Command,
    Trigger,
}

/// Which soft limit a task has.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TaskKind {
    /// A step-by-step loop that reads the screen and acts again.
    Loop,
    Plain,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct TaskSpec {
    pub origin: Origin,
    pub kind: TaskKind,
    /// "After that, …": the task starts only once this one is done.
    pub after: Option<TaskId>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TaskState {
    Queued,
    /// Thinking or acting on its step (or between steps).
    Running {
        step: usize,
    },
    /// Its lock request waits for another task's locks.
    WaitingLocks {
        since: Instant,
        on: Vec<Lock>,
    },
    WaitingCard {
        card: CardId,
        since: Instant,
    },
    /// A foreground step waits while the user types.
    WaitingYou,
    /// A foreground step waits for the game to end.
    WaitingGame,
    Paused {
        why: PauseWhy,
    },
    Done,
    Failed {
        why: FailWhy,
    },
    Stopped,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PauseWhy {
    /// Restored after Cay restarted; nothing resumes until the user says so.
    Restarted,
    /// A foreground step waits while the user speaks.
    Speaking,
    /// Past its soft limit; waits for "keep going".
    Parked,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FailWhy {
    StepFailed,
    StepTimedOut,
    /// Cay restarted after a step with a side effect was given its locks, so it may have acted;
    /// it is never run again.
    MayHaveRun,
}

/// What the coordinator tells the scheduler. Commands from a task's worker name that task.
#[derive(Clone, Debug)]
pub enum SchedCmd {
    Submit {
        task: TaskId,
        spec: TaskSpec,
    },
    /// The worker begins its next step. `side_effect` is false only for a step that changes nothing.
    StepStarted {
        task: TaskId,
        timeout: Duration,
        side_effect: bool,
    },
    /// The open step only opens something the user just asked for and presses nothing, so their typing
    /// doesn't hold it up. It still takes `input`, which keeps two steps from fighting for the foreground.
    OnlyOpens {
        task: TaskId,
    },
    /// Locks the open step needs now, granted all at once or not at all. `model` is asked for alone,
    /// with nothing held, so no lock is held across a model call. A step with a side effect asks
    /// before it acts, with no lock if it needs none, so its row says it may have acted before it does.
    NeedLocks {
        task: TaskId,
        locks: Vec<Lock>,
    },
    Release {
        task: TaskId,
        locks: Vec<Lock>,
    },
    /// The step is verified; its locks are released.
    StepEnded {
        task: TaskId,
    },
    TaskDone {
        task: TaskId,
    },
    TaskFailed {
        task: TaskId,
    },
    /// The open step shows a card; the task releases every lock while it waits.
    CardWait {
        task: TaskId,
        card: CardId,
    },
    /// The user confirmed the card: the step's locks are re-acquired at once, and the grant asks the
    /// worker to re-verify its target before it acts.
    CardConfirmed {
        task: TaskId,
        locks: Vec<Lock>,
    },
    /// Re-verifying found the target changed: the card is shown again and the locks released.
    CardMismatch {
        task: TaskId,
    },
    CardDeclined {
        task: TaskId,
    },
    Cancel(TaskId),
    /// Move a queued task to the front of the queue.
    StartNow(TaskId),
    /// These queued tasks go first, in this order; the rest follow in their order.
    Reorder(Vec<TaskId>),
    /// Start a task whose "after that" task failed or stopped.
    Proceed(TaskId),
    KeepGoing(TaskId),
    /// Resume a task restored after a restart.
    Resume(TaskId),
    StopAll,
    /// Keyboard or mouse input. `island` is input into Cay's own window or its hotkey.
    UserInput {
        island: bool,
    },
    /// Cay sent input of its own.
    OwnInput,
    UserSpeaking(bool),
    GameStarted,
    GameEnded,
    /// The time asked for by the last [`SchedEvent::WakeAt`] came.
    Tick,
}

/// What the coordinator must do, in order.
#[derive(Debug)]
pub enum SchedEvent {
    /// Start the task's worker at `step`. With `card`, the worker opens that step again and shows the
    /// saved card ([`SchedCmd::StepStarted`], then [`SchedCmd::CardWait`]) before anything else.
    Start {
        task: TaskId,
        step: usize,
        card: Option<CardId>,
    },
    /// Every lock the task now holds. With `reverify`, the worker checks its target again before acting.
    Granted {
        task: TaskId,
        locks: HeldLocks,
        reverify: bool,
    },
    /// The scheduler took these locks back; the worker asks again before it goes on.
    Revoked {
        task: TaskId,
        locks: Vec<Lock>,
    },
    /// Stop the task's worker.
    Cancel(TaskId),
    State(TaskId, TaskState),
    /// The task's "after that" task failed or stopped: ask before starting it.
    AskDependency {
        task: TaskId,
        failed: TaskId,
    },
    /// Ask "still working on it; keep going?".
    AskKeepGoing(TaskId),
    /// Write the task's row before carrying out the events after this one.
    Persist(SavedTask),
    /// Delete the task's row.
    Forget(TaskId),
    /// Call back with [`SchedCmd::Tick`] at this time. Not sent when nothing waits on the clock.
    WakeAt(Instant),
}

/// A task's saved row: enough to restore it after a restart without re-running a side effect.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SavedTask {
    pub id: TaskId,
    pub origin: Origin,
    pub kind: TaskKind,
    pub after: Option<TaskId>,
    /// The step to resume at.
    pub step: usize,
    pub card: Option<CardId>,
    /// That step has a side effect and was given its locks, so it may have acted.
    pub may_have_run: bool,
}

/// A command the scheduler refused; nothing changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum SchedError {
    UnknownTask,
    DuplicateTask,
    /// The task already has a lock request waiting.
    BadRequest,
    /// `model` asked beside another lock, or while the task holds one.
    ModelBesideLock,
    /// The task is not in a state that takes this command.
    WrongState,
}

#[derive(Debug)]
struct Step {
    side_effect: bool,
    /// Given a grant other than `model`'s, so it may have acted.
    acted: bool,
    /// `acted` when the step showed its card; a mismatch on re-verify undoes only the grant after it.
    acted_before_card: bool,
    /// See [`SchedCmd::OnlyOpens`].
    only_opens: bool,
    /// Running time left before the step times out.
    left: Duration,
}

#[derive(Debug)]
struct Task {
    id: TaskId,
    spec: TaskSpec,
    state: TaskState,
    started: bool,
    /// Steps started so far.
    steps: usize,
    open: Option<Step>,
    card: Option<CardId>,
    spoken_during_game: bool,
    asked_dependency: bool,
    /// When it last entered `Running`; `None` while it waits.
    since: Option<Instant>,
    /// Running time since the last "keep going".
    used: Duration,
    steps_since_ok: u32,
}

impl Task {
    fn step(&self) -> usize {
        self.steps - usize::from(self.open.is_some())
    }

    fn finished(&self) -> bool {
        matches!(
            self.state,
            TaskState::Done | TaskState::Failed { .. } | TaskState::Stopped
        )
    }

    fn holds_slot(&self) -> bool {
        self.started
            && !self.finished()
            && !matches!(
                self.state,
                TaskState::WaitingCard { .. }
                    | TaskState::Paused {
                        why: PauseWhy::Parked | PauseWhy::Restarted,
                    }
            )
    }

    fn limit(&self) -> Duration {
        match self.spec.kind {
            TaskKind::Loop => LOOP_TIME_LIMIT,
            TaskKind::Plain => TASK_TIME_LIMIT,
        }
    }

    fn saved(&self) -> SavedTask {
        let may_have_run = self.open.as_ref().is_some_and(|s| s.side_effect && s.acted);
        SavedTask {
            id: self.id,
            origin: self.spec.origin,
            kind: self.spec.kind,
            after: self.spec.after,
            step: self.step(),
            card: self.card,
            may_have_run,
        }
    }
}

#[derive(Debug)]
struct Request {
    task: TaskId,
    locks: Vec<Lock>,
    asked: Instant,
    reverify: bool,
}

#[derive(Debug, Default)]
pub struct Scheduler {
    tasks: Vec<Task>,
    /// Queued task ids, in start order.
    queue: Vec<TaskId>,
    /// Every held lock and its holder; `model` may appear once per holder.
    held: Vec<(Lock, TaskId)>,
    /// Lock requests in arrival order.
    waiting: Vec<Request>,
    newest: Option<TaskId>,
    /// When the current holder of `input` must give it back.
    input_until: Option<Instant>,
    last_user_input: Option<Instant>,
    last_own_input: Option<Instant>,
    speaking: bool,
    in_game: bool,
    persisted: Vec<SavedTask>,
}

impl Scheduler {
    pub fn new() -> Scheduler {
        Scheduler::default()
    }

    /// Rebuilds the scheduler from saved rows. Every task comes back paused and nothing starts until
    /// [`SchedCmd::Resume`].
    pub fn restore(saved: Vec<SavedTask>) -> Scheduler {
        let tasks = saved
            .iter()
            .map(|s| Task {
                id: s.id,
                spec: TaskSpec {
                    origin: s.origin,
                    kind: s.kind,
                    after: s.after,
                },
                state: TaskState::Paused {
                    why: PauseWhy::Restarted,
                },
                started: false,
                steps: s.step + usize::from(s.may_have_run),
                open: s.may_have_run.then_some(Step {
                    side_effect: true,
                    acted: true,
                    acted_before_card: true,
                    only_opens: false,
                    left: Duration::ZERO,
                }),
                card: s.card,
                spoken_during_game: false,
                asked_dependency: false,
                since: None,
                used: Duration::ZERO,
                steps_since_ok: 0,
            })
            .collect();
        Scheduler {
            tasks,
            persisted: saved,
            ..Scheduler::default()
        }
    }

    /// The grant for a GPU request with no step behind it (a final transcript, a route, a clarify, a
    /// partial, a slot build): the shared `model` lock alone. It is shared, so nobody waits for it, and
    /// the GPU queue takes nothing without one.
    pub fn model_grant(&self) -> Arc<HeldLocks> {
        Arc::new(HeldLocks::scheduler_grant(vec![Lock::Model]))
    }

    /// Applies one command at `now` and appends what follows to `out`. On an error nothing changes.
    pub fn handle(
        &mut self,
        cmd: SchedCmd,
        now: Instant,
        out: &mut Vec<SchedEvent>,
    ) -> Result<(), SchedError> {
        self.apply(cmd, now, out)?;
        self.expire(now, out);
        self.try_grant(now, out);
        self.persist(out);
        if let Some(t) = self.next_wake(now) {
            out.push(SchedEvent::WakeAt(t));
        }
        Ok(())
    }

    pub fn state(&self, task: TaskId) -> Option<&TaskState> {
        self.task(task).map(|t| &t.state)
    }

    /// The task holding `lock`; for `model`, one of its holders.
    pub fn holder(&self, lock: &Lock) -> Option<TaskId> {
        self.held.iter().find(|(l, _)| l == lock).map(|&(_, t)| t)
    }

    pub fn held_by(&self, task: TaskId) -> Vec<Lock> {
        self.held
            .iter()
            .filter(|&&(_, t)| t == task)
            .map(|(l, _)| l.clone())
            .collect()
    }

    /// Lock requests in arrival order.
    pub fn waiting(&self) -> impl Iterator<Item = (TaskId, &[Lock])> {
        self.waiting.iter().map(|r| (r.task, r.locks.as_slice()))
    }

    pub fn queue(&self) -> &[TaskId] {
        &self.queue
    }

    /// Tasks holding a running slot. A task waiting on a card or parked holds none, and one the user
    /// answers takes a slot back at once, even above [`MAX_RUNNING`]: their answer never waits
    /// behind other work. Queued tasks start only below the cap, so it comes back down.
    pub fn running(&self) -> usize {
        self.tasks.iter().filter(|t| t.holds_slot()).count()
    }

    pub fn snapshot(&self) -> Vec<SavedTask> {
        self.tasks.iter().map(Task::saved).collect()
    }

    fn task(&self, id: TaskId) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    fn task_mut(&mut self, id: TaskId) -> Result<&mut Task, SchedError> {
        self.tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(SchedError::UnknownTask)
    }

    /// A started task that is not waiting on a card or restored after a restart.
    fn active(&mut self, id: TaskId) -> Result<&mut Task, SchedError> {
        let t = self.task_mut(id)?;
        match t.state {
            TaskState::Running { .. }
            | TaskState::WaitingLocks { .. }
            | TaskState::WaitingYou
            | TaskState::WaitingGame
            | TaskState::Paused {
                why: PauseWhy::Speaking | PauseWhy::Parked,
            } => Ok(t),
            _ => Err(SchedError::WrongState),
        }
    }

    fn apply(
        &mut self,
        cmd: SchedCmd,
        now: Instant,
        out: &mut Vec<SchedEvent>,
    ) -> Result<(), SchedError> {
        match cmd {
            SchedCmd::Submit { task, spec } => {
                if self.task(task).is_some() {
                    return Err(SchedError::DuplicateTask);
                }
                if let Some(after) = spec.after {
                    self.task(after).ok_or(SchedError::UnknownTask)?;
                }
                let command = spec.origin == Origin::Command;
                self.tasks.push(Task {
                    id: task,
                    spec,
                    state: TaskState::Queued,
                    started: false,
                    steps: 0,
                    open: None,
                    card: None,
                    spoken_during_game: command && self.in_game,
                    asked_dependency: false,
                    since: None,
                    used: Duration::ZERO,
                    steps_since_ok: 0,
                });
                self.queue.push(task);
                if command {
                    self.newest = Some(task);
                }
                out.push(SchedEvent::State(task, TaskState::Queued));
            }
            SchedCmd::StepStarted {
                task,
                timeout,
                side_effect,
            } => {
                let t = self.active(task)?;
                if t.open.is_some() {
                    return Err(SchedError::WrongState);
                }
                // Its time starts now, not when the task last began to run: a planner thinks in between.
                if let Some(since) = &mut t.since {
                    t.used += now.saturating_duration_since(*since);
                    *since = now;
                }
                t.steps += 1;
                t.open = Some(Step {
                    side_effect,
                    acted: false,
                    acted_before_card: false,
                    only_opens: false,
                    left: timeout,
                });
                t.steps_since_ok += 1;
                let step = t.step();
                if t.spec.kind == TaskKind::Loop && t.steps_since_ok > LOOP_STEP_LIMIT {
                    self.park(task, now, out);
                } else if matches!(t.state, TaskState::Running { .. }) {
                    self.set_state(task, TaskState::Running { step }, now, out);
                }
            }
            SchedCmd::OnlyOpens { task } => {
                let step = self.active(task)?.open.as_mut();
                step.ok_or(SchedError::WrongState)?.only_opens = true;
            }
            SchedCmd::NeedLocks { task, locks } => {
                if self.active(task)?.open.is_none() {
                    return Err(SchedError::WrongState);
                }
                self.request(task, locks, false, now, out)?;
            }
            SchedCmd::Release { task, locks } => {
                self.task(task).ok_or(SchedError::UnknownTask)?;
                self.release(task, |l| locks.contains(l));
            }
            SchedCmd::StepEnded { task } => {
                let t = self.active(task)?;
                t.open = None;
                t.card = None;
                let step = t.step();
                let parked = t.state
                    == (TaskState::Paused {
                        why: PauseWhy::Parked,
                    });
                self.release(task, |_| true);
                self.waiting.retain(|r| r.task != task);
                if !parked {
                    self.set_state(task, TaskState::Running { step }, now, out);
                }
            }
            SchedCmd::TaskDone { task } => {
                self.active(task)?;
                self.finish(task, TaskState::Done, false, now, out);
            }
            SchedCmd::TaskFailed { task } => {
                self.active(task)?;
                let why = FailWhy::StepFailed;
                self.finish(task, TaskState::Failed { why }, false, now, out);
            }
            SchedCmd::CardWait { task, card } => {
                let t = self.active(task)?;
                if t.open.is_none() {
                    return Err(SchedError::WrongState);
                }
                t.card = Some(card);
                if let Some(s) = &mut t.open {
                    s.acted_before_card = s.acted;
                }
                self.wait_card(task, card, now, out);
            }
            SchedCmd::CardConfirmed { task, locks } => {
                let t = self.task_mut(task)?;
                if !matches!(t.state, TaskState::WaitingCard { .. }) {
                    return Err(SchedError::WrongState);
                }
                self.request(task, locks, true, now, out)?;
                let step = self.task_mut(task)?.step();
                self.set_state(task, TaskState::Running { step }, now, out);
            }
            SchedCmd::CardMismatch { task } => {
                let t = self.active(task)?;
                let card = t.card.ok_or(SchedError::WrongState)?;
                if let Some(s) = &mut t.open {
                    s.acted = s.acted_before_card;
                }
                self.wait_card(task, card, now, out);
            }
            SchedCmd::CardDeclined { task } => {
                let t = self.task_mut(task)?;
                if !matches!(t.state, TaskState::WaitingCard { .. }) {
                    return Err(SchedError::WrongState);
                }
                self.finish(task, TaskState::Stopped, true, now, out);
            }
            SchedCmd::Cancel(task) => {
                let t = self.task_mut(task)?;
                let cancel = t.started;
                self.finish(task, TaskState::Stopped, cancel, now, out);
            }
            SchedCmd::StartNow(task) => {
                let i = self.queued_at(task)?;
                let id = self.queue.remove(i);
                self.queue.insert(0, id);
            }
            SchedCmd::Reorder(ids) => {
                for &id in &ids {
                    self.queued_at(id)?;
                }
                let mut rest: Vec<TaskId> = self
                    .queue
                    .iter()
                    .copied()
                    .filter(|q| !ids.contains(q))
                    .collect();
                let mut first = Vec::new();
                for id in ids {
                    if !first.contains(&id) {
                        first.push(id);
                    }
                }
                first.append(&mut rest);
                self.queue = first;
            }
            SchedCmd::Proceed(task) => {
                self.queued_at(task)?;
                let t = self.task_mut(task)?;
                if !t.asked_dependency {
                    return Err(SchedError::WrongState);
                }
                t.spec.after = None;
                t.asked_dependency = false;
            }
            SchedCmd::KeepGoing(task) => {
                let t = self.task_mut(task)?;
                if t.state
                    != (TaskState::Paused {
                        why: PauseWhy::Parked,
                    })
                {
                    return Err(SchedError::WrongState);
                }
                t.used = Duration::ZERO;
                t.steps_since_ok = 0;
                let step = t.step();
                self.set_state(task, TaskState::Running { step }, now, out);
            }
            SchedCmd::Resume(task) => {
                let t = self.task_mut(task)?;
                if t.state
                    != (TaskState::Paused {
                        why: PauseWhy::Restarted,
                    })
                {
                    return Err(SchedError::WrongState);
                }
                if t.open.is_some() {
                    let why = FailWhy::MayHaveRun;
                    self.finish(task, TaskState::Failed { why }, false, now, out);
                } else {
                    self.queue.insert(0, task);
                    self.set_state(task, TaskState::Queued, now, out);
                }
            }
            SchedCmd::StopAll => {
                let ids: Vec<(TaskId, bool)> =
                    self.tasks.iter().map(|t| (t.id, t.started)).collect();
                for (id, started) in ids {
                    self.finish(id, TaskState::Stopped, started, now, out);
                }
            }
            SchedCmd::UserInput { island } => {
                let echo = self
                    .last_own_input
                    .is_some_and(|o| now.saturating_duration_since(o) <= OWN_INPUT_ECHO);
                if !island && !echo {
                    self.last_user_input = Some(now);
                }
            }
            SchedCmd::OwnInput => self.last_own_input = Some(now),
            SchedCmd::UserSpeaking(on) => self.speaking = on,
            SchedCmd::GameStarted => {
                self.in_game = true;
                if let Some(h) = self.holder(&Lock::Input)
                    && !self.task(h).is_some_and(|t| t.spoken_during_game)
                {
                    self.revoke_input(out);
                }
            }
            SchedCmd::GameEnded => self.in_game = false,
            SchedCmd::Tick => {}
        }
        Ok(())
    }

    fn queued_at(&self, task: TaskId) -> Result<usize, SchedError> {
        self.task(task).ok_or(SchedError::UnknownTask)?;
        self.queue
            .iter()
            .position(|&q| q == task)
            .ok_or(SchedError::WrongState)
    }

    fn request(
        &mut self,
        task: TaskId,
        locks: Vec<Lock>,
        reverify: bool,
        now: Instant,
        out: &mut Vec<SchedEvent>,
    ) -> Result<(), SchedError> {
        if self.waiting.iter().any(|r| r.task == task) {
            return Err(SchedError::BadRequest);
        }
        let holds = self.held_by(task);
        let model = locks.contains(&Lock::Model);
        if (model && (locks.iter().any(|l| *l != Lock::Model) || !holds.is_empty()))
            || holds.contains(&Lock::Model)
        {
            return Err(SchedError::ModelBesideLock);
        }
        let mut want: Vec<Lock> = Vec::new();
        for l in locks {
            if !holds.contains(&l) && !want.contains(&l) {
                want.push(l);
            }
        }
        // Only `input` may be waited for while holding anything (see `try_grant`): for anything
        // else the step gives back what it holds and asks for all of it at once.
        if !holds.is_empty() && !want.is_empty() && want != [Lock::Input] {
            self.release(task, |_| true);
            want.extend(holds.iter().cloned());
            out.push(SchedEvent::Revoked { task, locks: holds });
        }
        self.waiting.push(Request {
            task,
            locks: want,
            asked: now,
            reverify,
        });
        Ok(())
    }

    /// Releases the task's locks that match, and forgets the `input` deadline if it gave `input` back.
    fn release(&mut self, task: TaskId, which: impl Fn(&Lock) -> bool) {
        let before = self.holder(&Lock::Input);
        self.held.retain(|(l, t)| *t != task || !which(l));
        if before.is_some() && self.holder(&Lock::Input).is_none() {
            self.input_until = None;
        }
    }

    fn revoke_input(&mut self, out: &mut Vec<SchedEvent>) {
        if let Some(task) = self.holder(&Lock::Input) {
            self.release(task, |l| *l == Lock::Input);
            out.push(SchedEvent::Revoked {
                task,
                locks: vec![Lock::Input],
            });
        }
    }

    fn wait_card(&mut self, task: TaskId, card: CardId, now: Instant, out: &mut Vec<SchedEvent>) {
        self.release(task, |_| true);
        self.waiting.retain(|r| r.task != task);
        self.set_state(task, TaskState::WaitingCard { card, since: now }, now, out);
    }

    fn park(&mut self, task: TaskId, now: Instant, out: &mut Vec<SchedEvent>) {
        let why = PauseWhy::Parked;
        if self.state(task) == Some(&TaskState::Paused { why }) {
            return;
        }
        let locks = self.held_by(task);
        self.release(task, |_| true);
        if !locks.is_empty() {
            out.push(SchedEvent::Revoked { task, locks });
        }
        self.set_state(task, TaskState::Paused { why }, now, out);
        out.push(SchedEvent::AskKeepGoing(task));
    }

    /// Ends a task: releases everything it held, drops it, and lets its "after that" tasks start.
    fn finish(
        &mut self,
        task: TaskId,
        state: TaskState,
        cancel: bool,
        now: Instant,
        out: &mut Vec<SchedEvent>,
    ) {
        self.release(task, |_| true);
        self.waiting.retain(|r| r.task != task);
        self.queue.retain(|&q| q != task);
        self.set_state(task, state.clone(), now, out);
        self.tasks.retain(|t| t.id != task);
        self.persisted.retain(|s| s.id != task);
        if self.newest == Some(task) {
            self.newest = None;
        }
        if state == TaskState::Done {
            for t in &mut self.tasks {
                if t.spec.after == Some(task) {
                    t.spec.after = None;
                }
            }
        }
        if cancel {
            out.push(SchedEvent::Cancel(task));
        }
        out.push(SchedEvent::Forget(task));
    }

    /// Moves a task to `state`, keeping its running time: only time spent `Running` counts toward a
    /// step's timeout and the task's soft limit.
    fn set_state(
        &mut self,
        task: TaskId,
        state: TaskState,
        now: Instant,
        out: &mut Vec<SchedEvent>,
    ) {
        let Ok(t) = self.task_mut(task) else { return };
        if t.state == state {
            return;
        }
        let was = matches!(t.state, TaskState::Running { .. });
        let is = matches!(state, TaskState::Running { .. });
        if was && !is {
            let ran = t
                .since
                .map_or(Duration::ZERO, |s| now.saturating_duration_since(s));
            t.used += ran;
            if let Some(s) = &mut t.open {
                s.left = s.left.saturating_sub(ran);
            }
            t.since = None;
        } else if is && !was {
            t.since = Some(now);
        }
        t.state = state.clone();
        out.push(SchedEvent::State(task, state));
    }

    /// Takes `input` back after a batch, fails steps past their timeout and parks tasks past their
    /// soft limit.
    fn expire(&mut self, now: Instant, out: &mut Vec<SchedEvent>) {
        if self.input_until.is_some_and(|u| now >= u) {
            self.revoke_input(out);
        }
        let mut timed_out = Vec::new();
        let mut over = Vec::new();
        for t in &self.tasks {
            let Some(s) = t.since else { continue };
            let ran = now.saturating_duration_since(s);
            if t.open.as_ref().is_some_and(|o| ran >= o.left) {
                timed_out.push(t.id);
            } else if t.used + ran >= t.limit() {
                over.push(t.id);
            }
        }
        for id in timed_out {
            let why = FailWhy::StepTimedOut;
            self.finish(id, TaskState::Failed { why }, true, now, out);
        }
        for id in over {
            self.park(id, now, out);
        }
    }

    /// Why a request may not be granted now, whatever locks are free.
    fn withheld(&self, r: &Request, now: Instant) -> Option<TaskState> {
        let t = self.task(r.task)?;
        if t.state
            == (TaskState::Paused {
                why: PauseWhy::Parked,
            })
        {
            return Some(t.state.clone());
        }
        if !r.locks.contains(&Lock::Input) {
            return None;
        }
        if self.in_game && !t.spoken_during_game {
            Some(TaskState::WaitingGame)
        } else if self.speaking {
            Some(TaskState::Paused {
                why: PauseWhy::Speaking,
            })
        } else if self.typing(now) && !t.open.as_ref().is_some_and(|s| s.only_opens) {
            Some(TaskState::WaitingYou)
        } else {
            None
        }
    }

    fn typing(&self, now: Instant) -> bool {
        self.last_user_input
            .is_some_and(|u| now.saturating_duration_since(u) < TYPING_QUIET)
    }

    /// A step that holds its other locks asking only for `input`, the one lock a step may wait for
    /// while it holds others. It goes ahead of earlier requests: whatever waits behind it for a lock
    /// it holds could not run yet anyway.
    fn adds_input(&self, r: &Request) -> bool {
        r.locks == [Lock::Input] && self.held.iter().any(|(_, t)| *t == r.task)
    }

    fn free_for(&self, r: &Request) -> bool {
        r.locks
            .iter()
            .all(|l| !l.exclusive() || self.holder(l).is_none_or(|h| h == r.task))
    }

    /// A step kept from `input` by the user or a game may wait a long time, so it waits holding
    /// nothing, and everything it gave up comes back with `input`. A game could otherwise hold a
    /// window from a command spoken during it, for as long as the game lasts.
    fn withheld_hold_nothing(&mut self, now: Instant, out: &mut Vec<SchedEvent>) {
        for i in 0..self.waiting.len() {
            let task = self.waiting[i].task;
            let held = self.held_by(task);
            if !held.is_empty() && self.withheld(&self.waiting[i], now).is_some() {
                self.release(task, |_| true);
                self.waiting[i].locks.extend(held.iter().cloned());
                out.push(SchedEvent::Revoked { task, locks: held });
            }
        }
    }

    /// No two steps can wait on each other, and no timer runs on a lock wait, so this is what keeps
    /// the queue moving. A step holding anything waits only for `input`, whose holder waits for
    /// nothing and has it for one batch. Any other waiting step holds nothing, so only later
    /// requests wait on it. So the waits always end at a step that is running, under its timeout.
    fn try_grant(&mut self, now: Instant, out: &mut Vec<SchedEvent>) {
        self.start_queued(now, out);
        self.withheld_hold_nothing(now, out);

        // The newest command's step takes `input` first whenever `input` is free.
        if self.holder(&Lock::Input).is_none()
            && let Some(i) = self
                .waiting
                .iter()
                .position(|r| Some(r.task) == self.newest && r.locks.contains(&Lock::Input))
            && self.withheld(&self.waiting[i], now).is_none()
            && self.free_for(&self.waiting[i])
        {
            self.grant(i, now, out);
        }

        // Arrival order: a request overtakes an earlier waiting one only if it needs none of its locks.
        let mut blocked: Vec<Lock> = Vec::new();
        let mut i = 0;
        while i < self.waiting.len() {
            let r = &self.waiting[i];
            let task = r.task;
            if let Some(state) = self.withheld(r, now) {
                self.set_state(task, state, now, out);
                i += 1;
            } else if self.free_for(r)
                && (self.adds_input(r) || !r.locks.iter().any(|l| blocked.contains(l)))
            {
                self.grant(i, now, out);
            } else {
                let (since, on) = (r.asked, r.locks.clone());
                blocked.extend(r.locks.iter().filter(|l| l.exclusive()).cloned());
                self.set_state(task, TaskState::WaitingLocks { since, on }, now, out);
                i += 1;
            }
        }
    }

    fn start_queued(&mut self, now: Instant, out: &mut Vec<SchedEvent>) {
        let mut i = 0;
        while self.running() < MAX_RUNNING && i < self.queue.len() {
            let id = self.queue[i];
            let Some(t) = self.task(id) else {
                i += 1;
                continue;
            };
            if let Some(after) = t.spec.after {
                if self.task(after).is_none() && !t.asked_dependency {
                    out.push(SchedEvent::AskDependency {
                        task: id,
                        failed: after,
                    });
                    if let Ok(t) = self.task_mut(id) {
                        t.asked_dependency = true;
                    }
                }
                i += 1;
                continue;
            }
            self.queue.remove(i);
            let Ok(t) = self.task_mut(id) else { continue };
            t.started = true;
            let (step, card) = (t.step(), t.card);
            out.push(SchedEvent::Start {
                task: id,
                step,
                card,
            });
            self.set_state(id, TaskState::Running { step }, now, out);
        }
    }

    fn grant(&mut self, i: usize, now: Instant, out: &mut Vec<SchedEvent>) {
        let r = self.waiting.remove(i);
        if r.locks.contains(&Lock::Input) {
            self.input_until = Some(now + INPUT_BATCH);
        }
        for l in &r.locks {
            self.held.push((l.clone(), r.task));
        }
        let Ok(t) = self.task_mut(r.task) else { return };
        let step = t.step();
        if let Some(s) = &mut t.open
            && s.side_effect
            && !s.acted
            && !r.locks.contains(&Lock::Model)
        {
            // The row must say the step may have acted before the worker can act.
            s.acted = true;
            self.persist(out);
        }
        self.set_state(r.task, TaskState::Running { step }, now, out);
        out.push(SchedEvent::Granted {
            task: r.task,
            locks: HeldLocks::scheduler_grant(self.held_by(r.task)),
            reverify: r.reverify,
        });
    }

    /// Emits a `Persist` for every task whose saved row changed.
    fn persist(&mut self, out: &mut Vec<SchedEvent>) {
        for t in &self.tasks {
            let row = t.saved();
            match self.persisted.iter_mut().find(|s| s.id == t.id) {
                Some(old) if *old == row => {}
                Some(old) => {
                    *old = row.clone();
                    out.push(SchedEvent::Persist(row));
                }
                None => {
                    self.persisted.push(row.clone());
                    out.push(SchedEvent::Persist(row));
                }
            }
        }
    }

    fn next_wake(&self, now: Instant) -> Option<Instant> {
        let mut wake = self.input_until;
        let mut at = |t: Instant| wake = Some(wake.map_or(t, |w| w.min(t)));
        if let Some(u) = self.last_user_input
            && self.typing(now)
            && self.waiting.iter().any(|r| r.locks.contains(&Lock::Input))
        {
            at(u + TYPING_QUIET);
        }
        for t in &self.tasks {
            let Some(s) = t.since else { continue };
            if let Some(o) = &t.open {
                at(s + o.left);
            }
            at(s + t.limit().saturating_sub(t.used));
        }
        wake
    }
}
