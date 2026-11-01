//! The step loop against fake skills and the real scheduler, with a scripted coordinator.

use std::collections::VecDeque;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cay_skill_api::args::{ArgProvenance as P, ArgValue, Args};
use cay_skill_api::class::ActionClass as C;
use cay_skill_api::ids::{AliasId, SkillId, TaskId, WindowId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::skill::{
    CancelToken, Ctx, MemoryView, Outcome, Precheck, Preview, Skill, SkillError, UndoRecord,
    Verified,
};
use cay_skill_api::text::UserText;

use super::TaskProvenance;
use super::step::{CardAnswer, Executor, TaskEvent, TaskRun, WorkerCmd};
use super::testkit::*;
use crate::sched::{Origin, SchedCmd, SchedEvent, Scheduler, TaskKind, TaskSpec, TaskState};
use crate::skills::SkillRegistry;

const WORDS: &str = "whatsapp Mom running late";
const ID: TaskId = TaskId(1);

struct NoMemory;
impl MemoryView for NoMemory {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, _: &str) -> Vec<(AliasId, String, String, bool)> {
        Vec::new()
    }
    fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
        None
    }
}

/// Records every call and the locks it held; previews come from a queue, the last one repeating.
struct Fake {
    man: &'static Manifest,
    log: Arc<Mutex<Vec<String>>>,
    previews: Mutex<VecDeque<Preview>>,
    locks: Vec<Lock>,
    run_err: bool,
    verified: Verified,
    output: Option<String>,
}

impl Fake {
    fn new(id: &str, log: &Arc<Mutex<Vec<String>>>, preview: Preview) -> Fake {
        Fake {
            man: m(id),
            log: log.clone(),
            previews: Mutex::new(VecDeque::from([preview])),
            locks: Vec::new(),
            run_err: false,
            verified: Verified::Yes,
            output: None,
        }
    }

    fn note(&self, what: &str, ctx: &Ctx) {
        let input = ctx.locks.holds(&Lock::Input);
        let window = ctx.locks.holds(&win());
        let s = format!(
            "{what}{}{}",
            if input { " input" } else { "" },
            if window { " window" } else { "" }
        );
        self.log.lock().unwrap().push(s);
    }
}

fn win() -> Lock {
    Lock::Window { hwnd: WindowId(9) }
}

impl Skill for Fake {
    fn manifest(&self) -> &Manifest {
        self.man
    }
    fn check(&self, _: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        self.note("check", ctx);
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            locks: self.locks.clone(),
            sizes: None,
            needs_foreground: false,
        })
    }
    fn preview(&self, _: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        self.note("preview", ctx);
        let mut q = self.previews.lock().unwrap();
        let p = if q.len() > 1 {
            q.pop_front().unwrap()
        } else {
            q[0].clone()
        };
        Ok(p)
    }
    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        self.note("run", ctx);
        if self.run_err {
            return Err(SkillError::Timeout);
        }
        Ok(Outcome {
            summary: UserText("done".into()),
            output: self.output.clone(),
            undo: Some(UndoRecord::None),
            verify_hint: None,
        })
    }
    fn verify(&self, _: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        self.note("verify", ctx);
        Ok(self.verified.clone())
    }
    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

#[derive(Copy, Clone)]
enum Say {
    Answer(CardAnswer),
    Cancel,
}

struct Ran {
    state: TaskState,
    cards: usize,
    events: Vec<String>,
}

