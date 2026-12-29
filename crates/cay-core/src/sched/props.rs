//! Property tests: random interleavings of commands, crashes and time, with the scheduler's rules
//! checked after every command.

use std::time::{Duration, Instant};

use cay_skill_api::ids::{CardId, TaskId};
use cay_skill_api::lock::Lock;
use proptest::prelude::*;
use proptest::sample::Index;

use super::testkit::{t, win};
use super::{
    INPUT_BATCH, MAX_RUNNING, Origin, SavedTask, SchedCmd, SchedEvent, Scheduler, TaskKind,
    TaskSpec, TaskState,
};

fn locks() -> [Lock; 5] {
    [Lock::Input, Lock::Console, win(1), win(2), Lock::Model]
}

#[derive(Clone, Debug)]
enum Op {
    Cmd(SchedCmd),
    Advance(u64),
    /// Cay dies partway through carrying out the last command's events.
    Crash(Index),
}

/// A task by its index among the live tasks; [`live`] resolves it when the command runs.
fn task() -> impl Strategy<Value = TaskId> {
    (0..8u32).prop_map(TaskId)
}

fn lock_set() -> impl Strategy<Value = Vec<Lock>> {
    prop_oneof![
        5 => prop::collection::vec(0..4usize, 0..=3)
            .prop_map(|ix| ix.into_iter().map(|i| locks()[i].clone()).collect()),
        1 => Just(vec![Lock::Model]),
        // Refused: `model` beside another lock.
        1 => prop::collection::vec(0..5usize, 2..=3)
            .prop_map(|ix| ix.into_iter().map(|i| locks()[i].clone()).chain([Lock::Model]).collect()),
    ]
}

/// Points the command's task fields at live tasks, so most commands reach a task that takes them;
/// a submit gets a fresh id.
fn live(cmd: SchedCmd, s: &Scheduler, fresh: &mut u32) -> SchedCmd {
    let ids: Vec<TaskId> = s.snapshot().iter().map(|r| r.id).collect();
    let pick = |i: TaskId| {
        ids.get(i.0 as usize % ids.len().max(1))
            .copied()
            .unwrap_or(t(1))
    };
    match cmd {
        SchedCmd::Submit { spec, .. } => {
            *fresh += 1;
            let spec = TaskSpec {
                after: spec.after.map(pick),
                ..spec
            };
            SchedCmd::Submit {
                task: t(*fresh),
                spec,
            }
        }
        SchedCmd::StepStarted {
            task,
            timeout,
            side_effect,
        } => SchedCmd::StepStarted {
            task: pick(task),
            timeout,
            side_effect,
        },
        SchedCmd::OnlyOpens { task } => SchedCmd::OnlyOpens { task: pick(task) },
        SchedCmd::NeedLocks { task, locks } => SchedCmd::NeedLocks {
            task: pick(task),
            locks,
        },
        SchedCmd::Release { task, locks } => SchedCmd::Release {
            task: pick(task),
            locks,
        },
        SchedCmd::StepEnded { task } => SchedCmd::StepEnded { task: pick(task) },
        SchedCmd::TaskDone { task } => SchedCmd::TaskDone { task: pick(task) },
        SchedCmd::TaskFailed { task } => SchedCmd::TaskFailed { task: pick(task) },
        SchedCmd::CardWait { task, card } => SchedCmd::CardWait {
            task: pick(task),
            card,
        },
        SchedCmd::CardConfirmed { task, locks } => SchedCmd::CardConfirmed {
            task: pick(task),
            locks,
        },
        SchedCmd::CardMismatch { task } => SchedCmd::CardMismatch { task: pick(task) },
        SchedCmd::CardDeclined { task } => SchedCmd::CardDeclined { task: pick(task) },
        SchedCmd::Cancel(task) => SchedCmd::Cancel(pick(task)),
        SchedCmd::StartNow(task) => SchedCmd::StartNow(pick(task)),
        SchedCmd::Reorder(v) => SchedCmd::Reorder(v.into_iter().map(pick).collect()),
        SchedCmd::Proceed(task) => SchedCmd::Proceed(pick(task)),
        SchedCmd::KeepGoing(task) => SchedCmd::KeepGoing(pick(task)),
        SchedCmd::Resume(task) => SchedCmd::Resume(pick(task)),
        other => other,
    }
}

