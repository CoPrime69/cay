//! The step loop against fake skills and the real scheduler, with a scripted coordinator.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use proptest::prelude::*;

use cay_skill_api::args::{ArgProvenance as P, ArgValue, Args};
use cay_skill_api::card::Fingerprint;
use cay_skill_api::class::ActionClass as C;
use cay_skill_api::ids::{AliasId, ElemId, ListVersion, ShortId, SkillId, TaskId, WindowId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::skill::{
    CancelToken, Ctx, Element, LookedAt, MemoryView, Outcome, Precheck, Preview, PreviewLine,
    Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use super::TaskProvenance;
use super::step::{CardAnswer, Executor, TaskEvent, TaskRun, WorkerCmd};
use super::testkit::*;
use crate::sched::{Origin, SchedCmd, SchedEvent, Scheduler, TaskKind, TaskSpec, TaskState};
use crate::skills::SkillRegistry;

const WORDS: &str = "whatsapp Mom running late";
const ID: TaskId = TaskId(1);

/// Holds only the user's own Instagram row, which `alias:me` names.
struct Memory;
impl MemoryView for Memory {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, _: &str) -> Vec<(AliasId, String, String, bool)> {
        vec![(AliasId(50), "me".into(), "My own".into(), false)]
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
    /// The chat header the page shows now; by default the one the preview names.
    header: Option<String>,
    /// The account and the app the page shows now; by default the ones the preview names.
    live_account: Option<String>,
    live_channel: Option<String>,
    compose_dirty: bool,
    /// `check` reports no live target.
    no_live: bool,
    /// `check` reports a live target that is not a chat.
    live_element: bool,
    /// What `check` asks for once it already holds a lock.
    later_locks: Option<Vec<Lock>>,
    cancels: Option<CancelToken>,
    /// The re-check waits for this, so a message sent after a grant is there before it looks.
    hold: Option<Arc<AtomicBool>>,
    /// The recipient of the last preview.
    world: Arc<Mutex<String>>,
    /// The element a `runtime` skill reports.
    looked_at: Option<LookedAt>,
    /// What the element has become by the time `check` looks again.
    swaps_to: Option<LookedAt>,
    swapped: AtomicBool,
    /// The text arguments `run` was given, as "name=value".
    ran_with: Arc<Mutex<Vec<String>>>,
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
            header: None,
            live_account: None,
            live_channel: None,
            compose_dirty: false,
            no_live: false,
            live_element: false,
            later_locks: None,
            cancels: None,
            hold: None,
            world: Arc::default(),
            looked_at: None,
            swaps_to: None,
            swapped: AtomicBool::new(false),
            ran_with: Arc::default(),
        }
    }

    fn live(&self, ctx: &Ctx) -> Option<Fingerprint> {
        let q = self.previews.lock().unwrap();
        let t = q[0].target.as_ref()?;
        if self.no_live {
            return None;
        }
        if self.live_element {
            return Some(Fingerprint::Element {
                id: ElemId(ShortId(1)),
                version: ListVersion(1),
                name_hash: [1; 32],
            });
        }
        let hash = |s: &str| ctx.platform.crypto.sha256(&mut s.as_bytes()).unwrap();
        Some(Fingerprint::Chat {
            channel: self.live_channel.as_ref().unwrap_or(&t.channel).clone(),
            recipient_hash: hash(self.header.as_ref().unwrap_or(&t.recipient)),
            account_hash: hash(self.live_account.as_ref().unwrap_or(&t.account)),
            compose_empty: !self.compose_dirty,
        })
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
        let holding = ctx.locks.holds(&win()) || ctx.locks.holds(&Lock::Input);
        if holding && let Some(h) = &self.hold {
            while !h.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
        }
        let locks = match &self.later_locks {
            Some(l) if holding => l.clone(),
            _ => self.locks.clone(),
        };
        let looks = logged(&self.log)
            .iter()
            .filter(|l| l.starts_with("check"))
            .count();
        if looks > 1 && self.swaps_to.is_some() {
            self.swapped.store(true, Ordering::Release);
        }
        let looked_at = if self.swapped.load(Ordering::Acquire) {
            self.swaps_to.clone()
        } else {
            self.looked_at.clone()
        };
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            locks,
            sizes: None,
            needs_foreground: false,
            target: self.live(ctx),
            looked_at,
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
        if let Some(t) = &p.target {
            t.recipient.clone_into(&mut self.world.lock().unwrap());
        }
        Ok(p)
    }
    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        self.note("run", ctx);
        for name in args.0.keys() {
            let value = args.text(name).unwrap_or("?");
            self.ran_with
                .lock()
                .unwrap()
                .push(format!("{name}={value}"));
        }
        if let Some(c) = &self.cancels {
            c.cancel();
        }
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
    /// The same answer again, right after the grant it led to: a double press or a repeated word.
    AgainAfterGrant(CardAnswer),
    /// The same answer twice at once, before any grant.
    Twice(CardAnswer),
    Cancel,
}

/// What the coordinator does right after a grant that follows a confirm.
#[derive(Copy, Clone)]
enum AfterGrant {
    Nothing,
    /// A lock is taken back during the re-read, as a park or a game does.
    TakeBack,
    Stop,
}

