//! The step loop, on the task's worker thread: check, preview, gate, locks, run, verify. It talks to
//! the coordinator only through channels, so it reaches the scheduler through its commands.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use cay_platform::{Platform, PlatformError, Rect};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{CardId, ProfileId, SkillId, TaskId, WindowId};
use cay_skill_api::lock::{HeldLocks, Lock};
use cay_skill_api::manifest::{ArgName, Manifest, SideEffect};
use cay_skill_api::memory::Way;
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{
    CancelToken, Choice, Ctx, ExtensionApi, InputTurns, MemoryView, Precheck, Preview, PreviewLine,
    Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use super::composite::{Step, expand_plan, output_field};
use super::gate::{Gate, gate_for};
use super::{StepContext, StepPlan, TaskProvenance};
use crate::classifier::{classify, classify_in_goal};
use crate::sched::SchedCmd;
use crate::skills::SkillRegistry;

/// How long `verify` has after `run`: a browser took 4 s to show on a laptop on battery.
const VERIFY_LIMIT: Duration = Duration::from_secs(6);
/// What a question's step may take beside the wait for its answer, which doesn't count.
const ASK_STEP: Duration = Duration::from_secs(8);
/// A look older than this when `input` comes is done again before anything acts on it.
pub(crate) const LOOK_FRESH: Duration = Duration::from_millis(100);

/// What the worker tells the coordinator, in order.
#[derive(Debug)]
pub enum TaskEvent {
    /// Pass this to the scheduler.
    Sched(SchedCmd),
    /// Show this card. After a re-verify mismatch it is the same card, with the new target. The
    /// answer to it names its `armed_at`, so one meant for an earlier showing never counts.
    Card(Box<Card>),
    /// Say what changed; the card that follows shows the rest.
    Changed {
        task: TaskId,
        line: usize,
        why: UserText,
    },
    Verified {
        task: TaskId,
        line: usize,
        verified: Verified,
        /// The step's own summary.
        said: UserText,
    },
    /// What the step left to undo. `offer`: show Undo for 30 s.
    Undo {
        task: TaskId,
        line: usize,
        undo: UndoRecord,
        offer: bool,
    },
    /// How long a step that ran took. `waited` is for the user and for locks.
    Timed {
        skill: SkillId,
        looked: Duration,
        waited: Duration,
        acted: Duration,
        checked: Duration,
        ok: bool,
    },
    /// The line to show for a step that was dropped, handed back or failed.
    Failed {
        task: TaskId,
        line: usize,
        why: UserText,
        /// What went wrong in fixed words and numbers ([`SkillError::code`]), never anything the user
        /// said, wrote or has.
        code: String,
        /// The skill of the step that failed; `None` when the plan failed before any.
        skill: Option<SkillId>,
        /// What the user can pick from, when its first step needs them to. Nothing was done yet, so a
        /// pick runs the plan again.
        choice: Option<Box<Choice>>,
    },
    /// Preview only: what the step would have done. It did nothing.
    Would {
        task: TaskId,
        line: usize,
        /// Empty when the steps before it leave nothing to look at.
        title: UserText,
        /// Whether it would have shown a card first.
        asks: bool,
        /// Where on the screen it would act, in pixels.
        at: Option<Rect>,
    },
    /// What a goal is about to do, for the island.
    Doing { task: TaskId, title: UserText },
    /// The goal comes down to these commands, to run once this task is done.
    Commands {
        task: TaskId,
        commands: Vec<UserText>,
    },
    /// What a goal has to say at its end, such as the answer it was asked for.
    Told { task: TaskId, line: UserText },
    /// Its card no longer waits for an answer: take it away.
    Withdrawn(TaskId),
    /// What was heard on an open microphone was not meant for Cay; the task ends with nothing done.
    NotMine(TaskId),
    /// The steps a goal took, and, when it was met, how to go that way again.
    Went {
        task: TaskId,
        did: Vec<UserText>,
        way: Option<Box<Way>>,
    },
    /// A screen task stopped to ask: why, and the steps it took so far. The answer is a new command.
    Asked {
        task: TaskId,
        why: UserText,
        did: Vec<UserText>,
    },
}

/// What the coordinator tells the worker.
#[derive(Debug)]
pub enum WorkerCmd {
    Granted {
        locks: HeldLocks,
        reverify: bool,
    },
    /// The result of `on_reply` for this task's card, as shown at `shown` (its `armed_at`).
    Card {
        shown: Instant,
        answer: CardAnswer,
    },
    /// What the user said to a planner's question, as shown at `shown`.
    Said {
        shown: Instant,
        text: UserText,
    },
    /// What the user said about this goal while it runs. A card of it that shows goes away unanswered.
    Added(UserText),
    /// The scheduler took these locks back; the worker asks again before it acts.
    Revoked(Vec<Lock>),
    Cancel,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CardAnswer {
    Confirmed,
    Declined,
}

/// One task as its worker sees it.
pub struct TaskRun<'a> {
    pub id: TaskId,
    pub plan: &'a Plan,
    pub profile: Option<ProfileId>,
    pub target: Option<WindowId>,
    /// Set by the coordinator on a stop; a running skill checks it between sub-steps.
    pub cancel: CancelToken,
    /// The step of the expanded plan to start at: the scheduler's saved step after a restart, else
    /// 0. Earlier steps have run and never run again; their outputs are gone, so a step that needs
    /// one fails.
    pub start: usize,
}

pub struct Executor<'a> {
    pub reg: &'a SkillRegistry,
    pub platform: &'a Platform,
    pub memory: &'a dyn MemoryView,
    pub ext: Option<&'a dyn ExtensionApi>,
    pub to_coord: Sender<TaskEvent>,
    pub from_coord: Receiver<WorkerCmd>,
    /// Time spent waiting on locks and cards so far, which a screen task's clock leaves out.
    pub waited: Cell<Duration>,
    /// What the user said about the goal that its planner hasn't been told yet.
    pub added: RefCell<Vec<UserText>>,
    /// While true, no skill runs: each step only says what it would do, opening an app included. Read
    /// again just before each action, so turning it on also stops a task already going.
    pub preview: &'a AtomicBool,
}