fn op() -> impl Strategy<Value = Op> {
    let spec = (
        any::<bool>(),
        any::<bool>(),
        prop::option::weighted(0.2, task()),
    )
        .prop_map(|(command, looped, after)| TaskSpec {
            origin: if command {
                Origin::Command
            } else {
                Origin::Trigger
            },
            kind: if looped {
                TaskKind::Loop
            } else {
                TaskKind::Plain
            },
            after,
        });
    let cmd = prop_oneof![
        4 => (task(), spec).prop_map(|(task, spec)| SchedCmd::Submit { task, spec }),
        6 => (task(), 0..20_000u64, any::<bool>()).prop_map(|(task, ms, side_effect)| SchedCmd::StepStarted {
            task,
            timeout: Duration::from_millis(ms),
            side_effect,
        }),
        2 => task().prop_map(|task| SchedCmd::OnlyOpens { task }),
        8 => (task(), lock_set()).prop_map(|(task, locks)| SchedCmd::NeedLocks { task, locks }),
        6 => (task(), lock_set()).prop_map(|(task, locks)| SchedCmd::Release { task, locks }),
        3 => task().prop_map(|task| SchedCmd::StepEnded { task }),
        1 => task().prop_map(|task| SchedCmd::TaskDone { task }),
        1 => task().prop_map(|task| SchedCmd::TaskFailed { task }),
        2 => task().prop_map(|task| SchedCmd::CardWait { task, card: CardId(task.0) }),
        2 => (task(), lock_set()).prop_map(|(task, locks)| SchedCmd::CardConfirmed { task, locks }),
        1 => task().prop_map(|task| SchedCmd::CardMismatch { task }),
        1 => task().prop_map(|task| SchedCmd::CardDeclined { task }),
        1 => task().prop_map(SchedCmd::Cancel),
        1 => task().prop_map(SchedCmd::StartNow),
        1 => prop::collection::vec(task(), 0..4).prop_map(SchedCmd::Reorder),
        1 => task().prop_map(SchedCmd::Proceed),
        1 => task().prop_map(SchedCmd::KeepGoing),
        2 => task().prop_map(SchedCmd::Resume),
        1 => Just(SchedCmd::StopAll),
        1 => any::<bool>().prop_map(|island| SchedCmd::UserInput { island }),
        1 => Just(SchedCmd::OwnInput),
        1 => Just(SchedCmd::UserSpeaking(true)),
        3 => Just(SchedCmd::UserSpeaking(false)),
        1 => Just(SchedCmd::GameStarted),
        3 => Just(SchedCmd::GameEnded),
        2 => Just(SchedCmd::Tick),
    ];
    prop_oneof![
        40 => cmd.prop_map(Op::Cmd),
        8 => (0..60u64).prop_map(Op::Advance),
        3 => (0..3_000u64).prop_map(Op::Advance),
        1 => (0..700_000u64).prop_map(Op::Advance),
        1 => any::<Index>().prop_map(Op::Crash),
    ]
}

/// What the coordinator does with an event that matters across a crash.
#[derive(Clone, Debug)]
enum Trace {
    Persist(SavedTask),
    Forget(TaskId),
    /// A grant of locks to a step with a side effect: the worker may act once it has it.
    SideEffectGrant(TaskId, usize),
}

/// The test's own record of what each worker did, independent of the scheduler's internals.
#[derive(Default)]
struct World {
    /// Rows on disk.
    disk: Vec<SavedTask>,
    /// The last command's crash-relevant events, not yet carried out.
    pending: Vec<Trace>,
    /// Side-effect steps whose grant reached a worker.
    acted: Vec<(TaskId, usize)>,
    /// Each worker's next step index and its open step (index, side effect).
    next: Vec<(TaskId, usize)>,
    open: Vec<(TaskId, usize, bool)>,
    /// Whether each card-waiting step had acted before it showed its card.
    before_card: Vec<(TaskId, bool)>,
    newest: Option<TaskId>,
    /// The `input` holder and when it last got `input`.
    input: Option<(TaskId, Instant)>,
}

impl World {
    fn carry_out(&mut self, upto: usize) {
        for tr in self.pending.drain(..).take(upto) {
            match tr {
                Trace::Persist(row) => {
                    self.disk.retain(|s| s.id != row.id);
                    self.disk.push(row);
                }
                Trace::Forget(id) => {
                    self.disk.retain(|s| s.id != id);
                    self.acted.retain(|&(a, _)| a != id);
                }
                Trace::SideEffectGrant(id, step) => self.acted.push((id, step)),
            }
        }
    }
}