struct Opts {
    start: usize,
    cancel: CancelToken,
    after_grant: AfterGrant,
    /// Set once `after_grant` has been sent.
    sent: Arc<AtomicBool>,
    /// The first grant comes back without `input`, as when `input` is taken back in the same call.
    short_grant: bool,
    /// The first grant of `input` reaches the worker this much later.
    slow_input: Option<std::time::Duration>,
    /// Manifests other than the shipped ones.
    manifests_in: Option<std::path::PathBuf>,
    preview: bool,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            start: 0,
            cancel: CancelToken::new(),
            after_grant: AfterGrant::Nothing,
            sent: Arc::default(),
            short_grant: false,
            slow_input: None,
            manifests_in: None,
            preview: false,
        }
    }
}

struct Ran {
    state: TaskState,
    cards: usize,
    grants: usize,
    titles: Vec<String>,
    events: Vec<String>,
    /// Whether any saved row said the step may have acted.
    marked: bool,
    /// The saved row's mark each time a card was shown.
    marked_at_cards: Vec<bool>,
    /// The locks the scheduler held for the task while it verified.
    held_at_verify: Vec<Lock>,
    /// The locks the task already held each time it asked for some.
    held_when_asked: Vec<Vec<Lock>>,
}

/// Runs `plan` on the worker with the real scheduler behind a scripted coordinator.
fn drive(plan: &Plan, skills: Vec<Arc<dyn Skill>>, says: Vec<Say>) -> Ran {
    drive_with(plan, skills, says, Opts::default())
}

fn drive_with(plan: &Plan, skills: Vec<Arc<dyn Skill>>, says: Vec<Say>, o: Opts) -> Ran {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
    let load = || ManifestSet::load_dir(o.manifests_in.as_deref().unwrap_or(dir.as_ref())).unwrap();
    let reg = SkillRegistry::new(skills, load()).unwrap();
    let (platform, _fakes) = cay_platform::fakes::platform();
    let (to_coord, events) = channel();
    let (commands, from_coord) = channel();
    let preview = std::sync::atomic::AtomicBool::new(o.preview);
    let exec = Executor {
        reg: &reg,
        platform: &platform,
        memory: &Memory,
        ext: None,
        to_coord,
        from_coord,
        waited: Default::default(),
        added: Default::default(),
        preview: &preview,
    };
    let (after_grant, sent, mut short_grant) = (o.after_grant, o.sent.clone(), o.short_grant);
    let mut slow_input = o.slow_input;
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
        let (mut cards, mut grants, mut titles, mut log) = (0, 0, Vec::new(), Vec::new());
        let mut state = TaskState::Queued;
        let mut again: Option<WorkerCmd> = None;
        let mut confirmed = false;
        let (mut marked, mut marked_at_cards, mut held_at_verify) = (false, Vec::new(), Vec::new());
        let mut held_when_asked = Vec::new();
        for e in events {
            match e {
                TaskEvent::Sched(mut cmd) => {
                    if let SchedCmd::NeedLocks { task, locks } = &mut cmd {
                        held_when_asked.push(sched.held_by(*task));
                        if locks.contains(&Lock::Input) && std::mem::take(&mut short_grant) {
                            locks.retain(|l| *l != Lock::Input);
                        }
                    }
                    let mut out = Vec::new();
                    sched
                        .handle(cmd, now, &mut out)
                        .expect("a command the scheduler takes");
                    let mut granted = false;
                    for ev in out {
                        match ev {
                            SchedEvent::Granted {
                                locks, reverify, ..
                            } => {
                                grants += 1;
                                granted = true;
                                if locks.holds(&Lock::Input)
                                    && let Some(wait) = slow_input.take()
                                {
                                    std::thread::sleep(wait);
                                }
                                let _ = commands.send(WorkerCmd::Granted { locks, reverify });
                            }
                            SchedEvent::State(_, st) => state = st,
                            SchedEvent::Persist(row) => marked |= row.may_have_run,
                            _ => {}
                        }
                    }
                    if granted && let Some(c) = again.take() {
                        let _ = commands.send(c);
                    }
                    if granted && confirmed {
                        confirmed = false;
                        match after_grant {
                            AfterGrant::Nothing => {}
                            AfterGrant::Stop => {
                                let _ = commands.send(WorkerCmd::Cancel);
                            }
                            AfterGrant::TakeBack => {
                                let _ = commands.send(WorkerCmd::Revoked(vec![win()]));
                            }
                        }
                        sent.store(true, Ordering::Release);
                    }
                }
                TaskEvent::Card(c) => {
                    cards += 1;
                    marked_at_cards.push(sched.snapshot().iter().any(|s| s.may_have_run));
                    titles.push(c.title.0.clone());
                    let shown = c.armed_at;
                    let card = |answer| WorkerCmd::Card { shown, answer };
                    confirmed = true;
                    let say = says
                        .pop_front()
                        .unwrap_or(Say::Answer(CardAnswer::Declined));
                    let cmd = match say {
                        Say::Answer(a) => card(a),
                        Say::AgainAfterGrant(a) => {
                            again = Some(card(a));
                            card(a)
                        }
                        Say::Twice(a) => {
                            let _ = commands.send(card(a));
                            card(a)
                        }
                        Say::Cancel => {
                            let mut out = Vec::new();
                            sched.handle(SchedCmd::Cancel(ID), now, &mut out).unwrap();
                            state = TaskState::Stopped;
                            WorkerCmd::Cancel
                        }
                    };
                    let _ = commands.send(cmd);
                }
                TaskEvent::Verified { verified, .. } => {
                    held_at_verify = sched.held_by(ID);
                    log.push(format!("{verified:?}"));
                }
                TaskEvent::Timed { .. }
                | TaskEvent::Doing { .. }
                | TaskEvent::Went { .. }
                | TaskEvent::Told { .. }
                | TaskEvent::NotMine(_)
                | TaskEvent::Withdrawn(_)
                | TaskEvent::Commands { .. } => {}
                TaskEvent::Undo { offer, .. } => log.push(format!("undo offer={offer}")),
                TaskEvent::Failed { why, .. } => log.push(format!("failed: {}", why.0)),
                TaskEvent::Changed { why, .. } => log.push(format!("changed: {}", why.0)),
                TaskEvent::Would { title, asks, .. } => {
                    log.push(format!("would asks={asks}: {}", title.0))
                }
                TaskEvent::Asked { why, .. } => log.push(format!("asked: {}", why.0)),
            }
        }
        Ran {
            state,
            cards,
            grants,
            titles,
            events: log,
            marked,
            marked_at_cards,
            held_at_verify,
            held_when_asked,
        }
    });
    let run = TaskRun {
        id: ID,
        plan,
        profile: None,
        target: None,
        cancel: o.cancel.clone(),
        start: o.start,
    };
    let mut prov = TaskProvenance::new(plan, &load());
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
fn a_preview_runs_nothing_not_even_a_read() {
    let log = new_log();
    let f = Fake::new("git.status", &log, plain_preview(C::Navigate));
    let o = Opts {
        preview: true,
        ..Opts::default()
    };
    let r = drive_with(&read_plan(), vec![Arc::new(f)], vec![], o);
    assert_eq!(logged(&log), ["check", "preview"]);
    assert_eq!((r.state, r.grants), (TaskState::Done, 0));
    assert!(r.events[0].starts_with("would asks=false"));
}