/// Why a task stopped early.
pub(super) enum Stop {
    /// The coordinator stopped it, or the user declined; the scheduler already knows or is told.
    Quiet,
    /// The sentence to show, and [`TaskEvent::Failed`]'s code.
    Failed(UserText, String),
    /// The user said something about the goal while its card showed, so the step did not run.
    Changed,
}

/// The code of a step the gate refused, so nothing of it happened.
pub(super) const REFUSED: &str = "refused";

fn failed(why: UserText, code: &str) -> Stop {
    Stop::Failed(why, code.into())
}

impl From<SkillError> for Stop {
    fn from(e: SkillError) -> Stop {
        let code = e.code();
        let why = match e {
            SkillError::Cancelled => return Stop::Quiet,
            SkillError::Precondition(u) | SkillError::Verify(u) => u,
            SkillError::Choose(c) => c.question,
            SkillError::Timeout => UserText("That took too long, so I stopped.".into()),
            SkillError::Platform(_) | SkillError::Extension(_) | SkillError::Api { .. } => {
                UserText("That didn't work, so I stopped.".into())
            }
        };
        Stop::Failed(why, code)
    }
}

impl Executor<'_> {
    /// Expands the plan, runs its steps in order and ends the task. Every step runs at most once:
    /// nothing here retries, and a failed step ends the task. The `line` of every event counts these
    /// steps, so a composite's are told apart.
    pub fn run_task(&self, run: &TaskRun, prov: &mut TaskProvenance) {
        let expanded = expand_plan(run.plan, self.reg.manifests(), self.memory);
        let expanded = match expanded {
            Ok(e) => e,
            Err(why) => return self.fail(run, run.start, None, failed(why, "bad plan")),
        };
        for id in expanded.named_aliases {
            prov.name_alias(id);
        }
        let mut outputs = vec![None; run.start];
        for (i, step) in expanded.steps.iter().enumerate().skip(run.start) {
            if run.cancel.is_cancelled() {
                return;
            }
            match self.run_line(run, prov, i, step, &outputs) {
                Ok((output, _)) => outputs.push(output),
                // The steps before it did nothing, so this says nothing about the real run.
                Err(Stop::Failed(..)) if i > run.start && self.previewing() => {
                    self.would(run, i, String::new(), false, None);
                    break;
                }
                Err(stop) => return self.fail(run, i, Some(&step.line.skill), stop),
            }
        }
        self.send(TaskEvent::Sched(SchedCmd::TaskDone { task: run.id }));
    }

    fn look(
        &self,
        run: &TaskRun,
        i: usize,
        skill: &dyn Skill,
        args: &Args,
        ctx: &Ctx,
    ) -> Result<(Precheck, Preview), Stop> {
        look(skill, args, ctx).map_err(|e| match e {
            // After a later step, running the plan again would repeat the ones before it.
            LookError::Skill(SkillError::Choose(choice)) if i == 0 => {
                self.send(TaskEvent::Failed {
                    task: run.id,
                    line: i,
                    why: choice.question.clone(),
                    code: "needs a choice".into(),
                    skill: Some(skill.manifest().id.clone()),
                    choice: Some(choice),
                });
                self.send(TaskEvent::Sched(SchedCmd::TaskFailed { task: run.id }));
                Stop::Quiet
            }
            e => e.into(),
        })
    }

    pub(super) fn previewing(&self) -> bool {
        self.preview.load(Ordering::SeqCst)
    }

    fn would(&self, run: &TaskRun, line: usize, title: String, asks: bool, at: Option<Rect>) {
        self.send(TaskEvent::Would {
            task: run.id,
            line,
            title: UserText(title),
            asks,
            at,
        });
        self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
    }

    /// Looks and gates as a real run would, then only says what it would do.
    #[allow(clippy::too_many_arguments)]
    fn preview_line(
        &self,
        run: &TaskRun,
        prov: &TaskProvenance,
        i: usize,
        m: &Manifest,
        skill: &dyn Skill,
        args: &Args,
        timeout: Duration,
    ) -> Result<Option<String>, Stop> {
        let none = HeldLocks::none();
        let ctx = self.ctx(run, &none, Instant::now() + timeout);
        let (precheck, preview) = self.look(run, i, skill, args, &ctx)?;
        let print = self.fingerprint(&precheck, &preview);
        let asks = match judge(run, prov, i, m, args, &precheck, &preview, print)? {
            Gate::Refuse(why) | Gate::HandBack(why) => return Err(failed(why, REFUSED)),
            Gate::Run { .. } => false,
            Gate::Card(_) => true,
        };
        let at = skill.place(args, &ctx);
        self.would(run, i, preview.title.0, asks, at);
        Ok(None)
    }

    /// Ends the task for a step that stopped; one that stopped quietly says nothing.
    fn fail(&self, run: &TaskRun, line: usize, skill: Option<&SkillId>, stop: Stop) {
        let Stop::Failed(why, code) = stop else {
            return;
        };
        self.send(TaskEvent::Failed {
            task: run.id,
            line,
            why,
            code,
            skill: skill.cloned(),
            choice: None,
        });
        self.send(TaskEvent::Sched(SchedCmd::TaskFailed { task: run.id }));
    }

    /// Runs one step, and returns its output and whether what it did was seen.
    pub(super) fn run_line(
        &self,
        run: &TaskRun,
        prov: &mut TaskProvenance,
        i: usize,
        step: &Step,
        outputs: &[Option<String>],
    ) -> Result<(Option<String>, bool), Stop> {
        let missing = || failed(UserText("I can't do that yet.".into()), "no such skill");
        let line = &step.line;
        let m = self
            .reg
            .manifests()
            .get(&line.skill.0)
            .ok_or_else(missing)?;
        let skill = self.reg.get(&line.skill).ok_or_else(missing)?;
        let args = resolve(&line.args, &step.fields, outputs)?;
        let timeout = Duration::from_millis(u64::from(m.timeout_ms));
        self.send(TaskEvent::Sched(SchedCmd::StepStarted {
            task: run.id,
            timeout,
            side_effect: m.side_effect != Some(SideEffect::Read),
        }));
        if m.only_opens {
            let opens = SchedCmd::OnlyOpens { task: run.id };
            self.send(TaskEvent::Sched(opens));
        }

        if self.previewing() {
            let would = self.preview_line(run, prov, i, m, &**skill, &args, timeout)?;
            return Ok((would, false));
        }
        let (began, waited) = (Instant::now(), self.waited.get());
        let Decided {
            locks,
            precheck,
            offer_undo,
        } = self.decide(run, prov, i, m, &**skill, &args, timeout)?;
        // Turned on while this waited for a card or a lock.
        if self.previewing() {
            let would = self.preview_line(run, prov, i, m, &**skill, &args, timeout)?;
            return Ok((would, false));
        }

        if run.cancel.is_cancelled() {
            return Err(Stop::Quiet);
        }
        let turns = Turns {
            exec: self,
            task: run.id,
            target: run.target.filter(|_| precheck.needs_foreground),
            brings: prov.is_goal(),
            needs: precheck.locks.clone(),
            held: Cell::new(true),
            cancel: run.cancel.clone(),
        };
        // It may run while the user types, so it gets nothing to press with.
        let locks = if m.only_opens {
            locks.only(|l| *l != Lock::Input)
        } else {
            locks
        };
        let mut ctx = self.ctx(run, &locks, Instant::now() + timeout);
        if precheck.locks.contains(&Lock::Input) && !m.only_opens {
            ctx.turns = Some(&turns);
        }
        let waited = self.waited.get().saturating_sub(waited);
        let looked = began.elapsed().saturating_sub(waited);
        let acting = Instant::now();
        // At most one call for this line: no path comes back here.
        let outcome = skill.run(&args, &ctx);
        let acted = acting.elapsed();
        let timed = |checked, ok| {
            self.send(TaskEvent::Timed {
                skill: line.skill.clone(),
                looked,
                waited,
                acted,
                checked,
                ok,
            });
        };
        if outcome.is_err() {
            timed(Duration::ZERO, false);
        }
        let outcome = outcome?;

        // Only the target's own lock stays through verify.
        let release: Vec<Lock> = precheck
            .locks
            .iter()
            .filter(|l| !matches!(l, Lock::Tab { .. } | Lock::Window { .. }))
            .cloned()
            .collect();
        if !release.is_empty() {
            self.send(TaskEvent::Sched(SchedCmd::Release {
                task: run.id,
                locks: release,
            }));
        }
        if let Some(undo) = outcome.undo.clone() {
            self.send(TaskEvent::Undo {
                task: run.id,
                line: i,
                undo,
                offer: offer_undo,
            });
        }
        let kept = locks.only(|l| matches!(l, Lock::Tab { .. } | Lock::Window { .. }));
        let ctx = self.ctx(run, &kept, Instant::now() + VERIFY_LIMIT);
        let checking = Instant::now();
        let verified = skill.verify(&outcome, &ctx);
        timed(
            checking.elapsed(),
            !matches!(verified, Err(_) | Ok(Verified::No(_))),
        );
        let verified = verified?;
        if let Verified::No(why) = &verified {
            return Err(failed(why.clone(), "verify failed"));
        }
        let seen = matches!(verified, Verified::Yes);
        self.send(TaskEvent::Verified {
            task: run.id,
            line: i,
            verified,
            said: outcome.summary,
        });
        self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
        prov.record_output(i, m);
        Ok((outcome.output, seen))
    }

    /// Reads the world with no lock held, gates, and comes back only holding what `run` needs,
    /// with any card confirmed and its target re-verified. A changed target shows the card again.
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &self,
        run: &TaskRun,
        prov: &TaskProvenance,
        i: usize,
        m: &Manifest,
        skill: &dyn Skill,
        args: &Args,
        timeout: Duration,
    ) -> Result<Decided, Stop> {
        let none = HeldLocks::none();
        let mut shown_before = false;
        let mut changed = None;
        loop {
            let (precheck, preview) = self.look(
                run,
                i,
                skill,
                args,
                &self.ctx(run, &none, Instant::now() + timeout),
            )?;
            let fingerprint = self.fingerprint(&precheck, &preview);
            let gate = judge(
                run,
                prov,
                i,
                m,
                args,
                &precheck,
                &preview,
                fingerprint.clone(),
            )?;
            match gate {
                Gate::Refuse(why) | Gate::HandBack(why) => return Err(failed(why, REFUSED)),
                Gate::Run { offer_undo } => {
                    let needs_ask =
                        !precheck.locks.is_empty() || m.side_effect != Some(SideEffect::Read);
                    if !needs_ask {
                        return Ok(Decided {
                            locks: HeldLocks::none(),
                            precheck,
                            offer_undo,
                        });
                    }
                    self.send(TaskEvent::Sched(SchedCmd::NeedLocks {
                        task: run.id,
                        locks: without_input(&precheck.locks),
                    }));
                    let locks = self.wait_granted()?;
                    // The world may have moved while it waited: gate again on any change.
                    let seen = Seen {
                        precheck: &precheck,
                        preview: &preview,
                        fingerprint: &fingerprint,
                    };
                    if let Ok((locks, precheck)) =
                        self.recheck(run, skill, args, timeout, locks, seen)?
                    {
                        return Ok(Decided {
                            locks,
                            precheck,
                            offer_undo,
                        });
                    }
                }
                Gate::Card(card) => {
                    let shown = card.armed_at;
                    let cmd = if shown_before {
                        SchedCmd::CardMismatch { task: run.id }
                    } else {
                        SchedCmd::CardWait {
                            task: run.id,
                            card: card.id,
                        }
                    };
                    self.send(TaskEvent::Sched(cmd));
                    if let Some(why) = changed.take() {
                        self.send(TaskEvent::Changed {
                            task: run.id,
                            line: i,
                            why,
                        });
                    }
                    self.send(TaskEvent::Card(card));
                    shown_before = true;
                    // What was said before it showed is not in it.
                    let answer = if self.added.borrow().is_empty() {
                        self.wait_card(shown)
                    } else {
                        Err(Stop::Changed)
                    };
                    if matches!(answer, Err(Stop::Changed)) {
                        // The wait is over, and nothing is held or done.
                        self.send(TaskEvent::Withdrawn(run.id));
                        self.send(TaskEvent::Sched(SchedCmd::CardConfirmed {
                            task: run.id,
                            locks: Vec::new(),
                        }));
                        self.wait_granted()?;
                        return Err(Stop::Changed);
                    }
                    if answer? == CardAnswer::Declined {
                        self.send(TaskEvent::Sched(SchedCmd::CardDeclined { task: run.id }));
                        return Err(Stop::Quiet);
                    }
                    self.send(TaskEvent::Sched(SchedCmd::CardConfirmed {
                        task: run.id,
                        locks: without_input(&precheck.locks),
                    }));
                    let locks = self.wait_granted()?;
                    // Every confirm re-checks the target, under the locks, before acting.
                    let seen = Seen {
                        precheck: &precheck,
                        preview: &preview,
                        fingerprint: &fingerprint,
                    };
                    match self.recheck(run, skill, args, timeout, locks, seen)? {
                        Ok((locks, precheck)) => {
                            return Ok(Decided {
                                locks,
                                precheck,
                                offer_undo: false,
                            });
                        }
                        Err(why) => changed = Some(why),
                    }
                }
            }
        }
    }

    /// Reads the world again under `locks`, which leave out `input`: a read can take longer than a
    /// batch of `input` lasts, so `input` is asked for last, and only `run` holds it. The inner `Ok`
    /// means nothing changed since `seen`, the live target is the one shown, and every lock it needs
    /// is held; if one was taken back meanwhile or is missing from the grant, all of them are given
    /// back and asked for again at once, and the world read again. The inner `Err` says what changed,
    /// with the locks given back. `input` is the one lock a step waits for while it holds others:
    /// any other could wait on a step that is waiting behind it for the lock it holds, for good.
    fn recheck(
        &self,
        run: &TaskRun,
        skill: &dyn Skill,
        args: &Args,
        timeout: Duration,
        mut locks: HeldLocks,
        seen: Seen,
    ) -> Result<Result<(HeldLocks, Precheck), UserText>, Stop> {
        loop {
            let ctx = self.ctx(run, &locks, Instant::now() + timeout);
            let (again, after) = look(skill, args, &ctx)?;
            let live = self.fingerprint(&again, &after);
            let dirty = matches!(
                live,
                Fingerprint::Chat {
                    compose_empty: false,
                    ..
                }
            );
            let same = live == *seen.fingerprint
                && self.names_target(&live, &after)
                && after.full_text == seen.preview.full_text
                && after.class == seen.preview.class
                && after.target == seen.preview.target
                && again.locks == seen.precheck.locks
                // A page can relabel an element after the look: the class was read from this one.
                && again.looked_at == seen.precheck.looked_at;
            if dirty || !same {
                let why = match after
                    .target
                    .as_ref()
                    .filter(|_| after.target != seen.preview.target)
                {
                    _ if dirty => {
                        "There's already text in the message box, so I didn't send.".into()
                    }
                    Some(t) => format!("The chat changed to {}.", t.recipient),
                    None => "This changed, so look at it again.".into(),
                };
                self.send(TaskEvent::Sched(SchedCmd::Release {
                    task: run.id,
                    locks: seen.precheck.locks.clone(),
                }));
                return Ok(Err(UserText(why)));
            }
            // A take-back in the same scheduler call as a grant reaches the worker before it and is
            // dropped there, so the grant itself is checked too.
            let slow = without_input(&again.locks);
            let taken = self.taken_back()?;
            if !taken && slow.iter().all(|l| locks.holds(l)) {
                if slow.len() == again.locks.len() {
                    return Ok(Ok((locks, again)));
                }
                let asked = Instant::now();
                self.send(TaskEvent::Sched(SchedCmd::NeedLocks {
                    task: run.id,
                    locks: vec![Lock::Input],
                }));
                locks = self.wait_granted()?;
                let taken = self.taken_back()?;
                if !taken && again.locks.iter().all(|l| locks.holds(l)) {
                    if asked.elapsed() <= LOOK_FRESH {
                        return Ok(Ok((locks, again)));
                    }
                    // `input` can take as long as the user types: what it read has gone stale.
                    self.send(TaskEvent::Sched(SchedCmd::Release {
                        task: run.id,
                        locks: vec![Lock::Input],
                    }));
                    locks = locks.only(|l| *l != Lock::Input);
                    continue;
                }
            }
            self.send(TaskEvent::Sched(SchedCmd::Release {
                task: run.id,
                locks: seen.precheck.locks.clone(),
            }));
            self.send(TaskEvent::Sched(SchedCmd::NeedLocks {
                task: run.id,
                locks: without_input(&seen.precheck.locks),
            }));
            locks = self.wait_granted()?;
        }
    }

    /// Whether a lock was taken back since the last grant. Called just before `run`, so a stop that
    /// came after the grant also ends here.
    pub(super) fn taken_back(&self) -> Result<bool, Stop> {
        let mut taken = false;
        while let Ok(cmd) = self.from_coord.try_recv() {
            match cmd {
                WorkerCmd::Cancel => return Err(Stop::Quiet),
                WorkerCmd::Revoked(_) => taken = true,
                WorkerCmd::Added(text) => self.added.borrow_mut().push(text),
                WorkerCmd::Granted { .. } | WorkerCmd::Card { .. } | WorkerCmd::Said { .. } => {}
            }
        }
        Ok(taken)
    }

    /// A live chat must be the one the card names: its channel, recipient and account.
    fn names_target(&self, live: &Fingerprint, p: &Preview) -> bool {
        let Fingerprint::Chat {
            channel,
            recipient_hash,
            account_hash,
            ..
        } = live
        else {
            return true;
        };
        let Some(t) = &p.target else { return true };
        let hash = |s: &str| self.platform.crypto.sha256(&mut s.as_bytes()).ok();
        *channel == t.channel
            && hash(&t.recipient).as_ref() == Some(recipient_hash)
            && hash(&t.account).as_ref() == Some(account_hash)
    }

    pub(super) fn ctx<'b>(
        &'b self,
        run: &TaskRun,
        locks: &'b HeldLocks,
        deadline: Instant,
    ) -> Ctx<'b> {
        Ctx {
            task: run.id,
            platform: self.platform,
            memory: self.memory,
            ext: self.ext,
            cancel: run.cancel.clone(),
            deadline,
            locks,
            bench: false,
            profile: run.profile.clone(),
            target: run.target,
            turns: None,
        }
    }

    /// A channel gone means the coordinator went first; there is nobody left to tell.
    pub(super) fn send(&self, e: TaskEvent) {
        let _ = self.to_coord.send(e);
    }

    /// A second answer to a card, or a take-back of the grant before this one, counts for nothing.
    fn wait_granted(&self) -> Result<HeldLocks, Stop> {
        let start = Instant::now();
        let got = loop {
            match self.from_coord.recv() {
                Ok(WorkerCmd::Granted { locks, .. }) => break Ok(locks),
                Ok(WorkerCmd::Added(text)) => self.added.borrow_mut().push(text),
                Ok(WorkerCmd::Card { .. } | WorkerCmd::Said { .. } | WorkerCmd::Revoked(_)) => {}
                Ok(WorkerCmd::Cancel) | Err(_) => break Err(Stop::Quiet),
            }
        };
        self.waited.set(self.waited.get() + start.elapsed());
        got
    }

    /// Only an answer to the card as shown now counts: one given before it changed must not confirm
    /// what the user has not seen.
    fn wait_card(&self, now_shown: Instant) -> Result<CardAnswer, Stop> {
        let start = Instant::now();
        let got = loop {
            match self.from_coord.recv() {
                Ok(WorkerCmd::Card { shown, answer }) if shown == now_shown => break Ok(answer),
                Ok(WorkerCmd::Added(text)) => {
                    self.added.borrow_mut().push(text);
                    break Err(Stop::Changed);
                }
                Ok(WorkerCmd::Card { .. })
                | Ok(WorkerCmd::Said { .. })
                | Ok(WorkerCmd::Granted { .. })
                | Ok(WorkerCmd::Revoked(_)) => {}
                Ok(WorkerCmd::Cancel) | Err(_) => break Err(Stop::Quiet),
            }
        };
        self.waited.set(self.waited.get() + start.elapsed());
        got
    }

    /// Shows a planner's question and waits for as long as it takes. `None`: the user won't answer.
    pub(super) fn ask_user(
        &self,
        run: &TaskRun,
        question: &UserText,
        options: &[UserText],
    ) -> Result<Option<UserText>, Stop> {
        let card = Card {
            id: CardId(run.id.0.wrapping_mul(256).wrapping_add(253)),
            task: run.id,
            kind: CardKind::Question,
            title: question.clone(),
            body: CardBody::Options(options.to_vec()),
            accepts: Reply::Words(options.len() as u8),
            number: None,
            armed_at: Instant::now(),
            target_fingerprint: Fingerprint::None,
            expires: None,
        };
        let (task, now_shown) = (run.id, card.armed_at);
        self.send(TaskEvent::Sched(SchedCmd::StepStarted {
            task,
            timeout: ASK_STEP,
            side_effect: false,
        }));
        self.send(TaskEvent::Sched(SchedCmd::CardWait {
            task,
            card: card.id,
        }));
        self.send(TaskEvent::Card(Box::new(card)));
        let start = Instant::now();
        let got = loop {
            match self.from_coord.recv() {
                Ok(WorkerCmd::Said { shown, text }) if shown == now_shown => break Some(text),
                Ok(WorkerCmd::Card { shown, .. }) if shown == now_shown => break None,
                Ok(WorkerCmd::Added(text)) => self.added.borrow_mut().push(text),
                Ok(WorkerCmd::Cancel) | Err(_) => return Err(Stop::Quiet),
                Ok(_) => {}
            }
        };
        self.waited.set(self.waited.get() + start.elapsed());
        if got.is_none() {
            self.send(TaskEvent::Sched(SchedCmd::CardDeclined { task }));
            return Ok(None);
        }
        self.send(TaskEvent::Sched(SchedCmd::CardConfirmed {
            task,
            locks: Vec::new(),
        }));
        self.wait_granted()?;
        self.send(TaskEvent::Sched(SchedCmd::StepEnded { task }));
        Ok(got)
    }

    /// What re-verify compares: what `check` read live, else the paths and sizes, else everything
    /// the preview shows. A send's preview names its target from memory, so a send with no live
    /// reading gets `None`, which the gate refuses, as it does when hashing fails.
    fn fingerprint(&self, pre: &Precheck, p: &Preview) -> Fingerprint {
        if let Some(live) = &pre.target {
            return live.clone();
        }
        if p.target.is_some() {
            return Fingerprint::None;
        }
        let hash = |s: &str| self.platform.crypto.sha256(&mut s.as_bytes()).ok();
        let paths: Vec<_> = p
            .lines
            .iter()
            .filter_map(|l| match l {
                PreviewLine::Path(path, size) => Some((path.clone(), *size)),
                _ => None,
            })
            .collect();
        if !paths.is_empty() {
            return Fingerprint::Paths(paths);
        }
        let shown: String = p.lines.iter().map(line_text).collect();
        match hash(&format!("{}\n{shown}", p.title.0)) {
            Some(recipient_hash) => Fingerprint::Chat {
                channel: "preview".into(),
                recipient_hash,
                account_hash: recipient_hash,
                compose_empty: true,
            },
            None => Fingerprint::None,
        }
    }
}