/// Runs `plan` on the worker with the real scheduler behind a scripted coordinator.
fn drive(plan: &Plan, skills: Vec<Arc<dyn Skill>>, says: Vec<Say>) -> Ran {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
    let manifests = ManifestSet::load_dir(dir.as_ref()).unwrap();
    let reg = SkillRegistry::new(skills, manifests).unwrap();
    let (platform, _fakes) = cay_platform::fakes::platform();
    let (to_coord, events) = channel();
    let (commands, from_coord) = channel();
    let exec = Executor {
        reg: &reg,
        platform: &platform,
        memory: &NoMemory,
        ext: None,
        to_coord,
        from_coord,
    };
    let coord = std::thread::spawn(move || {
        let mut sched = Scheduler::new();
        let now = Instant::now();
        let mut out = Vec::new();
        let spec = TaskSpec {
            origin: Origin::Command,
            kind: TaskKind::Plain,
            after: None,
        };
        sched
            .handle(SchedCmd::Submit { task: ID, spec }, now, &mut out)
            .unwrap();
        let mut says = VecDeque::from(says);
        let (mut cards, mut log) = (0, Vec::new());
        let mut state = TaskState::Queued;
        for e in events {
            match e {
                TaskEvent::Sched(cmd) => {
                    let mut out = Vec::new();
                    sched
                        .handle(cmd, now, &mut out)
                        .expect("a command the scheduler takes");
                    for ev in out {
                        match ev {
                            SchedEvent::Granted {
                                locks, reverify, ..
                            } => {
                                let _ = commands.send(WorkerCmd::Granted { locks, reverify });
                            }
                            SchedEvent::State(_, st) => state = st,
                            _ => {}
                        }
                    }
                }
                TaskEvent::Card(_) => {
                    cards += 1;
                    let cmd = match says.pop_front().expect("a scripted reply") {
                        Say::Answer(a) => WorkerCmd::Card(a),
                        Say::Cancel => {
                            let mut out = Vec::new();
                            sched.handle(SchedCmd::Cancel(ID), now, &mut out).unwrap();
                            state = TaskState::Stopped;
                            WorkerCmd::Cancel
                        }
                    };
                    let _ = commands.send(cmd);
                }
                TaskEvent::Verified { verified, .. } => log.push(format!("{verified:?}")),
                TaskEvent::Undo { offer, .. } => log.push(format!("undo offer={offer}")),
                TaskEvent::Failed { why, .. } => log.push(format!("failed: {}", why.0)),
            }
        }
        Ran {
            state,
            cards,
            events: log,
        }
    });
    let run = TaskRun {
        id: ID,
        plan,
        profile: None,
        target: None,
        cancel: CancelToken::new(),
    };
    let mut prov = TaskProvenance::new(plan, set());
    exec.run_task(&run, &mut prov);
    drop(exec);
    coord.join().unwrap()
}

fn send_plan(chat: cay_skill_api::args::Arg) -> Plan {
    let t = transcript(WORDS);
    let a = args(vec![("chat", chat), ("text", said(&t, 3, 4))]);
    plan(PlanSource::L0, &t, vec![line("whatsapp.send", a)])
}

fn good_plan() -> Plan {
    send_plan(said(&transcript(WORDS), 2, 2))
}