#[test]
fn a_previewed_send_says_it_would_ask() {
    let log = new_log();
    let o = Opts {
        preview: true,
        ..Opts::default()
    };
    let r = drive_with(&good_plan(), vec![Arc::new(sender(&log))], vec![], o);
    assert_eq!(logged(&log), ["check", "preview"]);
    assert_eq!((r.cards, r.grants), (0, 0));
    assert!(r.events[0].starts_with("would asks=true"), "{:?}", r.events);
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
            "check window",
            "preview window",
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
    assert_eq!(
        r.marked_at_cards,
        [false, false],
        "a re-shown card has not acted"
    );
    assert_eq!(r.state, TaskState::Done);
    assert!(
        r.events
            .iter()
            .any(|e| e == "changed: The chat changed to Rahul.")
    );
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
    assert_eq!(r.held_at_verify, [win()]);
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

fn runs(log: &Arc<Mutex<Vec<String>>>) -> usize {
    logged(log).iter().filter(|c| c.starts_with("run")).count()
}

const YES_THEN_NO: [Say; 2] = [
    Say::Answer(CardAnswer::Confirmed),
    Say::Answer(CardAnswer::Declined),
];

fn rahul_next(f: &Fake) {
    let mut changed = send_preview("running late");
    changed.target.as_mut().unwrap().recipient = "Rahul".into();
    *f.previews.lock().unwrap() = VecDeque::from([send_preview("running late"), changed]);
}

#[test]
fn an_answer_to_the_old_card_never_confirms_the_changed_one() {
    let log = new_log();
    let f = sender(&log);
    rahul_next(&f);
    let r = drive(
        &good_plan(),
        vec![Arc::new(f)],
        vec![
            Say::AgainAfterGrant(CardAnswer::Confirmed),
            Say::Answer(CardAnswer::Declined),
        ],
    );
    assert_eq!(r.cards, 2);
    assert_eq!(runs(&log), 0, "the user never saw Rahul's card confirmed");
    assert_eq!(r.state, TaskState::Stopped);
}

#[test]
fn a_double_answer_neither_strands_the_task_nor_runs_twice() {
    let log = new_log();
    let r = drive(
        &good_plan(),
        vec![Arc::new(sender(&log))],
        vec![Say::Twice(CardAnswer::Confirmed)],
    );
    assert_eq!(runs(&log), 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_chat_open_on_someone_else_is_never_sent_to() {
    let log = new_log();
    let mut f = sender(&log);
    f.header = Some("Rahul".into());
    let r = drive(&good_plan(), vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2, "the card shows again");
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_chat_on_another_account_is_never_sent_to() {
    let log = new_log();
    let mut f = sender(&log);
    f.live_account = Some("work".into());
    let r = drive(&good_plan(), vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2, "the card shows again");
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_chat_in_another_app_is_never_sent_to() {
    let log = new_log();
    let mut f = sender(&log);
    f.live_channel = Some("Instagram".into());
    let r = drive(&good_plan(), vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2, "the card shows again");
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_compose_box_with_text_in_it_is_never_sent_into() {
    let log = new_log();
    let mut f = sender(&log);
    f.compose_dirty = true;
    let r = drive(&good_plan(), vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2);
    assert_eq!(runs(&log), 0);
    assert!(r.events.iter().any(|e| e.contains("message box")));
}

#[test]
fn a_send_that_reports_no_live_target_is_refused() {
    let log = new_log();
    let mut f = sender(&log);
    f.no_live = true;
    let r = drive(&good_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(r.cards, 0);
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_send_whose_live_target_is_not_a_chat_is_refused() {
    let log = new_log();
    let mut f = sender(&log);
    f.live_element = true;
    let r = drive(&good_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(r.cards, 0);
    assert_eq!(runs(&log), 0);
}

fn switch_plan() -> Plan {
    let t = transcript(WORDS);
    plan(
        PlanSource::L0,
        &t,
        vec![line("git.switch", Args::default())],
    )
}

#[test]
fn a_grant_short_of_a_lock_is_asked_for_again() {
    let log = new_log();
    let mut f = Fake::new("git.switch", &log, plain_preview(C::LocalUndoable));
    f.locks = vec![win(), Lock::Input];
    let o = Opts {
        short_grant: true,
        ..Opts::default()
    };
    let r = drive_with(&switch_plan(), vec![Arc::new(f)], vec![], o);
    assert_eq!(r.grants, 4, "its window, no input, its window again, input");
    assert_eq!(
        r.held_when_asked,
        [vec![], vec![win()], vec![], vec![win()]],
        "it holds nothing when it asks, except when it adds input"
    );
    assert!(logged(&log).contains(&"run input window".to_string()));
    assert_eq!(runs(&log), 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_step_that_changed_holds_no_lock_while_it_asks_again() {
    let log = new_log();
    let mut f = Fake::new("git.switch", &log, plain_preview(C::LocalUndoable));
    f.locks = vec![win(), Lock::Input];
    let mut bigger = plain_preview(C::LocalUndoable);
    bigger.lines = vec![PreviewLine::Path("C:/notes".into(), 43)];
    *f.previews.lock().unwrap() = VecDeque::from([plain_preview(C::LocalUndoable), bigger]);
    let r = drive(&switch_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(r.held_when_asked, [vec![], vec![], vec![win()]]);
    assert_eq!(runs(&log), 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn locks_that_changed_show_the_card_again() {
    let log = new_log();
    let mut f = sender(&log);
    f.later_locks = Some(vec![Lock::Window { hwnd: WindowId(8) }, Lock::Input]);
    let r = drive(&good_plan(), vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2);
    assert_eq!(runs(&log), 0);
}

fn after_grant(what: AfterGrant) -> (Arc<Mutex<Vec<String>>>, Ran) {
    let log = new_log();
    let sent = Arc::new(AtomicBool::new(false));
    let mut f = sender(&log);
    f.hold = Some(sent.clone());
    let o = Opts {
        after_grant: what,
        sent,
        ..Opts::default()
    };
    let says = vec![Say::Answer(CardAnswer::Confirmed)];
    let r = drive_with(&good_plan(), vec![Arc::new(f)], says, o);
    (log, r)
}

#[test]
fn a_lock_taken_back_during_the_re_read_is_asked_for_again() {
    let (log, r) = after_grant(AfterGrant::TakeBack);
    assert_eq!(r.grants, 3);
    assert_eq!(
        r.held_when_asked,
        [vec![], vec![win()]],
        "the window went back and came back, then input"
    );
    assert!(logged(&log).contains(&"run input window".to_string()));
    assert_eq!(runs(&log), 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn a_stop_after_the_grant_never_runs() {
    let (log, _) = after_grant(AfterGrant::Stop);
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_stop_during_a_line_runs_no_later_line() {
    let log = new_log();
    let cancel = CancelToken::new();
    let mut first = Fake::new("git.status", &log, plain_preview(C::Navigate));
    first.cancels = Some(cancel.clone());
    let second = Fake::new("py.find_venvs", &log, plain_preview(C::Navigate));
    let t = transcript(WORDS);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![
            line("git.status", Args::default()),
            line("py.find_venvs", Args::default()),
        ],
    );
    let o = Opts {
        cancel,
        ..Opts::default()
    };
    drive_with(&p, vec![Arc::new(first), Arc::new(second)], vec![], o);
    assert_eq!(runs(&log), 1);
}

fn two_lines(second: Args) -> Plan {
    let t = transcript(WORDS);
    plan(
        PlanSource::L0,
        &t,
        vec![
            line("git.fetch", Args::default()),
            line("git.status", second),
        ],
    )
}

#[test]
fn after_a_restart_an_earlier_line_never_runs_again() {
    let log = new_log();
    let mut done = Fake::new("git.fetch", &log, plain_preview(C::LocalUndoable));
    done.run_err = true;
    let next = Fake::new("git.status", &log, plain_preview(C::Navigate));
    let o = Opts {
        start: 1,
        ..Opts::default()
    };
    let p = two_lines(Args::default());
    let r = drive_with(&p, vec![Arc::new(done), Arc::new(next)], vec![], o);
    assert_eq!(runs(&log), 1);
    assert_eq!(r.state, TaskState::Done);
}

#[test]
fn after_a_restart_an_output_that_is_gone_fails_the_line() {
    let log = new_log();
    let next = Fake::new("git.status", &log, plain_preview(C::Navigate));
    let refd = args(vec![("dir", arg(ArgValue::Ref(0), P::Ref { line: 0 }))]);
    let o = Opts {
        start: 1,
        ..Opts::default()
    };
    let r = drive_with(&two_lines(refd), vec![Arc::new(next)], vec![], o);
    assert_eq!(runs(&log), 0);
    assert!(matches!(r.state, TaskState::Failed { .. }));
}

#[test]
fn a_local_write_that_became_a_delete_while_it_waited_gets_its_card() {
    let log = new_log();
    let mut f = Fake::new("git.switch", &log, plain_preview(C::LocalUndoable));
    f.locks = vec![win()];
    *f.previews.lock().unwrap() = VecDeque::from([
        plain_preview(C::LocalUndoable),
        plain_preview(C::Destructive),
    ]);
    let t = transcript(WORDS);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("git.switch", Args::default())],
    );
    let r = drive(
        &p,
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert_eq!(r.cards, 1);
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_read_that_would_do_more_is_stopped() {
    let log = new_log();
    let f = Fake::new("git.status", &log, plain_preview(C::Destructive));
    let r = drive(&read_plan(), vec![Arc::new(f)], vec![]);
    assert_eq!(r.cards, 0);
    assert_eq!(runs(&log), 0);
    assert!(matches!(r.state, TaskState::Failed { .. }));
}

#[test]
fn a_confirmed_step_is_marked_before_it_runs_and_offers_no_quick_undo() {
    let log = new_log();
    let r = drive(
        &good_plan(),
        vec![Arc::new(sender(&log))],
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert!(r.marked);
    assert!(r.events.contains(&"undo offer=false".to_string()));
}

#[test]
fn a_local_write_with_no_locks_is_still_marked_before_it_runs() {
    let log = new_log();
    let f = Fake::new("git.fetch", &log, plain_preview(C::LocalUndoable));
    let t = transcript(WORDS);
    let p = plan(PlanSource::L0, &t, vec![line("git.fetch", Args::default())]);
    let r = drive(&p, vec![Arc::new(f)], vec![]);
    assert_eq!(r.grants, 1);
    assert!(r.marked);
}

#[test]
fn a_read_is_never_marked() {
    let log = new_log();
    let mut f = Fake::new("git.status", &log, plain_preview(C::Navigate));
    f.locks = vec![win()];
    assert!(!drive(&read_plan(), vec![Arc::new(f)], vec![]).marked);
}

#[test]
fn a_class_that_rose_to_forbidden_on_confirm_never_runs() {
    let log = new_log();
    let mut f = Fake::new("fs.recycle", &log, plain_preview(C::Destructive));
    f.locks = vec![win()];
    *f.previews.lock().unwrap() =
        VecDeque::from([plain_preview(C::Destructive), plain_preview(C::Forbidden)]);
    let t = transcript(WORDS);
    let a = args(vec![("target", said(&t, 2, 2))]);
    let p = plan(PlanSource::L0, &t, vec![line("fs.recycle", a)]);
    let r = drive(
        &p,
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert_eq!(runs(&log), 0);
    assert!(matches!(r.state, TaskState::Failed { .. }));
}

#[test]
fn a_changed_recipient_shows_the_card_again_whatever_the_live_target_is() {
    // A click on a page's Send button has an element to re-check, not a chat.
    let log = new_log();
    let mut f = Fake::new("click", &log, send_preview("running late"));
    f.locks = vec![win(), Lock::Input];
    f.live_element = true;
    rahul_next(&f);
    let t = transcript(WORDS);
    let elem = arg(
        ArgValue::Elem(ElemId(ShortId(1)), ListVersion(1)),
        P::AppList {
            list: "elements".into(),
        },
    );
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("click", args(vec![("target", elem)]))],
    );
    let r = drive(&p, vec![Arc::new(f)], YES_THEN_NO.to_vec());
    assert_eq!(r.cards, 2);
    assert_eq!(runs(&log), 0);
}

#[test]
fn a_stop_during_a_line_shows_no_later_card() {
    let log = new_log();
    let cancel = CancelToken::new();
    let mut first = Fake::new("git.status", &log, plain_preview(C::Navigate));
    first.cancels = Some(cancel.clone());
    let t = transcript(WORDS);
    let a = args(vec![("chat", said(&t, 2, 2)), ("text", said(&t, 3, 4))]);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![
            line("git.status", Args::default()),
            line("whatsapp.send", a),
        ],
    );
    let o = Opts {
        cancel,
        ..Opts::default()
    };
    let r = drive_with(&p, vec![Arc::new(first), Arc::new(sender(&log))], vec![], o);
    assert_eq!(r.cards, 0);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Whatever the page does between looks and whatever arrives twice, a send runs at most once,
    /// and only to the recipient on the last card shown, each showing with its own "send it".
    #[test]
    fn a_send_goes_only_to_the_last_card_shown(
        names in proptest::collection::vec(prop_oneof![Just("Mom"), Just("Rahul")], 1..5),
        says in proptest::collection::vec(0u8..4, 0..6),
    ) {
        let log = new_log();
        let f = sender(&log);
        let world = f.world.clone();
        let previews = names.iter().map(|n| {
            let mut p = send_preview("running late");
            p.target.as_mut().unwrap().recipient = (*n).into();
            p
        });
        *f.previews.lock().unwrap() = previews.collect();
        let says: Vec<Say> = says.iter().map(|k| match k {
            0 => Say::Answer(CardAnswer::Confirmed),
            1 => Say::AgainAfterGrant(CardAnswer::Confirmed),
            2 => Say::Twice(CardAnswer::Confirmed),
            _ => Say::Answer(CardAnswer::Declined),
        }).collect();
        let fresh = says.iter().take_while(|s| !matches!(s, Say::Answer(CardAnswer::Declined))).count();
        let r = drive(&good_plan(), vec![Arc::new(f)], says);
        let ran = runs(&log);
        prop_assert!(ran <= 1);
        if ran == 1 {
            let last = r.titles.last().unwrap();
            let to = world.lock().unwrap().clone();
            prop_assert!(last.contains(&to), "{last} but ran to {to}");
            prop_assert!(r.cards <= fresh, "{} cards, {fresh} answers", r.cards);
        }
    }
}

// ---- composites ------------------------------------------------------------------------------

fn step_fake(
    id: &str,
    log: &Arc<Mutex<Vec<String>>>,
    preview: Preview,
    output: Option<&str>,
) -> Fake {
    let mut f = Fake::new(id, log, preview);
    f.output = output.map(String::from);
    f
}

const ZIP_WORDS: &str = "status of intern app then zip project A";

/// A plain line, so a composite's `$n` and the task's step numbers differ, then `project.clean_zip`.
fn zip_plan() -> Plan {
    let t = transcript(ZIP_WORDS);
    let status = line("git.status", args(vec![("dir", said(&t, 3, 4))]));
    let chain = line("project.clean_zip", args(vec![("project", said(&t, 7, 8))]));
    plan(PlanSource::L0, &t, vec![status, chain])
}

type Log = Arc<Mutex<Vec<String>>>;

fn zip_skills(log: &Log) -> (Vec<Arc<dyn Skill>>, Log) {
    let read = plain_preview(C::Navigate);
    let recycle = step_fake("fs.recycle", log, plain_preview(C::Destructive), None);
    let seen = recycle.ran_with.clone();
    let skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(step_fake("git.status", log, read.clone(), None)),
        Arc::new(step_fake(
            "fs.find_project",
            log,
            read.clone(),
            Some(r#"{"path":"C:/p"}"#),
        )),
        Arc::new(step_fake(
            "py.find_venvs",
            log,
            read,
            Some(r#"{"paths":["C:/p/.venv"]}"#),
        )),
        Arc::new(recycle),
        Arc::new(step_fake(
            "fs.zip",
            log,
            plain_preview(C::LocalUndoable),
            None,
        )),
    ];
    (skills, seen)
}

#[test]
fn a_composites_delete_waits_for_yes_and_takes_its_target_from_the_local_listing() {
    let log = Arc::default();
    let (skills, seen) = zip_skills(&log);
    let ran = drive(
        &zip_plan(),
        skills,
        vec![Say::Answer(CardAnswer::Confirmed)],
    );
    assert_eq!(ran.state, TaskState::Done, "{:?}", ran.events);
    assert_eq!(ran.cards, 1, "only the delete waits");
    assert_eq!(*seen.lock().unwrap(), ["target=C:/p/.venv"]);
    let runs = logged(&log).iter().filter(|l| l.starts_with("run")).count();
    assert_eq!(runs, 5);
}

#[test]
fn declining_a_composites_delete_stops_the_rest_of_the_chain() {
    let log = Arc::default();
    let (skills, _) = zip_skills(&log);
    let ran = drive(&zip_plan(), skills, vec![Say::Answer(CardAnswer::Declined)]);
    assert_eq!(ran.cards, 1);
    let runs = logged(&log).iter().filter(|l| l.starts_with("run")).count();
    assert_eq!(runs, 3, "the three reads, and no delete or zip");
}

#[test]
fn a_composites_several_venvs_stop_the_chain_before_the_delete() {
    let log = Arc::default();
    let read = plain_preview(C::Navigate);
    let skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(step_fake("git.status", &log, read.clone(), None)),
        Arc::new(step_fake(
            "fs.find_project",
            &log,
            read.clone(),
            Some(r#"{"path":"C:/p"}"#),
        )),
        Arc::new(step_fake(
            "py.find_venvs",
            &log,
            read,
            Some(r#"{"paths":["C:/p/a","C:/p/b"]}"#),
        )),
    ];
    let ran = drive(&zip_plan(), skills, Vec::new());
    assert!(matches!(ran.state, TaskState::Failed { .. }));
    assert_eq!(ran.cards, 0);
}

#[test]
fn a_composites_send_gets_its_own_send_card_with_a_chat_from_the_users_words() {
    let log = Arc::default();
    let words = "send Manan the latest reel from my dms";
    let t = transcript(words);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("reel_to_whatsapp", args(vec![("to", said(&t, 2, 2))]))],
    );
    let read = plain_preview(C::Navigate);
    let send = step_fake("whatsapp.send", &log, send_preview("https://reel/1"), None);
    let seen = send.ran_with.clone();
    let skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(step_fake("instagram.open_thread", &log, read.clone(), None)),
        Arc::new(step_fake(
            "instagram.latest_shared",
            &log,
            read,
            Some(r#"{"url":"https://reel/1"}"#),
        )),
        Arc::new(send),
    ];
    let ran = drive(&p, skills, vec![Say::Answer(CardAnswer::Confirmed)]);
    assert_eq!(ran.state, TaskState::Done, "{:?}", ran.events);
    assert_eq!(ran.cards, 1);
    assert_eq!(ran.titles[0], "WhatsApp \u{2192} Mom (college)");
    assert_eq!(*seen.lock().unwrap(), ["chat=Manan", "text=https://reel/1"]);
}

#[test]
fn a_composites_send_never_goes_out_of_a_card_that_does_not_show_its_text() {
    let log = Arc::default();
    let words = "send Manan the latest reel from my dms";
    let t = transcript(words);
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("reel_to_whatsapp", args(vec![("to", said(&t, 2, 2))]))],
    );
    let read = plain_preview(C::Navigate);
    let skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(step_fake("instagram.open_thread", &log, read.clone(), None)),
        Arc::new(step_fake(
            "instagram.latest_shared",
            &log,
            read,
            Some(r#"{"url":"https://other/2"}"#),
        )),
        Arc::new(step_fake(
            "whatsapp.send",
            &log,
            send_preview("https://reel/1"),
            None,
        )),
    ];
    let ran = drive(&p, skills, vec![Say::Answer(CardAnswer::Confirmed)]);
    assert_eq!(ran.cards, 0);
    assert!(matches!(ran.state, TaskState::Failed { .. }));
    assert!(!logged(&log).iter().any(|l| l == "run input"));
}

#[test]
fn a_restart_inside_a_composite_goes_on_from_the_saved_step_and_never_repeats_one() {
    let log = Arc::default();
    let (skills, _) = zip_skills(&log);
    let o = Opts {
        start: 4,
        ..Opts::default()
    };
    let ran = drive_with(&zip_plan(), skills, Vec::new(), o);
    // Step 4 is the zip, whose `$0.path` output went with the crash, so it fails without running.
    assert!(matches!(ran.state, TaskState::Failed { .. }));
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

// ---- runtime classes -------------------------------------------------------------------------

fn click_on(log: &Arc<Mutex<Vec<String>>>, name: &str, preview: Preview) -> Fake {
    let mut f = Fake::new("click", log, preview);
    f.locks = vec![Lock::Input];
    f.looked_at = Some(LookedAt {
        element: Element {
            id: ElemId(ShortId(1)),
            role: "button".into(),
            name: name.into(),
        },
        form: None,
    });
    f
}

fn click_plan() -> Plan {
    let t = transcript("click it");
    let target = cay_skill_api::args::Arg::new(
        ArgValue::Elem(ElemId(ShortId(1)), ListVersion(1)),
        P::AppList {
            list: "page".into(),
        },
    )
    .unwrap();
    plan(
        PlanSource::L0,
        &t,
        vec![line("click", args(vec![("target", target)]))],
    )
}

#[test]
fn a_send_click_waits_for_send_it_even_when_its_preview_says_unknown() {
    let log = Arc::default();
    let mut preview = send_preview("the full text");
    preview.class = C::Unknown;
    let f = click_on(&log, "Send", preview);
    let ran = drive(
        &click_plan(),
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert_eq!(ran.cards, 1);
    assert_eq!(
        ran.titles[0], "WhatsApp \u{2192} Mom (college)",
        "a send card names its target"
    );
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_send_click_that_cannot_show_its_text_never_runs() {
    let log = Arc::default();
    let f = click_on(&log, "Send", plain_preview(C::Unknown));
    let ran = drive(&click_plan(), vec![Arc::new(f)], Vec::new());
    assert_eq!(ran.cards, 0);
    assert!(matches!(ran.state, TaskState::Failed { .. }));
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_pay_click_is_handed_back_and_never_runs() {
    let log = Arc::default();
    let f = click_on(&log, "Pay now", plain_preview(C::Navigate));
    let ran = drive(&click_plan(), vec![Arc::new(f)], Vec::new());
    assert_eq!(ran.cards, 0);
    assert!(
        ran.events.iter().any(|e| e.contains("yours to finish")),
        "{:?}",
        ran.events
    );
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_click_with_no_element_read_stays_unknown_and_waits() {
    let log = Arc::default();
    let f = Fake::new("click", &log, plain_preview(C::Navigate));
    let ran = drive(
        &click_plan(),
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert_eq!(ran.cards, 1);
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_plain_link_click_just_runs() {
    let log = Arc::default();
    let mut f = click_on(&log, "Projects", plain_preview(C::Navigate));
    if let Some(l) = &mut f.looked_at {
        l.element.role = "link".into();
    }
    let ran = drive(&click_plan(), vec![Arc::new(f)], Vec::new());
    assert_eq!(ran.cards, 0);
    assert_eq!(ran.state, TaskState::Done, "{:?}", ran.events);
}

#[test]
fn no_two_steps_of_any_two_tasks_share_a_card_id() {
    let mut seen = std::collections::BTreeSet::new();
    for task in 1..4 {
        for step in 0..256 {
            let id = crate::exec::step::card_id(TaskId(task), step);
            assert!(seen.insert(id.0), "{task} {step}");
        }
    }
}

#[test]
fn a_page_that_relabels_a_link_after_the_look_is_read_again_before_the_click() {
    let log = Arc::default();
    let mut f = click_on(&log, "Projects", plain_preview(C::Navigate));
    if let Some(l) = &mut f.looked_at {
        l.element.role = "link".into();
    }
    let mut pay = f.looked_at.clone().unwrap();
    pay.element.name = "Pay now".into();
    f.swaps_to = Some(pay);
    let ran = drive(&click_plan(), vec![Arc::new(f)], Vec::new());
    assert_ne!(ran.state, TaskState::Done, "{:?}", ran.events);
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_confirmed_click_on_an_element_that_became_something_else_asks_again() {
    let log = Arc::default();
    let mut f = click_on(&log, "Continue", plain_preview(C::Navigate));
    let mut other = f.looked_at.clone().unwrap();
    other.element.name = "Delete everything".into();
    f.swaps_to = Some(other);
    let ran = drive(
        &click_plan(),
        vec![Arc::new(f)],
        vec![
            Say::Answer(CardAnswer::Confirmed),
            Say::Answer(CardAnswer::Declined),
        ],
    );
    assert_eq!(ran.cards, 2);
    assert!(!logged(&log).iter().any(|l| l.starts_with("run")));
}

#[test]
fn a_classified_element_raises_a_manifest_class_and_never_lowers_it() {
    let log = Arc::default();
    // A declared local write on a "Delete" element gets the delete's card...
    let mut f = Fake::new("fs.zip", &log, plain_preview(C::LocalUndoable));
    f.looked_at = click_on(&log, "Delete", plain_preview(C::Navigate)).looked_at;
    let t = transcript("zip notes");
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("fs.zip", args(vec![("dir", said(&t, 2, 2))]))],
    );
    let ran = drive(
        &p,
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert_eq!(ran.cards, 1);
    // ...and a declared delete on a harmless link keeps it.
    let log = Arc::default();
    let mut f = Fake::new("fs.recycle", &log, plain_preview(C::Destructive));
    let mut seen = click_on(&log, "Projects", plain_preview(C::Navigate))
        .looked_at
        .unwrap();
    seen.element.role = "link".into();
    f.looked_at = Some(seen);
    let t = transcript("delete notes");
    let p = plan(
        PlanSource::L0,
        &t,
        vec![line("fs.recycle", args(vec![("target", said(&t, 2, 2))]))],
    );
    let ran = drive(
        &p,
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
    );
    assert_eq!(ran.cards, 1);
}

#[test]
fn a_chains_alias_constant_counts_as_named_when_its_send_is_gated() {
    let dir = std::env::temp_dir().join(format!("cay-chain-me-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../skills/whatsapp.send.toml"
    );
    std::fs::copy(src, dir.join("whatsapp.send.toml")).unwrap();
    let chain = "id = \"c.me\"\nshort = \"A\"\nsummary = \"Test\"\nexamples = [\"x\"]\n\
                 route = \"composite\"\nforeground = [\"whatsapp.send\"]\n\
                 [[steps]]\nskill = \"whatsapp.send\"\n\
                 args = { chat = \"alias:me\", text = \"hello\" }\n";
    std::fs::write(dir.join("c.me.toml"), chain).unwrap();
    let log = Arc::default();
    let f = Fake::new("whatsapp.send", &log, send_preview("hello"));
    let t = transcript("say hello");
    let p = plan(PlanSource::L0, &t, vec![line("c.me", Args::default())]);
    let o = Opts {
        manifests_in: Some(dir.clone()),
        ..Opts::default()
    };
    let ran = drive_with(
        &p,
        vec![Arc::new(f)],
        vec![Say::Answer(CardAnswer::Declined)],
        o,
    );
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(ran.cards, 1, "{:?}", ran.events);
}

#[test]
fn a_chain_that_cannot_be_expanded_fails_the_task_before_anything_runs() {
    let log = Arc::default();
    let t = transcript("launch 007 with wifi off");
    let wifi = cay_skill_api::args::Arg::new(
        ArgValue::Flag("wifi".into()),
        P::Transcript(t.span(4, 5).unwrap()),
    )
    .unwrap();
    let a = args(vec![("game", said(&t, 2, 2)), ("wifi", wifi)]);
    let p = plan(PlanSource::L0, &t, vec![line("game.launch", a)]);
    let find = Fake::new("steam.find_game", &log, plain_preview(C::Navigate));
    let ran = drive(&p, vec![Arc::new(find)], Vec::new());
    assert!(matches!(ran.state, TaskState::Failed { .. }));
    assert!(logged(&log).is_empty());
}

#[test]
fn a_re_read_never_holds_input_and_run_does() {
    let log = new_log();
    let says = vec![Say::Answer(CardAnswer::Confirmed)];
    let r = drive(&good_plan(), vec![Arc::new(sender(&log))], says);
    assert_eq!(r.state, TaskState::Done);
    let log = logged(&log);
    let reads: Vec<&String> = log
        .iter()
        .filter(|l| l.starts_with("check") || l.starts_with("preview"))
        .collect();
    assert!(reads.iter().all(|l| !l.contains("input")), "{log:?}");
    assert!(reads.iter().any(|l| l.contains("window")), "{log:?}");
    assert!(log.contains(&"run input window".to_string()), "{log:?}");
    assert_eq!(
        r.held_when_asked.last().unwrap(),
        &vec![win()],
        "only input is ever asked for while something else is held"
    );
}

/// It may run while the user types, so it has nothing to press with.
#[test]
fn a_step_that_only_opens_runs_without_input_and_still_waits_its_turn_for_it() {
    let log = new_log();
    let mut f = Fake::new("app.launch", &log, plain_preview(C::Navigate));
    f.locks = vec![Lock::Input];
    let t = transcript("open notepad");
    let app = args(vec![("app", said(&t, 1, 1))]);
    let p = plan(PlanSource::L0, &t, vec![line("app.launch", app)]);
    let r = drive(&p, vec![Arc::new(f)], Vec::new());
    assert_eq!(r.state, TaskState::Done, "{:?}", r.events);
    assert!(r.grants > 0);
    let log = logged(&log);
    assert!(log.contains(&"run".to_string()), "{log:?}");
}

#[test]
fn a_long_wait_for_input_reads_the_world_again_before_run() {
    let run_it = |slow_input| {
        let log = new_log();
        let f = sender(&log);
        let opts = Opts {
            slow_input,
            ..Opts::default()
        };
        let says = vec![Say::Answer(CardAnswer::Confirmed)];
        drive_with(&good_plan(), vec![Arc::new(f)], says, opts);
        logged(&log)
            .iter()
            .filter(|l| l.starts_with("check"))
            .count()
    };
    assert!(
        run_it(None) >= 2,
        "the first look, and the one under the locks"
    );
    let slow = run_it(Some(std::time::Duration::from_millis(250)));
    assert!(slow >= 3, "the read before the wait is out of date: {slow}");
}