/// The locks a re-read may hold.
fn without_input(locks: &[Lock]) -> Vec<Lock> {
    locks
        .iter()
        .filter(|l| **l != Lock::Input)
        .cloned()
        .collect()
}

/// `input` during `run`, through the scheduler like every other lock.
struct Turns<'e, 'x> {
    exec: &'e Executor<'x>,
    task: TaskId,
    /// The window that must be in front while `input` is used, if the step needs one.
    target: Option<WindowId>,
    /// It is a goal's, so it may bring that window back in front.
    brings: bool,
    needs: Vec<Lock>,
    held: Cell<bool>,
    cancel: CancelToken,
}

impl InputTurns for Turns<'_, '_> {
    fn give_back(&self) {
        if self.held.replace(false) {
            self.exec.send(TaskEvent::Sched(SchedCmd::Release {
                task: self.task,
                locks: vec![Lock::Input],
            }));
        }
    }

    fn ensure(&self) -> Result<(), PlatformError> {
        self.hold()?;
        match self.target {
            Some(w) if self.exec.platform.windows.foreground() != Some(w) => {
                Err(PlatformError::Denied)
            }
            _ => Ok(()),
        }
    }

    fn bring_back(&self, locks: &HeldLocks) -> Result<(), PlatformError> {
        let w = self.target.filter(|_| self.brings);
        let w = w.ok_or(PlatformError::Denied)?;
        self.hold()?;
        let Platform { windows, input, .. } = self.exec.platform;
        // Nobody wants a film, a show of slides or a game covered.
        let front = windows.foreground().filter(|front| *front != w);
        if front.is_some_and(|front| windows.fullscreen(front) == Ok(true)) {
            return Err(PlatformError::Denied);
        }
        if let Err(e) = windows.bring_forward(w) {
            // Windows lets only the program with the last input choose what is in front, and that was the
            // user's own click elsewhere. So the wheel turns by nothing where the pointer is.
            input.scroll(locks, input.pointer().ok_or(e)?, 0)?;
            windows.bring_forward(w)?;
        }
        Ok(())
    }
}