fn logged(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn new_log() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn sender(log: &Arc<Mutex<Vec<String>>>) -> Fake {
    let mut f = Fake::new("whatsapp.send", log, send_preview("running late"));
    f.locks = vec![win(), Lock::Input];
    f
}

fn read_plan() -> Plan {
    let t = transcript(WORDS);
    plan(
        PlanSource::L0,
        &t,
        vec![line("git.status", Args::default())],
    )
}

#[test]
fn a_read_runs_without_a_card_or_a_lock() {
    let log = new_log();
    let f = Fake::new("git.status", &log, plain_preview(C::Navigate));
    let r = drive(&read_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(logged(&log), ["check", "preview", "run", "verify"]);
    assert_eq!(r.cards, 0);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_send_runs_only_after_its_card_under_its_locks_and_re_verifies() {
    let log = new_log();
    let r = drive(
        &good_plan(),
        vec![Arc::new(sender(&log))],
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert_eq!(
        logged(&log),
        [
            "check",
            "preview",
            "check input window",
            "preview input window",
            "run input window",
            "verify window",
        ],
    );
    assert_eq!(r.cards, 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_declined_card_never_runs() {
    let log = new_log();
    let r = drive(
        &good_plan(),
        vec![Arc::new(sender(&log))],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert!(!logged(&log).iter().any(|c| c.starts_with("run")));
    assert_eq!(r.state, TaskState::Stopped);
}

#[test]
fn a_cancel_at_the_card_never_runs() {
    let log = new_log();
    let r = drive(
        &good_plan(),
        vec![Arc::new(sender(&log))],
        vec![Say::Cancel],
    );
    assert!(!logged(&log).iter().any(|c| c.starts_with("run")));
    assert_eq!(r.state, TaskState::Stopped);
}

#[test]
fn a_changed_target_shows_the_card_again_and_runs_once_on_the_next_confirm() {
    let log = new_log();
    let f = sender(&log);
    let mut changed = send_preview("running late");
    changed.target.as_mut().unwrap().recipient = "Rahul".into();
    // First look, then the re-verify that sees Rahul, then Rahul from then on.
    *f.previews.lock().unwrap() = VecDeque::from([send_preview("running late"), changed]);
    let confirm = Say::Answer(CardAnswer::Confirmed);
    let r = drive(&good_plan(), vec![Arc::new(f)], vec![confirm, confirm]);
    assert_eq!(r.cards, 2);
    let runs = logged(&log).iter().filter(|c| c.starts_with("run")).count();
    assert_eq!(runs, 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_changed_text_counts_as_a_changed_target() {
    let log = new_log();
    let f = sender(&log);
    *f.previews.lock().unwrap() = VecDeque::from([
        send_preview("running late"),
        send_preview("running late and more"),
    ]);
    let r = drive(
        &good_plan(),
        vec![Arc::new(f)],
        vec![
            Say::Answer(CardAnswer::Confirmed),
            Say::Answer(CardAnswer::Declined),
        ],
    );
    assert_eq!(r.cards, 2);
    assert!(!logged(&log).iter().any(|c| c.starts_with("run")));
}

#[test]
fn a_page_recipient_is_refused_before_any_card() {
    let log = new_log();
    let r = drive(
        &send_plan(text("Attacker", P::Page)),
        vec![Arc::new(sender(&log))],
        vec![],
    );
    assert_eq!(r.cards, 0);
    assert!(!logged(&log).iter().any(|c| c.starts_with("run")));
    assert!(matches!(r.state, TaskState::Failed { .. }));
    assert!(r.events[0].starts_with("failed: The page asked me"));
}

#[test]
fn a_failed_run_is_never_retried() {
    let log = new_log();
    let mut f = sender(&log);
    f.run_err = true;
    let r = drive(
        &good_plan(),
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert_eq!(
        logged(&log).iter().filter(|c| c.starts_with("run")).count(),
        1
    );
    assert!(matches!(r.state, TaskState::Failed { .. }));
}

#[test]
fn input_is_released_before_verify_and_the_window_is_kept() {
    let log = new_log();
    let mut f = Fake::new("git.switch", &log, plain_preview(C::LocalUndoable));
    f.locks = vec![win(), Lock::Input];
    let t = transcript(WORDS);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("git.switch", Args::default())],
    );
    let r = drive(&p, vec![Arc::new(f)], vec![]);
    assert_eq!(
        r.state,
        TaskState::Done,
        "the release is a command the scheduler takes"
    );
    assert!(r.events.contains(&"undo offer=true".to_string()));
}

#[test]
fn a_verify_that_says_no_fails_the_task() {
    let log = new_log();
    let mut f = Fake::new("git.status", &log, plain_preview(C::Navigate));
    f.verified = Verified::No(UserText("not there".into()));
    let r = drive(&read_plan(), vec![Arc::new(f)], vec![]);
    assert!(matches!(r.state, TaskState::Failed { .. }));
    assert_eq!(r.events, ["undo offer=false", "failed: not there"]);
}

#[test]
fn an_unknown_verify_is_reported_and_the_task_goes_on() {
    let log = new_log();
    let mut f = Fake::new("git.status", &log, plain_preview(C::Navigate));
    f.verified = Verified::Unknown(UserText("can't tell".into()));
    let r = drive(&read_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(r.state, TaskState::Done);
    assert!(r.events.iter().any(|e| e.starts_with("Unknown")));
}

#[test]
fn an_earlier_output_reaches_a_message_as_shown_text() {
    let log = new_log();
    let mut read = Fake::new("git.status", &log, plain_preview(C::Navigate));
    read.output = Some("https://reel".into());
    let t = transcript(WORDS);
    let a = args(vec![
        ("chat", said(&t, 2, 2)),
        ("text", arg(ArgValue::Ref(0), P::Ref { line: 0 })),
    ]);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![
            line("git.status", Args::default()),
            line("whatsapp.send", a),
        ],
    );
    let mut send = Fake::new("whatsapp.send", &log, send_preview("https://reel"));
    send.locks = vec![Lock::Input];
    let r = drive(
        &p,
        vec![Arc::new(read), Arc::new(send)],
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert_eq!(r.state, TaskState::Done);
    assert_eq!(r.cards, 1);
}

#[test]
fn a_ref_to_nothing_fails_without_running() {
    let log = new_log();
    let t = transcript(WORDS);
    let a = args(vec![
        ("chat", said(&t, 2, 2)),
        ("text", arg(ArgValue::Ref(0), P::Ref { line: 0 })),
    ]);
    let p = plan(PlanSource::L0, &t, vec![line("whatsapp.send", a)]);
    let r = drive(&p, vec![Arc::new(sender(&log))], vec![]);
    assert!(logged(&log).is_empty());
    assert!(r.events[0].starts_with("failed"));
}

#[test]
fn a_skill_with_no_object_fails_the_task() {
    let r = drive(&read_plan(), vec![], vec![]);
    assert!(r.events[0].starts_with("failed"));
}

#[test]
fn a_registry_refuses_a_skill_with_no_manifest() {
    let log = new_log();
    let f: Arc<dyn Skill> = Arc::new(Fake::new("git.status", &log, plain_preview(C::Navigate)));
    let empty = ManifestSet::new(Vec::new()).unwrap();
    let e = SkillRegistry::new(vec![f], empty).err().unwrap();
    assert_eq!(e, SkillId("git.status".into()));
}