fn check(ops: Vec<Op>) -> Result<(), TestCaseError> {
    let t0 = Instant::now();
    let mut now = t0;
    let mut s = Scheduler::new();
    let mut w = World::default();
    let mut fresh = 0;

    for op in ops {
        let cmd = match op {
            Op::Advance(ms) => {
                now += Duration::from_millis(ms);
                SchedCmd::Tick
            }
            Op::Crash(cut) => {
                let n = w.pending.len();
                w.carry_out(cut.index(n + 1));
                s = Scheduler::restore(w.disk.clone());
                w.next.clear();
                w.open.clear();
                w.newest = None;
                w.input = None;
                continue;
            }
            Op::Cmd(c) => live(c, &s, &mut fresh),
        };
        w.carry_out(usize::MAX);
        let all: Vec<TaskId> = (1..=fresh.max(1)).map(t).collect();

        let pre_waiting: Vec<(TaskId, Vec<Lock>)> =
            s.waiting().map(|(id, l)| (id, l.to_vec())).collect();
        let pre_held: Vec<(TaskId, Vec<Lock>)> =
            all.iter().map(|&id| (id, s.held_by(id))).collect();
        let pre_input = s.holder(&Lock::Input);
        let running_before = s.running();
        let mut out = Vec::new();
        if s.handle(cmd.clone(), now, &mut out).is_err() {
            prop_assert!(out.is_empty(), "a refused command emits nothing");
            continue;
        }
        // (2) `model` is never accepted beside another lock.
        if let SchedCmd::NeedLocks { locks, .. } | SchedCmd::CardConfirmed { locks, .. } = &cmd {
            let model = locks.contains(&Lock::Model);
            prop_assert!(
                !model || locks.iter().all(|l| *l == Lock::Model),
                "{locks:?} accepted"
            );
        }

        // The worker model follows the command and the events.
        match &cmd {
            SchedCmd::Submit { task, spec } if spec.origin == Origin::Command => {
                w.newest = Some(*task)
            }
            SchedCmd::StepStarted {
                task, side_effect, ..
            } => {
                let next = w.next.iter_mut().find(|(id, _)| id == task);
                let i = next.map_or(0, |(_, n)| {
                    *n += 1;
                    *n - 1
                });
                w.open.retain(|(id, ..)| id != task);
                w.open.push((*task, i, *side_effect));
            }
            SchedCmd::StepEnded { task } => w.open.retain(|(id, ..)| id != task),
            SchedCmd::CardWait { task, .. } => {
                let i = w.open.iter().find(|(id, ..)| id == task).map(|o| o.1);
                let acted = i.is_some_and(|i| w.acted.contains(&(*task, i)));
                w.before_card.retain(|(id, _)| id != task);
                w.before_card.push((*task, acted));
            }
            // A mismatch means the worker re-verified and did not act on the grant after the card.
            SchedCmd::CardMismatch { task } => {
                let before = w.before_card.iter().any(|&(id, a)| id == *task && a);
                if !before && let Some(&(_, i, _)) = w.open.iter().find(|(id, ..)| id == task) {
                    w.acted.retain(|&a| a != (*task, i));
                }
            }
            _ => {}
        }
        let mut wake = None;
        let mut input_regranted = false;
        for e in &out {
            match e {
                SchedEvent::Start { task, step, .. } => {
                    for &(id, acted) in &w.acted {
                        prop_assert!(
                            id != *task || *step > acted,
                            "{task:?} restarts at step {step}, but step {acted} may have acted"
                        );
                    }
                    w.next.retain(|(id, _)| id != task);
                    w.next.push((*task, *step));
                }
                SchedEvent::Granted { task, locks, .. } => {
                    if locks.holds(&Lock::Input) {
                        input_regranted = true;
                    }
                    if !locks.holds(&Lock::Model)
                        && let Some(&(_, i, true)) = w.open.iter().find(|(id, ..)| id == task)
                    {
                        w.pending.push(Trace::SideEffectGrant(*task, i));
                    }
                }
                SchedEvent::Persist(row) => w.pending.push(Trace::Persist(row.clone())),
                SchedEvent::Forget(id) => {
                    w.pending.push(Trace::Forget(*id));
                    w.open.retain(|(o, ..)| o != id);
                    w.next.retain(|(o, _)| o != id);
                    if w.newest == Some(*id) {
                        w.newest = None;
                    }
                }
                SchedEvent::WakeAt(at) => wake = Some(*at),
                _ => {}
            }
        }

        // (1) No two holders of an exclusive lock.
        for lock in locks().iter().filter(|l| l.exclusive()) {
            let holders = all
                .iter()
                .filter(|&&id| s.held_by(id).contains(lock))
                .count();
            prop_assert!(holders <= 1, "{lock:?} has {holders} holders");
        }
        for &id in &all {
            let held = s.held_by(id);
            // (2) No lock beside a model call.
            if held.contains(&Lock::Model) {
                prop_assert_eq!(held.len(), 1, "{:?} holds {:?}", id, held);
            }
            // (6) A card-waiting task holds nothing.
            if matches!(s.state(id), Some(TaskState::WaitingCard { .. })) {
                prop_assert!(
                    held.is_empty(),
                    "{:?} waits on a card holding {:?}",
                    id,
                    held
                );
            }
        }
        // Only a user's answer may go above the cap, and nothing starts from the queue up there.
        let answered = matches!(cmd, SchedCmd::CardConfirmed { .. } | SchedCmd::KeepGoing(_));
        prop_assert!(s.running() <= running_before.max(MAX_RUNNING) + usize::from(answered));
        if out.iter().any(|e| matches!(e, SchedEvent::Start { .. })) {
            prop_assert!(s.running() <= MAX_RUNNING);
        }

        // (3) `input` comes back within one batch, and the scheduler asks to be woken for it.
        let holder = s.holder(&Lock::Input);
        let released_by_cmd = match &cmd {
            SchedCmd::Release { task, locks } => {
                locks.contains(&Lock::Input) && Some(*task) == pre_input
            }
            SchedCmd::StepEnded { task }
            | SchedCmd::CardWait { task, .. }
            | SchedCmd::CardMismatch { task } => Some(*task) == pre_input,
            _ => false,
        };
        let revoked = out.iter().any(
            |e| matches!(e, SchedEvent::Revoked { locks, .. } if locks.contains(&Lock::Input)),
        );
        w.input = match holder {
            None => None,
            Some(h) => match w.input {
                Some((p, since))
                    if p == h && !(input_regranted && (released_by_cmd || revoked)) =>
                {
                    Some((h, since))
                }
                _ => Some((h, now)),
            },
        };
        if let Some((h, since)) = w.input {
            prop_assert!(
                now.duration_since(since) < INPUT_BATCH,
                "{h:?} kept input too long"
            );
            prop_assert!(
                wake.is_some_and(|at| at <= since + INPUT_BATCH),
                "no wakeup to take input back"
            );
        }

        // (4) With `input` free, the newest command's eligible request never waits on locks.
        if holder.is_none()
            && let Some(n) = w.newest
            && let Some((_, wanted)) = s.waiting().find(|(id, _)| *id == n)
            && wanted.contains(&Lock::Input)
            && matches!(s.state(n), Some(TaskState::WaitingLocks { .. }))
        {
            let free = wanted
                .iter()
                .all(|l| !l.exclusive() || s.holder(l).is_none_or(|h| h == n));
            prop_assert!(
                !free,
                "the newest command waits with every lock it needs free"
            );
        }

        // (5) A grant overtakes an earlier waiting request only with disjoint locks.
        let still: Vec<(TaskId, Vec<Lock>)> = s.waiting().map(|(id, l)| (id, l.to_vec())).collect();
        for e in &out {
            let SchedEvent::Granted { task: g, .. } = e else {
                continue;
            };
            let (pos, wanted) = match pre_waiting.iter().position(|(id, _)| id == g) {
                Some(p) => (p, pre_waiting[p].1.clone()),
                None => {
                    let raw = match &cmd {
                        SchedCmd::NeedLocks { task, locks }
                        | SchedCmd::CardConfirmed { task, locks }
                            if task == g =>
                        {
                            locks.clone()
                        }
                        _ => continue,
                    };
                    let had = &pre_held.iter().find(|(id, _)| id == g).expect("known").1;
                    (
                        pre_waiting.len(),
                        raw.into_iter().filter(|l| !had.contains(l)).collect(),
                    )
                }
            };
            let newest_input = Some(*g) == w.newest && wanted.contains(&Lock::Input);
            // The one wait a step may do holding locks goes ahead of steps that need what it holds.
            let held_before = &pre_held.iter().find(|(id, _)| id == g).expect("known").1;
            let adds_input = wanted == [Lock::Input] && !held_before.is_empty();
            for (wt, wl) in &pre_waiting[..pos] {
                let waits = still.iter().any(|(id, _)| id == wt)
                    && matches!(s.state(*wt), Some(TaskState::WaitingLocks { .. }));
                if !waits || newest_input || adds_input {
                    continue;
                }
                let shared = wanted.iter().any(|l| l.exclusive() && wl.contains(l));
                prop_assert!(!shared, "{g:?} overtook {wt:?} on a shared lock");
            }
        }

        // (7) A stop clears every lock at once.
        if matches!(cmd, SchedCmd::StopAll) {
            for lock in locks() {
                prop_assert_eq!(s.holder(&lock), None);
            }
            prop_assert_eq!(s.waiting().count(), 0);
            prop_assert_eq!(s.running(), 0);
            prop_assert_eq!(wake, None);
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_interleavings_keep_every_rule(ops in prop::collection::vec(op(), 1..120)) {
        check(ops)?;
    }
}

/// Where a worker following the executor's protocol is in its one step.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Queued,
    Started,
    WantsSlow,
    WantsInput,
    HasInput,
    Done,
}

/// A worker as the executor runs one: its target's locks, a read under them, then `input` for each
/// batch, given up and asked for again between batches.
struct Worker {
    id: TaskId,
    slow: Vec<Lock>,
    batches: u32,
    phase: Phase,
    granted: bool,
}

#[derive(Clone, Debug)]
enum Env {
    Advance(usize),
    Submit(usize),
    Clock(u64),
    Typing,
    Speaking(bool),
    Game(bool),
}

fn env() -> impl Strategy<Value = Env> {
    prop_oneof![
        12 => (0..WORKERS).prop_map(Env::Advance),
        2 => (0..WORKERS).prop_map(Env::Submit),
        4 => (0..200u64).prop_map(Env::Clock),
        1 => Just(Env::Typing),
        1 => any::<bool>().prop_map(Env::Speaking),
        1 => any::<bool>().prop_map(Env::Game),
    ]
}

const WORKERS: usize = 5;

fn feed(
    s: &mut Scheduler,
    now: Instant,
    cmd: SchedCmd,
    workers: &mut [Worker],
) -> Result<(), TestCaseError> {
    let mut out = Vec::new();
    prop_assert!(
        s.handle(cmd.clone(), now, &mut out).is_ok(),
        "{cmd:?} refused"
    );
    let mut keep_going = Vec::new();
    for e in out {
        match e {
            SchedEvent::Start { task, .. } => {
                if let Some(w) = workers.iter_mut().find(|w| w.id == task) {
                    w.phase = Phase::Started;
                }
            }
            SchedEvent::Granted { task, .. } => {
                if let Some(w) = workers.iter_mut().find(|w| w.id == task) {
                    w.granted = true;
                }
            }
            SchedEvent::Forget(task) => {
                if let Some(w) = workers.iter_mut().find(|w| w.id == task) {
                    w.phase = Phase::Done;
                }
            }
            SchedEvent::AskKeepGoing(task) => keep_going.push(task),
            _ => {}
        }
    }
    for task in keep_going {
        feed(s, now, SchedCmd::KeepGoing(task), workers)?;
    }
    Ok(())
}

fn advance(
    s: &mut Scheduler,
    now: Instant,
    i: usize,
    workers: &mut [Worker],
) -> Result<(), TestCaseError> {
    let (id, slow) = (workers[i].id, workers[i].slow.clone());
    let task = id;
    let all: Vec<Lock> = slow.iter().cloned().chain([Lock::Input]).collect();
    match workers[i].phase {
        Phase::Queued | Phase::Done => {}
        Phase::Started => {
            workers[i].phase = Phase::WantsSlow;
            let timeout = Duration::from_secs(36_000);
            feed(
                s,
                now,
                SchedCmd::StepStarted {
                    task,
                    timeout,
                    side_effect: true,
                },
                workers,
            )?;
            feed(s, now, SchedCmd::NeedLocks { task, locks: slow }, workers)?;
        }
        Phase::WantsSlow if workers[i].granted => {
            workers[i].granted = false;
            workers[i].phase = Phase::WantsInput;
            let locks = vec![Lock::Input];
            feed(s, now, SchedCmd::NeedLocks { task, locks }, workers)?;
        }
        Phase::WantsInput if workers[i].granted => {
            workers[i].granted = false;
            workers[i].phase = Phase::HasInput;
        }
        Phase::HasInput if workers[i].batches > 0 => {
            workers[i].batches -= 1;
            workers[i].phase = Phase::WantsInput;
            let locks = vec![Lock::Input];
            feed(s, now, SchedCmd::Release { task, locks }, workers)?;
            feed(s, now, SchedCmd::NeedLocks { task, locks: all }, workers)?;
        }
        Phase::HasInput => {
            feed(s, now, SchedCmd::StepEnded { task }, workers)?;
            feed(s, now, SchedCmd::TaskDone { task }, workers)?;
        }
        Phase::WantsSlow | Phase::WantsInput => {}
    }
    Ok(())
}

/// Workers that keep to the protocol, in any order, with the batch timer running and the user typing,
/// speaking and gaming: only `input` is ever waited for while holding a lock, nothing holding `input`
/// waits, and once the user is quiet every task ends, with step timers far too long to rescue a hang.
fn check_liveness(plans: Vec<(usize, u32)>, ops: Vec<Env>) -> Result<(), TestCaseError> {
    let t0 = Instant::now();
    let mut now = t0;
    let mut s = Scheduler::new();
    let locks = [vec![], vec![win(1)], vec![win(2)], vec![win(1), win(2)]];
    let mut workers: Vec<Worker> = plans
        .into_iter()
        .enumerate()
        .map(|(i, (slow, batches))| Worker {
            id: t(i as u32 + 1),
            slow: locks[slow].clone(),
            batches,
            phase: Phase::Queued,
            granted: false,
        })
        .collect();
    let mut submitted = [false; WORKERS];
    let submit = |s: &mut Scheduler, now, i: usize, workers: &mut Vec<Worker>| {
        let spec = TaskSpec {
            origin: Origin::Command,
            kind: TaskKind::Plain,
            after: None,
        };
        let task = workers[i].id;
        feed(s, now, SchedCmd::Submit { task, spec }, workers)
    };
    let holds_and_waits_only_for_input = |s: &Scheduler| -> Result<(), TestCaseError> {
        for (id, wanted) in s.waiting() {
            let held = s.held_by(id);
            prop_assert!(
                held.is_empty() || wanted == [Lock::Input],
                "{id:?} holds {held:?} and waits for {wanted:?}"
            );
            prop_assert!(!held.contains(&Lock::Input), "{id:?} waits holding input");
        }
        Ok(())
    };
    for op in ops {
        match op {
            Env::Advance(i) => advance(&mut s, now, i, &mut workers)?,
            Env::Submit(i) => {
                if !std::mem::replace(&mut submitted[i], true) {
                    submit(&mut s, now, i, &mut workers)?;
                }
            }
            Env::Clock(ms) => {
                now += Duration::from_millis(ms);
                feed(&mut s, now, SchedCmd::Tick, &mut workers)?;
            }
            Env::Typing => feed(
                &mut s,
                now,
                SchedCmd::UserInput { island: false },
                &mut workers,
            )?,
            Env::Speaking(on) => feed(&mut s, now, SchedCmd::UserSpeaking(on), &mut workers)?,
            Env::Game(true) => feed(&mut s, now, SchedCmd::GameStarted, &mut workers)?,
            Env::Game(false) => feed(&mut s, now, SchedCmd::GameEnded, &mut workers)?,
        }
        holds_and_waits_only_for_input(&s)?;
    }
    for (i, done) in submitted.iter().enumerate() {
        if !done {
            submit(&mut s, now, i, &mut workers)?;
        }
    }
    feed(&mut s, now, SchedCmd::UserSpeaking(false), &mut workers)?;
    feed(&mut s, now, SchedCmd::GameEnded, &mut workers)?;
    now += Duration::from_secs(2);
    for _ in 0..2_000 {
        if workers.iter().all(|w| w.phase == Phase::Done) {
            return Ok(());
        }
        for i in 0..WORKERS {
            advance(&mut s, now, i, &mut workers)?;
            holds_and_waits_only_for_input(&s)?;
        }
        now += Duration::from_millis(50);
        feed(&mut s, now, SchedCmd::Tick, &mut workers)?;
    }
    let stuck: Vec<_> = workers.iter().map(|w| (w.id, w.phase)).collect();
    let waiting: Vec<_> = s.waiting().collect();
    Err(TestCaseError::fail(format!(
        "hung: {stuck:?}, waiting {waiting:?}"
    )))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn workers_keeping_the_protocol_always_finish(
        plans in prop::collection::vec((0..4usize, 0..4u32), WORKERS),
        ops in prop::collection::vec(env(), 1..200),
    ) {
        check_liveness(plans, ops)?;
    }
}