impl Turns<'_, '_> {
    /// Comes back holding `input`, which waits for a user who is using the PC.
    fn hold(&self) -> Result<(), PlatformError> {
        let stopped = |_| PlatformError::Cancelled;
        if self.cancel.is_cancelled() {
            return Err(PlatformError::Cancelled);
        }
        if self.exec.taken_back().map_err(stopped)? {
            self.held.set(false);
        }
        while !self.held.get() {
            // The scheduler adds only what is missing: `input` alone unless a stop or a park took
            // the rest too, in which case nothing is held and all of it comes back at once.
            self.exec.send(TaskEvent::Sched(SchedCmd::NeedLocks {
                task: self.task,
                locks: self.needs.clone(),
            }));
            let locks = self.exec.wait_granted().map_err(stopped)?;
            let taken = self.exec.taken_back().map_err(stopped)?;
            self.held
                .set(!taken && self.needs.iter().all(|l| locks.holds(l)));
        }
        Ok(())
    }
}

/// What the worker last read, which a re-check compares against.
#[derive(Clone, Copy)]
struct Seen<'a> {
    precheck: &'a Precheck,
    preview: &'a Preview,
    fingerprint: &'a Fingerprint,
}

struct Decided {
    locks: HeldLocks,
    precheck: Precheck,
    offer_undo: bool,
}

