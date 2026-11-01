//! The step loop, on the task's worker thread: check, preview, gate, locks, run, verify. It talks to
//! the coordinator only through channels, so it reaches the scheduler through its commands.

use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use cay_platform::Platform;
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::card::{Card, Fingerprint};
use cay_skill_api::ids::{CardId, ProfileId, TaskId, WindowId};
use cay_skill_api::lock::{HeldLocks, Lock};
use cay_skill_api::manifest::{Manifest, SideEffect};
use cay_skill_api::plan::{Plan, PlanLine};
use cay_skill_api::skill::{
    CancelToken, Ctx, ExtensionApi, MemoryView, Precheck, Preview, PreviewLine, Skill, SkillError,
    UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use super::gate::{Gate, gate_for};
use super::{StepContext, StepPlan, TaskProvenance};
use crate::sched::SchedCmd;
use crate::skills::SkillRegistry;

/// How long `verify` has after `run`.
const VERIFY_LIMIT: Duration = Duration::from_secs(2);

/// What the worker tells the coordinator, in order.
#[derive(Debug)]
pub enum TaskEvent {
    /// Pass this to the scheduler.
    Sched(SchedCmd),
    /// Show this card. After a re-verify mismatch it is the same card, with the new target.
    Card(Box<Card>),
    Verified {
        task: TaskId,
        line: usize,
        verified: Verified,
    },
    /// What the step left to undo. `offer`: show Undo for 30 s.
    Undo {
        task: TaskId,
        line: usize,
        undo: UndoRecord,
        offer: bool,
    },
    /// The line to show for a step that was dropped, handed back or failed.
    Failed {
        task: TaskId,
        line: usize,
        why: UserText,
    },
}

/// What the coordinator tells the worker.
#[derive(Debug)]
pub enum WorkerCmd {
    Granted {
        locks: HeldLocks,
        reverify: bool,
    },
    /// The result of `on_reply` for this task's card.
    Card(CardAnswer),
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
}

pub struct Executor<'a> {
    pub reg: &'a SkillRegistry,
    pub platform: &'a Platform,
    pub memory: &'a dyn MemoryView,
    pub ext: Option<&'a dyn ExtensionApi>,
    pub to_coord: Sender<TaskEvent>,
    pub from_coord: Receiver<WorkerCmd>,
}

/// Why a task stopped early.
enum Stop {
    /// The coordinator stopped it, or the user declined; the scheduler already knows or is told.
    Quiet,
    Failed(UserText),
}

impl From<SkillError> for Stop {
    fn from(e: SkillError) -> Stop {
        match e {
            SkillError::Cancelled => Stop::Quiet,
            SkillError::Precondition(u) | SkillError::Verify(u) => Stop::Failed(u),
            SkillError::Timeout => {
                Stop::Failed(UserText("That took too long, so I stopped.".into()))
            }
            SkillError::Platform(_) | SkillError::Extension(_) | SkillError::Api { .. } => {
                Stop::Failed(UserText("That didn't work, so I stopped.".into()))
            }
        }
    }
}