fn line_text(l: &PreviewLine) -> String {
    match l {
        PreviewLine::Kv(a, b) => format!("{a}\n{b}\n"),
        PreviewLine::Path(p, s) => format!("{}\n{s}\n", p.display()),
        PreviewLine::Warning(w) => format!("{w}\n"),
        PreviewLine::Diff { before, after } => format!("{before}\n{after}\n"),
    }
}

/// The gate's answer for a step as it was just read.
#[allow(clippy::too_many_arguments)]
fn judge(
    run: &TaskRun,
    prov: &TaskProvenance,
    i: usize,
    m: &Manifest,
    args: &Args,
    precheck: &Precheck,
    preview: &Preview,
    fingerprint: Fingerprint,
) -> Result<Gate, Stop> {
    let class = if prov.is_goal() {
        classify_in_goal
    } else {
        classify
    };
    let classified = precheck
        .looked_at
        .as_ref()
        .map(|l| class(&l.element, l.form.as_ref()));
    let step = StepPlan::new(m, args.clone(), classified, false);
    let sc = StepContext {
        task: run.id,
        prov,
        step: &step,
        manifest: m,
        preview,
    };
    // Nothing marked this step as one that may act, so a crash would run it again.
    if m.side_effect == Some(SideEffect::Read) && sc.class() != ActionClass::Navigate {
        return Err(failed(
            UserText("This should only read, but it would change something, so I stopped.".into()),
            "read step would write",
        ));
    }
    Ok(gate_for(
        &sc,
        fingerprint,
        card_id(run.id, i),
        Instant::now(),
    ))
}