impl Executor<'_> {
    /// Runs the task's lines in order and ends the task. Every line runs at most once: nothing here
    /// retries, and a failed line ends the task.
    pub fn run_task(&self, run: &TaskRun, prov: &mut TaskProvenance) {
        let mut outputs = Vec::new();
        for (i, line) in run.plan.lines.iter().enumerate() {
            match self.run_line(run, prov, i, line, &outputs) {
                Ok(output) => outputs.push(output),
                Err(Stop::Quiet) => return,
                Err(Stop::Failed(why)) => {
                    self.send(TaskEvent::Failed {
                        task: run.id,
                        line: i,
                        why,
                    });
                    self.send(TaskEvent::Sched(SchedCmd::TaskFailed { task: run.id }));
                    return;
                }
            }
        }
        self.send(TaskEvent::Sched(SchedCmd::TaskDone { task: run.id }));
    }

    fn run_line(
        &self,
        run: &TaskRun,
        prov: &mut TaskProvenance,
        i: usize,
        line: &PlanLine,
        outputs: &[Option<String>],
    ) -> Result<Option<String>, Stop> {
        let missing = || Stop::Failed(UserText("I can't do that yet.".into()));
        let m = self
            .reg
            .manifests()
            .get(&line.skill.0)
            .ok_or_else(missing)?;
        let skill = self.reg.get(&line.skill).ok_or_else(missing)?;
        let args = resolve(&line.args, outputs)?;
        let timeout = Duration::from_millis(u64::from(m.timeout_ms));
        self.send(TaskEvent::Sched(SchedCmd::StepStarted {
            task: run.id,
            timeout,
            side_effect: m.side_effect != Some(SideEffect::Read),
        }));

        let Decided {
            locks,
            precheck,
            offer_undo,
        } = self.decide(run, prov, i, m, &**skill, &args, timeout)?;

        let ctx = self.ctx(run, &locks, Instant::now() + timeout);
        // At most one call for this line: no path comes back here.
        let outcome = skill.run(&args, &ctx)?;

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
        let verified = skill.verify(&outcome, &ctx)?;
        if let Verified::No(why) = &verified {
            return Err(Stop::Failed(why.clone()));
        }
        self.send(TaskEvent::Verified {
            task: run.id,
            line: i,
            verified,
        });
        self.send(TaskEvent::Sched(SchedCmd::StepEnded { task: run.id }));
        prov.record_output(i, m);
        Ok(outcome.output)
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
        loop {
            let (precheck, preview) =
                look(skill, args, &self.ctx(run, &none, Instant::now() + timeout))?;
            let step = StepPlan::new(m, args.clone(), None, false);
            let sc = StepContext {
                task: run.id,
                prov,
                step: &step,
                manifest: m,
                preview: &preview,
            };
            let fingerprint = self.fingerprint(&preview);
            let id = CardId(run.id.0.wrapping_mul(16).wrapping_add(i as u32));
            match gate_for(&sc, fingerprint.clone(), id, Instant::now()) {
                Gate::Refuse(why) | Gate::HandBack(why) => return Err(Stop::Failed(why)),
                Gate::Run { offer_undo } => {
                    let needs_ask =
                        !precheck.locks.is_empty() || m.side_effect != Some(SideEffect::Read);
                    let locks = if needs_ask {
                        self.send(TaskEvent::Sched(SchedCmd::NeedLocks {
                            task: run.id,
                            locks: precheck.locks.clone(),
                        }));
                        self.wait_granted()?
                    } else {
                        HeldLocks::none()
                    };
                    return Ok(Decided {
                        locks,
                        precheck,
                        offer_undo,
                    });
                }
                Gate::Card(card) => {
                    let cmd = if shown_before {
                        SchedCmd::CardMismatch { task: run.id }
                    } else {
                        SchedCmd::CardWait {
                            task: run.id,
                            card: id,
                        }
                    };
                    self.send(TaskEvent::Sched(cmd));
                    self.send(TaskEvent::Card(card));
                    shown_before = true;
                    if self.wait_card()? == CardAnswer::Declined {
                        self.send(TaskEvent::Sched(SchedCmd::CardDeclined { task: run.id }));
                        return Err(Stop::Quiet);
                    }
                    self.send(TaskEvent::Sched(SchedCmd::CardConfirmed {
                        task: run.id,
                        locks: precheck.locks.clone(),
                    }));
                    let locks = self.wait_granted()?;
                    // Every confirm re-checks the target, under the locks, before acting.
                    let ctx = self.ctx(run, &locks, Instant::now() + timeout);
                    let (again, after) = look(skill, args, &ctx)?;
                    let same = self.fingerprint(&after) == fingerprint
                        && after.full_text == preview.full_text
                        && after.class == preview.class;
                    if same {
                        return Ok(Decided {
                            locks,
                            precheck: again,
                            offer_undo: false,
                        });
                    }
                }
            }
        }
    }

    fn ctx<'b>(&'b self, run: &TaskRun, locks: &'b HeldLocks, deadline: Instant) -> Ctx<'b> {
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
        }
    }

    /// A channel gone means the coordinator went first; there is nobody left to tell.
    fn send(&self, e: TaskEvent) {
        let _ = self.to_coord.send(e);
    }

    fn wait_granted(&self) -> Result<HeldLocks, Stop> {
        match self.from_coord.recv() {
            Ok(WorkerCmd::Granted { locks, .. }) => Ok(locks),
            Ok(WorkerCmd::Card(_)) | Ok(WorkerCmd::Cancel) | Err(_) => Err(Stop::Quiet),
        }
    }

    fn wait_card(&self) -> Result<CardAnswer, Stop> {
        match self.from_coord.recv() {
            Ok(WorkerCmd::Card(a)) => Ok(a),
            Ok(WorkerCmd::Granted { .. }) | Ok(WorkerCmd::Cancel) | Err(_) => Err(Stop::Quiet),
        }
    }

    /// What re-verify compares: the send's target, else the paths and sizes, else everything the
    /// preview shows. Hashes keep names out of the saved card. `None` if hashing fails, which the
    /// gate refuses.
    fn fingerprint(&self, p: &Preview) -> Fingerprint {
        let hash = |s: &str| self.platform.crypto.sha256(&mut s.as_bytes()).ok();
        if let Some(t) = &p.target {
            return match (hash(&t.recipient), hash(&t.account)) {
                (Some(recipient_hash), Some(account_hash)) => Fingerprint::Chat {
                    channel: t.channel.clone(),
                    recipient_hash,
                    account_hash,
                    compose_empty: true,
                },
                _ => Fingerprint::None,
            };
        }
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

fn look(skill: &dyn Skill, args: &Args, ctx: &Ctx) -> Result<(Precheck, Preview), Stop> {
    let precheck = skill.check(args, ctx)?;
    if !precheck.ok {
        let why = precheck.warnings.first().cloned();
        return Err(Stop::Failed(
            why.unwrap_or_else(|| UserText("I can't do that right now.".into())),
        ));
    }
    let preview = skill.preview(args, ctx)?;
    Ok((precheck, preview))
}

/// An earlier line's output becomes text labelled with that line, never the user's words.
fn resolve(args: &Args, outputs: &[Option<String>]) -> Result<Args, Stop> {
    let mut out = args.clone();
    for arg in out.0.values_mut() {
        if let ArgValue::Ref(line) = arg.value() {
            let line = *line;
            let text = outputs.get(line).cloned().flatten();
            let resolved =
                text.and_then(|t| Arg::new(ArgValue::Text(t), ArgProvenance::Ref { line }));
            *arg = resolved.ok_or_else(|| {
                Stop::Failed(UserText("An earlier step gave me nothing to use.".into()))
            })?;
        }
    }
    Ok(out)
}