/// Why a look at a step stopped it.
enum LookError {
    Skill(SkillError),
    NotNow(UserText),
}

impl From<LookError> for Stop {
    fn from(e: LookError) -> Self {
        match e {
            LookError::Skill(e) => e.into(),
            LookError::NotNow(why) => failed(why, "not ready"),
        }
    }
}

impl From<SkillError> for LookError {
    fn from(e: SkillError) -> Self {
        LookError::Skill(e)
    }
}

fn look(skill: &dyn Skill, args: &Args, ctx: &Ctx) -> Result<(Precheck, Preview), LookError> {
    let precheck = skill.check(args, ctx)?;
    if !precheck.ok {
        let why = precheck.warnings.first().cloned();
        return Err(LookError::NotNow(
            why.unwrap_or_else(|| UserText("I can't do that right now.".into())),
        ));
    }
    let preview = skill.preview(args, ctx)?;
    Ok((precheck, preview))
}

/// One id per step of a task, told apart from every other task's (`composite::MAX_STEPS`).
pub(super) fn card_id(task: TaskId, step: usize) -> CardId {
    CardId(task.0.wrapping_mul(256).wrapping_add(step as u32))
}

/// An earlier step's output, or the field of it a composite names, becomes text labelled with that
/// step, never the user's words.
fn resolve(
    args: &Args,
    fields: &BTreeMap<ArgName, String>,
    outputs: &[Option<String>],
) -> Result<Args, Stop> {
    let mut out = args.clone();
    for (name, arg) in &mut out.0 {
        if let ArgValue::Ref(line) = arg.value() {
            let line = *line;
            let text = outputs
                .get(line)
                .cloned()
                .flatten()
                .and_then(|t| match fields.get(name) {
                    Some(field) => output_field(&t, field),
                    None => Some(t),
                });
            let resolved =
                text.and_then(|t| Arg::new(ArgValue::Text(t), ArgProvenance::Ref { line }));
            *arg = resolved.ok_or_else(|| {
                failed(
                    UserText("An earlier step gave me nothing to use.".into()),
                    "no earlier output",
                )
            })?;
        }
    }
    Ok(out)
}
