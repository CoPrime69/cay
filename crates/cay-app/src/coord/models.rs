//! The model thread: owns the lifecycle `Driver`, the GPU queue and each stream's HTTP thread, so a
//! launch, a VRAM reading or a slow child never holds up the coordinator (docs/architecture.md,
//! "Coordinator"). It talks to the coordinator through two channels and waits only in `select!`, with a
//! timer only while the queue has a deadline or the machine wants its tick, so Dormant has no wakeups.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{PipeReader, PipeWriter};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, thread};

use cay_core::gpu::{
    self, Action, CallKind, GpuOutcome, GpuQueue, GpuRequest, PARTIAL_CADENCE, ReqId,
};
use cay_core::grammar::{LocalNow, Mode, Request, build};
use cay_core::llm::{CancelToken, ChatRequest, ChildClient, Completion, StopReason};
use cay_core::model::{
    Child, Command, Component, Driver, Event, Lifecycle, Line, Machine, ModelCfg, Placement,
    WakeReason,
};
use cay_core::prompt;
use cay_core::router::l2::{self, Attempt, Verdict};
use cay_core::screen::quick::taught;
use cay_core::skills::SkillRegistry;
use cay_core::speech::names::english_words;
use cay_core::speech::proto::{self, Engine, Frame, Hello, Text, Threads, Xlit};
use cay_core::speech::{Spoken, has_devanagari, is_stuck, trim_window, wav, without_quiet};
use cay_platform::{Crypto, LaunchSpec, PipeHandle, Platform, Secrets};
use cay_skill_api::lock::HeldLocks;
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::text::{Transcript, UserText};
use cay_skill_api::trail;
use crossbeam_channel::{Receiver, Sender, after, never, select, unbounded};

use crate::cloud::{Cloud, Refused};
use crate::install::{Build, Installed, Layout, Manifest, Verified};
use crate::keys::{self, Provider};

/// How long a route may take once its stream starts, on the GPU and on the CPU (est.).
const ROUTE_ON_GPU: Duration = Duration::from_secs(5);
const ROUTE_ON_CPU: Duration = Duration::from_secs(30);
/// How long the CPU may take to read the prefix, the first time only: 37 s on the test laptop.
const PREFIX_ON_CPU: Duration = Duration::from_secs(300);
/// How long the server may take to write or read a saved prefix of about 140 MB (est.).
const SAVED_LIMIT: Duration = Duration::from_secs(30);
/// How long one window of up to 30 s may take to decode, on the GPU and on the CPU (est.).
const HEAR_ON_GPU: Duration = Duration::from_secs(10);
const HEAR_ON_CPU: Duration = Duration::from_secs(60);
/// How long the speech worker may take to romanise one transcript: about 45 ms a word, measured, and it may still be loading.
const XLIT_LIMIT: Duration = Duration::from_secs(10);
/// How long a child may take to answer its first health check (est.).
const LOAD_LIMIT: Duration = Duration::from_secs(120);
/// The same on the GPU, which takes seconds: a driver that hangs must not hold a command for minutes. A slow
/// disk reads the largest model in less (est.).
const LOAD_ON_GPU: Duration = Duration::from_secs(45);
const HEALTH_EVERY: Duration = Duration::from_millis(100);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
/// Health checks before a child that lost a connection or missed a deadline counts as hung.
const PROBES: usize = 3;
const TICK: Duration = Duration::from_secs(1);
/// What the fine-tune trained on, byte for byte: every skill, whichever `cay.exe` can run yet. A line for
/// one it can't is not read, and the grammar's retry then chooses among those it can.
const TRAINED_PREFIX: &str = include_str!("../../../../evals/router/prefix.txt");

/// What a command needs from the model path, and where its files are.
pub struct ModelSetup {
    pub layout: Layout,
    pub manifest: Manifest,
    pub cfg: ModelCfg,
    /// `cay.exe`'s own pid, which the RAM cap counts.
    pub own_pid: u32,
    /// The speech worker's program, beside `cay.exe`.
    pub stt_exe: PathBuf,
    pub cloud: Cloud,
}

/// One command the rules missed.
pub struct RouteAsk {
    pub id: u64,
    pub transcript: Transcript,
    /// The scheduler's grant for a request with no step behind it.
    pub locks: Arc<HeldLocks>,
}

/// Where a press was when its audio was sent to be decoded.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Still speaking. Nobody waits for it: it is dropped if Srota isn't loaded or runs on the CPU, where
    /// it would hold up the decode that counts, and a failure is never said.
    SoFar,
    /// In a pause, before the speaker is known to have finished. On the CPU it waits for
    /// [`ToModels::Wanted`], since a decode nobody wants would hold up the one after it.
    Paused,
    Finished,
}

/// One press's audio, to decode and romanise. Only in memory, and never in a log.
pub struct SpeechAsk {
    pub id: u64,
    pub samples: Vec<i16>,
    pub spoken: Spoken,
    pub stage: Stage,
    /// The user turned cloud speech on: OpenAI hears it, and Srota only if OpenAI can't.
    pub cloud: bool,
}

pub enum ToModels {
    /// The hotkey went down: warm up now, so the command that follows finds the models ready.
    Press,
    Route(RouteAsk),
    Hear(SpeechAsk),
    /// The speaker had finished, so this early decode is the one to use.
    Wanted(u64),
    /// The user took the command back, or the words before it became one.
    Cancel(u64),
    StopAll,
    Cards {
        pending: bool,
    },
    /// A game came to the front, or ended.
    Game {
        pid: u32,
        on: bool,
    },
    Quit,
}

/// How a route ended.
#[derive(Debug, PartialEq)]
pub enum Routed {
    Plan(Plan),
    /// The model says no skill fits.
    NoSkill,
    /// No line that parses, even under the grammar. Nothing runs.
    NotUnderstood,
    TooSlow,
    /// No router is installed or none could start.
    Unavailable,
    Cancelled,
}

/// How a decode ended.
#[derive(Debug, PartialEq)]
pub enum Decoded {
    /// In Latin letters; empty when nothing was said.
    Text(UserText),
    /// Srota is not on this PC.
    NotInstalled,
    TooSlow,
    Unavailable,
    Cancelled,
}

#[derive(Debug, PartialEq)]
pub enum FromModels {
    Routed {
        id: u64,
        result: Routed,
    },
    Heard {
        id: u64,
        result: Decoded,
    },
    /// OpenAI gave no words, so Srota has the audio.
    Refused(Refused),
    /// A status line for the island.
    Show(Line),
    /// The lifecycle moved; nothing in the coordinator depends on it, the tests do.
    State(Lifecycle),
}

/// The coordinator's end of the model thread.
pub struct Link {
    pub tx: Sender<ToModels>,
    pub rx: Receiver<FromModels>,
    pub thread: thread::JoinHandle<()>,
}

/// Starts the model thread. `None` only if the OS refuses a thread: rule commands still work.
pub fn start(
    setup: ModelSetup,
    platform: Arc<Platform>,
    reg: Arc<SkillRegistry>,
    grant: Arc<HeldLocks>,
) -> Option<Link> {
    let (tx, asks) = unbounded();
    let (to_coord, rx) = unbounded();
    let thread = thread::Builder::new()
        .name("models".into())
        .spawn(move || run(setup, &platform, reg, grant, asks, to_coord))
        .ok()?;
    Some(Link { tx, rx, thread })
}

fn run(
    setup: ModelSetup,
    platform: &Platform,
    reg: Arc<SkillRegistry>,
    grant: Arc<HeldLocks>,
    asks: Receiver<ToModels>,
    to_coord: Sender<FromModels>,
) {
    // The router was never taught layouts either; Cay's own parser reads those lines.
    let known = reg.manifests().iter();
    let known = known.filter(|m| *m.id.0 != *cay_skills::windows::ARRANGE);
    let known = ManifestSet::new(known.cloned().collect()).expect("fewer manifests still agree");
    let taught = taught(&known).expect("fewer manifests still agree");
    let installed = Rc::new(RefCell::new(Installed::scan(
        &setup.layout,
        &setup.manifest,
    )));
    let router_merged = Rc::new(Cell::new(false));
    let stt_pipes = Rc::new(RefCell::new(None));
    let line = {
        let installed = installed.clone();
        let router_merged = router_merged.clone();
        let (layout, manifest) = (setup.layout.clone(), setup.manifest.clone());
        let seen = RefCell::new(Verified::default());
        let (stt_pipes, stt_exe) = (stt_pipes.clone(), setup.stt_exe);
        // An empty line counts as a failed load: never a default in its place, and never a file that
        // failed its hash. The file a router starts on decides the prefix it reads later.
        move |spec: &cay_core::model::ChildSpec| -> LaunchSpec {
            if spec.kind == Child::Stt {
                let line = Installed::stt_line(
                    &layout,
                    &manifest,
                    &*platform.crypto,
                    &mut seen.borrow_mut(),
                    &stt_exe,
                );
                return line
                    .zip(WorkerPipes::new().ok())
                    .map(|(mut line, pipes)| {
                        line.stdin = Some(pipe_handle(&pipes.child_in));
                        line.stdout = Some(pipe_handle(&pipes.child_out));
                        *stt_pipes.borrow_mut() = Some(pipes);
                        line
                    })
                    .unwrap_or_default();
            }
            let installed = installed.borrow();
            if spec.kind == Child::Router {
                router_merged.set(installed.merged);
            }
            installed
                .verified_line(
                    spec,
                    &layout,
                    &manifest,
                    &*platform.crypto,
                    &mut seen.borrow_mut(),
                )
                .unwrap_or_default()
        }
    };
    let now = Instant::now();
    let machine = Machine::new(setup.cfg, installed.borrow().components(), now);
    let (inner_tx, inner) = unbounded();
    let mut h = Host {
        driver: Driver::new(machine, platform, setup.own_pid, line),
        queue: GpuQueue::new(PARTIAL_CADENCE),
        installed,
        router_merged,
        stt_pipes,
        stt: None,
        cloud: setup.cloud,
        secrets: &*platform.secrets,
        crypto: &*platform.crypto,
        clouds: HashMap::new(),
        hears_waiting: VecDeque::new(),
        hears: HashMap::new(),
        parts: BTreeSet::new(),
        xlits: HashMap::new(),
        layout: setup.layout,
        manifest: setup.manifest,
        plain_prefix: prompt::plain::prefix(&taught).into(),
        trained_prefix: TRAINED_PREFIX.into(),
        prefix_of: BTreeMap::new(),
        taught,
        grant,
        to_coord,
        inner: inner_tx,
        watched: BTreeMap::new(),
        loaded: BTreeSet::new(),
        pending: VecDeque::new(),
        routes: HashMap::new(),
        prefix_reads: HashMap::new(),
        replies: HashMap::new(),
        active: None,
        next_tick: None,
        todo: VecDeque::new(),
    };
    loop {
        let timer = match h.next_wake() {
            Some(at) => after(at.saturating_duration_since(Instant::now())),
            None => never(),
        };
        select! {
            recv(asks) -> m => match m {
                Ok(ToModels::Quit) | Err(_) => break,
                Ok(m) => h.on_ask(m, Instant::now()),
            },
            recv(inner) -> e => {
                if let Ok(e) = e {
                    h.on_inner(e, Instant::now());
                }
            },
            recv(timer) -> _ => h.on_timer(Instant::now()),
        }
    }
    // Dropping the driver ends every child; a stream open on one ends with it.
    if let Some((_, cancel)) = h.active.take() {
        cancel.cancel();
    }
    for (_, stop) in h.watched.values() {
        stop.store(true, Ordering::Relaxed);
    }
}

/// What a request sends. Owned, so its stream can run on a thread of its own.
enum Body {
    /// Reads the prefix into the child's cache, so every route finds it there.
    Prefix(Arc<str>, Option<Saved>),
    /// One press's audio as a WAV file.
    Transcript(Spoken, Vec<u8>),
    Route {
        prefix: Arc<str>,
        suffix: String,
        grammar: Option<String>,
    },
}

impl Body {
    fn chat(&self) -> ChatRequest<'_> {
        match self {
            Body::Prefix(prefix, _) => ChatRequest::slot_build(prefix),
            Body::Transcript(spoken, wav) => ChatRequest::final_transcript(*spoken, wav),
            Body::Route {
                prefix,
                suffix,
                grammar: Some(g),
            } => ChatRequest::route(prefix, suffix, g),
            Body::Route {
                prefix,
                suffix,
                grammar: None,
            } => ChatRequest::route_free(prefix, suffix),
        }
    }
}

/// The file that keeps a prefix the CPU has read, so it is read once and not at every load. It holds
/// nothing the user said.
struct Saved {
    dir: PathBuf,
    name: String,
}

impl Saved {
    /// Puts it into a server that just loaded. `false` when there is none or the server refuses it.
    fn restore(&self, client: &ChildClient) -> bool {
        self.dir.join(&self.name).is_file() && client.slot_restore(&self.name, SAVED_LIMIT).is_ok()
    }

    /// Keeps what the server has just read, under its name only once it is whole, and deletes those of
    /// other models and prefixes. If any of it fails, the next load reads the prefix again.
    fn save(&self, client: &ChildClient) {
        let part = format!("{}.part", self.name);
        if client.slot_save(&part, SAVED_LIMIT).is_err()
            || fs::rename(self.dir.join(&part), self.dir.join(&self.name)).is_err()
        {
            return;
        }
        for other in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if other.file_name() != *self.name {
                let _ = fs::remove_file(other.path());
            }
        }
    }
}

/// A route in the queue.
struct Route {
    ask: RouteAsk,
    attempt: Attempt,
    child: Child,
    /// Set when the user took it back while it ran, so what it returns counts for nothing.
    cancelled: bool,
}

/// A decode in the queue.
struct Hear {
    id: u64,
    child: Child,
    /// Set when it was taken back while it ran.
    cancelled: bool,
}

/// The two pipes of a speech worker about to start; `cay.exe` keeps its ends once it has.
pub(super) struct WorkerPipes {
    pub(super) child_in: PipeReader,
    pub(super) to_child: PipeWriter,
    pub(super) from_child: PipeReader,
    pub(super) child_out: PipeWriter,
}

impl WorkerPipes {
    pub(super) fn new() -> std::io::Result<WorkerPipes> {
        let (child_in, to_child) = std::io::pipe()?;
        let (from_child, child_out) = std::io::pipe()?;
        Ok(WorkerPipes {
            child_in,
            to_child,
            from_child,
            child_out,
        })
    }
}

#[cfg(windows)]
pub(super) fn pipe_handle(p: &impl std::os::windows::io::AsRawHandle) -> PipeHandle {
    PipeHandle(p.as_raw_handle() as u64)
}

#[cfg(not(windows))]
pub(super) fn pipe_handle(p: &impl std::os::fd::AsRawFd) -> PipeHandle {
    PipeHandle(p.as_raw_fd() as u64)
}

/// The speech worker's frames go through this writer thread, so a stuck worker never holds up this one.
struct SttLink {
    tx: Sender<Frame>,
    /// When its `hello` must have come back; `None` once it has.
    hello_by: Option<Instant>,
}

/// What a stream brought back before it ended.
struct Reply {
    text: String,
    margin: f32,
}

enum Inner {
    Stream {
        id: ReqId,
        outcome: GpuOutcome,
        reply: Reply,
    },
    /// A child answered its first health check.
    Loaded {
        child: Child,
        pid: u32,
    },
    LoadTimedOut {
        child: Child,
        pid: u32,
    },
    Exited(u32),
    /// A health probe's answer after a lost connection or a missed deadline.
    Probed {
        child: Child,
        pid: u32,
        up: bool,
    },
    /// A frame from the speech worker.
    Stt {
        pid: u32,
        frame: Frame,
    },
    /// OpenAI's answer for a decode.
    Cloud {
        id: u64,
        result: Result<String, Refused>,
    },
}

struct Host<'p> {
    driver: Driver<'p>,
    queue: GpuQueue<Arc<Body>>,
    installed: Rc<RefCell<Installed>>,
    /// The running router's file has the fine-tune merged in. A scan since it started doesn't change it.
    router_merged: Rc<Cell<bool>>,
    /// The pipes the launch line named, until the worker they belong to has started.
    stt_pipes: Rc<RefCell<Option<WorkerPipes>>>,
    stt: Option<SttLink>,
    cloud: Cloud,
    secrets: &'p dyn Secrets,
    crypto: &'p dyn Crypto,
    /// Audio OpenAI has, kept for Srota in case no words come back.
    clouds: HashMap<u64, SpeechAsk>,
    /// Audio waiting for Srota to load.
    hears_waiting: VecDeque<SpeechAsk>,
    hears: HashMap<ReqId, Hear>,
    /// Decodes of words so far, which never woke the machine, so their end isn't told to it.
    parts: BTreeSet<u64>,
    /// Transcripts at the speech worker, with when they must be back.
    xlits: HashMap<u64, Instant>,
    layout: Layout,
    manifest: Manifest,
    /// The skills a router may name.
    taught: ManifestSet,
    /// What a router that was not fine-tuned reads, and what one that was.
    plain_prefix: Arc<str>,
    trained_prefix: Arc<str>,
    /// The prefix each running router was given when it loaded.
    prefix_of: BTreeMap<Child, Arc<str>>,
    /// The scheduler's grant for requests with no step behind them.
    grant: Arc<HeldLocks>,
    to_coord: Sender<FromModels>,
    inner: Sender<Inner>,
    /// Each running child's pid, with the flag that stops its load watcher.
    watched: BTreeMap<Child, (u32, Arc<AtomicBool>)>,
    /// Children ready for a route: they answer their health check and hold the prefix.
    loaded: BTreeSet<Child>,
    /// Routes waiting for a router to load.
    pending: VecDeque<RouteAsk>,
    routes: HashMap<ReqId, Route>,
    /// Requests reading the prefix into a child that just loaded.
    prefix_reads: HashMap<ReqId, Child>,
    replies: HashMap<ReqId, Reply>,
    active: Option<(ReqId, CancelToken)>,
    next_tick: Option<Instant>,
    /// What the queue said to do, drained one at a time so a step can add more.
    todo: VecDeque<Action>,
}

impl Host<'_> {
    fn next_wake(&mut self) -> Option<Instant> {
        if !self.driver.machine().needs_tick() {
            self.next_tick = None;
        } else if self.next_tick.is_none() {
            self.next_tick = Some(Instant::now() + TICK);
        }
        let hello = self.stt.as_ref().and_then(|s| s.hello_by);
        [self.queue.next_wake(), self.next_tick, hello]
            .into_iter()
            .flatten()
            .chain(self.xlits.values().copied())
            .min()
    }

    fn on_timer(&mut self, now: Instant) {
        self.todo.extend(self.queue.tick(now));
        if self.next_tick.is_some_and(|t| now >= t) {
            self.next_tick = Some(now + TICK);
            self.feed(now, Event::Tick);
        }
        if let Some(link) = &mut self.stt
            && link.hello_by.is_some_and(|by| now >= by)
        {
            link.hello_by = None;
            self.feed(now, Event::LoadFailed(Child::Stt));
        }
        let late: Vec<u64> = self
            .xlits
            .iter()
            .filter(|(_, by)| now >= **by)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            self.xlits.remove(&id);
            self.finish_hear(id, Decoded::TooSlow, now);
        }
        self.settle(now);
    }

    fn on_ask(&mut self, m: ToModels, now: Instant) {
        match m {
            ToModels::Press => {
                if self.rescan(now) {
                    self.feed(now, Event::Wake(WakeReason::HotkeyDown));
                    self.feed(now, Event::CommandDone);
                }
            }
            ToModels::Route(ask) => {
                if self.rescan(now) {
                    self.feed(now, Event::Wake(WakeReason::HotkeyDown));
                    self.pending.push_back(ask);
                } else {
                    self.reply(ask.id, Routed::Unavailable);
                }
            }
            ToModels::Hear(ask) if ask.stage == Stage::SoFar => {
                self.parts.insert(ask.id);
                if ask.cloud {
                    self.ask_cloud(ask, now);
                } else {
                    self.hear_part(ask, now);
                }
            }
            ToModels::Hear(ask) if ask.cloud => self.ask_cloud(ask, now),
            ToModels::Hear(ask) => self.hear_here(ask, now),
            ToModels::Wanted(id) => {
                let waiting = self.hears_waiting.iter_mut().find(|a| a.id == id);
                if let Some(ask) = waiting.or_else(|| self.clouds.get_mut(&id)) {
                    ask.stage = Stage::Finished;
                }
            }
            ToModels::Cancel(id) => self.cancel(id, now),
            ToModels::StopAll => {
                let ids: Vec<u64> = self.pending.iter().map(|a| a.id).collect();
                for id in ids {
                    self.cancel(id, now);
                }
                let ids: Vec<u64> = self.hears_waiting.iter().map(|a| a.id).collect();
                let elsewhere: Vec<u64> = self
                    .xlits
                    .keys()
                    .chain(self.clouds.keys())
                    .copied()
                    .collect();
                for id in ids.into_iter().chain(elsewhere) {
                    self.cancel(id, now);
                }
                for r in self.routes.values_mut() {
                    r.cancelled = true;
                }
                for h in self.hears.values_mut() {
                    h.cancelled = true;
                }
                self.todo.extend(self.queue.abort_all());
            }
            ToModels::Cards { pending } => self.feed(now, Event::Cards { pending }),
            ToModels::Game { pid, on } => {
                let event = if on {
                    Event::GameStarted { pid }
                } else {
                    Event::GameEnded { pid }
                };
                self.feed(now, event);
            }
            ToModels::Quit => {}
        }
        self.settle(now);
    }

    fn on_inner(&mut self, e: Inner, now: Instant) {
        match e {
            Inner::Stream { id, outcome, reply } => {
                let child = self
                    .routes
                    .get(&id)
                    .map(|r| r.child)
                    .or_else(|| self.hears.get(&id).map(|h| h.child))
                    .or_else(|| self.prefix_reads.get(&id).copied());
                if outcome == GpuOutcome::ChildGone
                    && let Some(child) = child
                {
                    self.probe(child);
                }
                if self.routes.contains_key(&id) || self.hears.contains_key(&id) {
                    self.replies.insert(id, reply);
                }
                self.active = self.active.take().filter(|(a, _)| *a != id);
                self.todo.extend(self.queue.on_finished(id, outcome, now));
            }
            Inner::Loaded { child, pid } => {
                if self.is_current(child, pid) {
                    self.queue.child_up(child);
                    // `--fit off -ngl all` loads every layer on the GPU or fails to load, so a child
                    // that answers is whole. Reading its offload line needs output capture.
                    self.feed(
                        now,
                        Event::LoadFinished {
                            child,
                            full_offload: true,
                        },
                    );
                    if self.is_current(child, pid) {
                        self.read_prefix(child, now);
                    }
                }
            }
            Inner::LoadTimedOut { child, pid } => {
                if self.is_current(child, pid) {
                    self.feed(now, Event::LoadStuck(child));
                }
            }
            Inner::Exited(pid) => {
                let notices = self.driver.process_exited(now, pid);
                self.after_machine(notices, now);
            }
            Inner::Probed { child, pid, up } => {
                if self.is_current(child, pid) {
                    if up {
                        self.queue.child_up(child);
                        // If this was its prefix read, the first route reads the prefix instead.
                        self.loaded.insert(child);
                    } else {
                        self.feed(now, Event::ChildHung(child));
                    }
                }
            }
            Inner::Stt { pid, frame } => {
                if self.is_current(Child::Stt, pid) {
                    self.on_stt(frame, now);
                }
            }
            // One taken back is no longer here, so its answer counts for nothing.
            Inner::Cloud { id, result } => {
                if let Some(ask) = self.clouds.remove(&id) {
                    self.cloud_done(ask, result, now);
                }
            }
        }
        self.settle(now);
    }

    /// Srota takes it.
    fn hear_here(&mut self, ask: SpeechAsk, now: Instant) {
        // With no router, the rules and a planner can still take what it hears.
        self.rescan(now);
        let installed = self.installed.borrow().components();
        if !installed.contains(&Component::Srota) {
            self.heard(ask.id, Decoded::NotInstalled);
        } else {
            self.feed(now, Event::Wake(WakeReason::HotkeyDown));
            self.hears_waiting.push_back(ask);
        }
    }

    /// Srota takes it only if it can at once.
    fn hear_part(&mut self, ask: SpeechAsk, now: Instant) {
        if self.srota() == Some(true) && self.placement(Child::Srota) == Placement::Gpu {
            self.submit_hear(ask, now);
        } else {
            self.heard(ask.id, Decoded::Unavailable);
        }
    }

    /// Sends the audio to OpenAI on a thread of its own. It needs no child, so nothing is woken for it;
    /// the press already warmed the router.
    fn ask_cloud(&mut self, ask: SpeechAsk, now: Instant) {
        let Some(key) = keys::get(self.secrets, Provider::OpenAi) else {
            return self.cloud_done(ask, Err(Refused::NoKey), now);
        };
        let (id, spoken, clip) = (ask.id, ask.spoken, wav(&ask.samples));
        let (cloud, tx) = (self.cloud.clone(), self.inner.clone());
        self.clouds.insert(id, ask);
        let spawned = thread::Builder::new()
            .name("cloud-speech".into())
            .spawn(move || {
                let result = cloud.transcribe(key, spoken, &clip);
                let _ = tx.send(Inner::Cloud { id, result });
            });
        if spawned.is_err()
            && let Some(ask) = self.clouds.remove(&id)
        {
            self.not_from_cloud(ask, now);
        }
    }

    /// OpenAI gave no words, or words only Srota's path can finish.
    fn not_from_cloud(&mut self, ask: SpeechAsk, now: Instant) {
        if ask.stage == Stage::SoFar {
            self.heard(ask.id, Decoded::Unavailable);
        } else {
            self.hear_here(ask, now);
        }
    }

    fn cloud_done(&mut self, ask: SpeechAsk, result: Result<String, Refused>, now: Instant) {
        let text = match result {
            // It writes sentences, and a full stop would end up in the name of the last thing said.
            Ok(text) => english_words(&text)
                .trim()
                .trim_end_matches(['.', '!', '?', ','])
                .to_owned(),
            Err(why) => {
                if ask.stage != Stage::SoFar {
                    self.tell(FromModels::Refused(why));
                }
                return self.not_from_cloud(ask, now);
            }
        };
        if !has_devanagari(&text) {
            self.heard(ask.id, Decoded::Text(UserText(text)));
        } else if self.send_xlit(ask.id, text) {
            if ask.stage != Stage::SoFar {
                self.feed(now, Event::Wake(WakeReason::HotkeyDown));
            }
            self.xlits.insert(ask.id, now + XLIT_LIMIT);
        } else {
            // No worker runs to write it in Latin letters. Srota's path starts one, or says what is missing.
            self.not_from_cloud(ask, now);
        }
    }

    fn is_current(&self, child: Child, pid: u32) -> bool {
        self.watched.get(&child).is_some_and(|(p, _)| *p == pid)
    }

    /// Reads the data folder again, so a download finished while Cay runs counts at the next command,
    /// and tells the machine what changed. Returns whether any router can run.
    fn rescan(&mut self, now: Instant) -> bool {
        let fresh = Installed::scan(&self.layout, &self.manifest);
        let (old, new) = (self.installed.borrow().components(), fresh.components());
        let can = fresh.can_route();
        *self.installed.borrow_mut() = fresh;
        for c in new.difference(&old) {
            self.feed(
                now,
                Event::Installed {
                    component: *c,
                    installed: true,
                },
            );
        }
        for c in old.difference(&new) {
            self.feed(
                now,
                Event::Installed {
                    component: *c,
                    installed: false,
                },
            );
        }
        can
    }

    fn feed(&mut self, now: Instant, ev: Event) {
        let notices = self.driver.handle(now, ev);
        self.after_machine(notices, now);
    }

    fn after_machine(&mut self, notices: Vec<Command>, now: Instant) {
        for n in notices {
            match n {
                // Only rule commands work without a router, and a route or a press says so when it asks.
                Command::Show(Line::NotInstalled(_)) => {}
                Command::Show(line) => self.tell(FromModels::Show(line)),
                Command::Changed { to, .. } => self.tell(FromModels::State(to)),
                _ => {}
            }
        }
        self.sync_children(now);
    }

    /// Notices children that came and went. A new one gets an exit watcher and a load watcher; one
    /// that went takes its requests with it, and nothing is sent to its name until a new one answers.
    fn sync_children(&mut self, now: Instant) {
        let gone: Vec<Child> = self
            .watched
            .iter()
            .filter(|(c, (pid, _))| self.driver.pid(**c) != Some(*pid))
            .map(|(c, _)| *c)
            .collect();
        for c in gone {
            if let Some((_, stop)) = self.watched.remove(&c) {
                stop.store(true, Ordering::Relaxed);
            }
            self.loaded.remove(&c);
            if c == Child::Stt {
                self.stt = None;
            }
            self.todo.extend(self.queue.child_gone(c, now));
        }
        let signals = self.driver.exit_signals();
        let specs: Vec<Child> = self.driver.machine().children().map(|s| s.kind).collect();
        for child in specs {
            let Some(pid) = self.driver.pid(child) else {
                continue;
            };
            if self.watched.contains_key(&child) {
                continue;
            }
            let stop = Arc::new(AtomicBool::new(false));
            self.watched.insert(child, (pid, stop.clone()));
            if child == Child::Stt {
                self.connect_stt(pid, now);
            }
            if let Some((_, rx)) = signals.iter().find(|(p, _)| *p == pid).cloned() {
                let tx = self.inner.clone();
                let _ = thread::Builder::new()
                    .name("child-exit".into())
                    .spawn(move || {
                        if rx.recv().is_ok() {
                            let _ = tx.send(Inner::Exited(pid));
                        }
                    });
            }
            if let Some(client) = self.driver.client(child).cloned() {
                let tx = self.inner.clone();
                let limit = match self.placement(child) {
                    Placement::Gpu => LOAD_ON_GPU,
                    Placement::Cpu => LOAD_LIMIT,
                };
                let _ = thread::Builder::new()
                    .name("child-load".into())
                    .spawn(move || watch_load(&client, (child, pid), limit, &stop, &tx));
            }
        }
    }

    /// A worker has started on the pipes its line named: closes its ends here, so its exit reads as an
    /// end of file, and starts the threads that talk to it.
    fn connect_stt(&mut self, pid: u32, now: Instant) {
        let Some(pipes) = self.stt_pipes.borrow_mut().take() else {
            return;
        };
        let WorkerPipes {
            mut to_child,
            mut from_child,
            ..
        } = pipes;
        let (tx, frames) = unbounded();
        let writer = thread::Builder::new()
            .name("stt-writer".into())
            .spawn(move || {
                for frame in frames {
                    if proto::write_frame(&mut to_child, &frame).is_err() {
                        break;
                    }
                }
            });
        let inner = self.inner.clone();
        let reader = thread::Builder::new()
            .name("stt-reader".into())
            .spawn(move || {
                while let Ok(Some(raw)) = proto::read_raw(&mut from_child) {
                    // A frame this build can't read is one nothing here waits for.
                    if let Ok(frame) = Frame::decode(&raw)
                        && inner.send(Inner::Stt { pid, frame }).is_err()
                    {
                        break;
                    }
                }
            });
        if writer.is_err() || reader.is_err() {
            self.feed(now, Event::LoadFailed(Child::Stt));
            return;
        }
        let hello = Frame::Hello(Hello {
            v: proto::VERSION,
            engine: Engine::Relay,
            threads: Threads {
                vad: 1,
                turn: 1,
                xlit: 1,
                engine: 1,
            },
            aec: false,
            hotwords: Vec::new(),
        });
        let _ = tx.send(hello);
        self.stt = Some(SttLink {
            tx,
            hello_by: Some(now + LOAD_LIMIT),
        });
    }

    fn on_stt(&mut self, frame: Frame, now: Instant) {
        match frame {
            Frame::HelloReply(reply) => {
                if let Some(link) = &mut self.stt {
                    link.hello_by = None;
                }
                if reply.ready {
                    self.loaded.insert(Child::Stt);
                    self.feed(
                        now,
                        Event::LoadFinished {
                            child: Child::Stt,
                            full_offload: true,
                        },
                    );
                } else {
                    self.feed(now, Event::LoadFailed(Child::Stt));
                }
            }
            Frame::XlitResult(r) => {
                if self.xlits.remove(&r.id).is_some() {
                    let text = UserText(r.text.as_str().to_owned());
                    self.finish_hear(r.id, Decoded::Text(text), now);
                }
            }
            Frame::Error(e) => {
                if let Some(id) = e.id
                    && self.xlits.remove(&id).is_some()
                {
                    self.finish_hear(id, Decoded::Unavailable, now);
                }
            }
            _ => {}
        }
    }

    /// After anything changed: carries out what the queue said, then gives waiting routes a router.
    fn settle(&mut self, now: Instant) {
        loop {
            while let Some(a) = self.todo.pop_front() {
                self.act(a, now);
            }
            self.flush(now);
            if self.todo.is_empty() {
                return;
            }
        }
    }

    /// The router of the current state; the bool says whether it has loaded.
    fn router(&self) -> Option<(Child, bool)> {
        let child = self
            .driver
            .machine()
            .children()
            .map(|s| s.kind)
            .find(|c| matches!(c, Child::Router | Child::SmallRouter))?;
        Some((child, self.loaded.contains(&child)))
    }

    /// Srota in the current state; the bool says whether it has loaded.
    fn srota(&self) -> Option<bool> {
        self.driver
            .machine()
            .children()
            .any(|s| s.kind == Child::Srota)
            .then(|| self.loaded.contains(&Child::Srota))
    }

    fn flush_speech(&mut self, now: Instant) {
        if self.stt.is_none() && !self.xlits.is_empty() {
            let ids: Vec<u64> = self.xlits.drain().map(|(id, _)| id).collect();
            for id in ids {
                self.finish_hear(id, Decoded::Unavailable, now);
            }
        }
        if self.hears_waiting.is_empty() {
            return;
        }
        match self.srota() {
            Some(true) => {
                let on_gpu = self.placement(Child::Srota) == Placement::Gpu;
                for ask in std::mem::take(&mut self.hears_waiting) {
                    if on_gpu || ask.stage == Stage::Finished {
                        self.submit_hear(ask, now);
                    } else {
                        self.hears_waiting.push_back(ask);
                    }
                }
            }
            Some(false) => {}
            None => {
                while let Some(ask) = self.hears_waiting.pop_front() {
                    self.finish_hear(ask.id, Decoded::Unavailable, now);
                }
            }
        }
    }

    fn submit_hear(&mut self, ask: SpeechAsk, now: Instant) {
        let body = Arc::new(Body::Transcript(
            ask.spoken,
            wav(trim_window(without_quiet(&ask.samples))),
        ));
        let deadline = if self.placement(Child::Srota) == Placement::Gpu {
            HEAR_ON_GPU
        } else {
            HEAR_ON_CPU
        };
        let kind = if ask.stage == Stage::SoFar {
            CallKind::Partial
        } else {
            CallKind::FinalTranscript
        };
        let req = GpuRequest::new(
            kind,
            true,
            None,
            body,
            deadline,
            Child::Srota,
            self.grant.clone(),
        );
        let (req_id, actions) = self.queue.submit(req, now);
        let hear = Hear {
            id: ask.id,
            child: Child::Srota,
            cancelled: false,
        };
        self.hears.insert(req_id, hear);
        self.todo.extend(actions);
    }

    /// Srota is done: text with Devanagari goes to the speech worker, and the rest is already in Latin.
    fn hear_done(&mut self, hear: Hear, outcome: GpuOutcome, reply: Option<Reply>, now: Instant) {
        let id = hear.id;
        if hear.cancelled {
            return self.finish_hear(id, Decoded::Cancelled, now);
        }
        let result = match outcome {
            GpuOutcome::Done(_) => {
                let text = reply.map_or_else(String::new, |r| r.text.trim().to_owned());
                trail::note("hear.srota", || text.clone());
                if is_stuck(&text) {
                    Decoded::Text(UserText(String::new()))
                } else if !has_devanagari(&text) {
                    Decoded::Text(UserText(text))
                } else if self.send_xlit(id, text) {
                    self.xlits.insert(id, now + XLIT_LIMIT);
                    return;
                } else {
                    Decoded::Unavailable
                }
            }
            GpuOutcome::Aborted { .. } => Decoded::Cancelled,
            GpuOutcome::Timeout => Decoded::TooSlow,
            GpuOutcome::ChildGone
            | GpuOutcome::NoLock
            | GpuOutcome::Dropped
            | GpuOutcome::Failed(_) => Decoded::Unavailable,
        };
        self.finish_hear(id, result, now);
    }

    fn send_xlit(&self, id: u64, text: String) -> bool {
        let frame = Frame::Xlit(Xlit {
            id,
            text: Text::new(text),
        });
        self.stt.as_ref().is_some_and(|s| s.tx.send(frame).is_ok())
    }

    fn flush(&mut self, now: Instant) {
        self.flush_speech(now);
        if self.pending.is_empty() {
            return;
        }
        match self.router() {
            Some((child, true)) => {
                while let Some(ask) = self.pending.pop_front() {
                    self.submit(ask, Attempt::Free, child, now);
                }
            }
            Some((_, false)) => {}
            // Warming found nothing it could run, or every launch failed.
            None => {
                while let Some(ask) = self.pending.pop_front() {
                    self.finish(ask.id, Routed::Unavailable, now);
                }
            }
        }
    }

    /// A router that just loaded reads the prefix before any route, so the first command is as fast
    /// as the rest and reads the same cached state: a greedy reply can differ between a prefix read
    /// with the command and one read before it. Routes wait for this, however it ends.
    fn read_prefix(&mut self, child: Child, now: Instant) {
        if !matches!(child, Child::Router | Child::SmallRouter) {
            self.loaded.insert(child);
            return;
        }
        // The small router has no fine-tune yet, and a file on disk may be newer than the running child,
        // so what counts is the file it started on.
        let trained = child == Child::SmallRouter || self.router_merged.get();
        let prefix = if trained {
            self.trained_prefix.clone()
        } else {
            self.plain_prefix.clone()
        };
        self.prefix_of.insert(child, prefix.clone());
        let on_cpu = self.placement(child) == Placement::Cpu;
        let saved = (on_cpu && child == Child::SmallRouter)
            .then(|| self.saved(&prefix))
            .flatten();
        let req = GpuRequest::new(
            CallKind::SlotBuild,
            false,
            None,
            Arc::new(Body::Prefix(prefix, saved)),
            if on_cpu { PREFIX_ON_CPU } else { ROUTE_ON_GPU },
            child,
            self.grant.clone(),
        );
        let (id, actions) = self.queue.submit(req, now);
        self.prefix_reads.insert(id, child);
        self.todo.extend(actions);
    }

    /// Where the small router's reading of this prefix is kept. The name changes with the model, the build
    /// and the prefix, since the file is of use to no others.
    fn saved(&self, prefix: &str) -> Option<Saved> {
        let of = [
            &self.manifest.small_router.sha256,
            &self.manifest.build_marker(Build::Cpu),
            prefix,
        ]
        .join("\n");
        let hash = self.crypto.sha256(&mut of.as_bytes()).ok()?;
        Some(Saved {
            dir: self.layout.slots(),
            name: hash.iter().map(|b| format!("{b:02x}")).collect(),
        })
    }

    fn deadline(&self, child: Child) -> Duration {
        if self.placement(child) == Placement::Gpu {
            ROUTE_ON_GPU
        } else {
            ROUTE_ON_CPU
        }
    }

    fn request<'a>(ask: &'a RouteAsk) -> Request<'a> {
        Request {
            transcript: &ask.transcript,
            list: None,
            mode: Mode::Route {
                chain: true,
                triggers: false,
            },
            bridge: false,
            // No shipped skill takes a clock time yet, so the local offset isn't read.
            now: LocalNow {
                utc: SystemTime::now(),
                offset_s: 0,
            },
        }
    }

    fn submit(&mut self, ask: RouteAsk, attempt: Attempt, child: Child, now: Instant) {
        let grammar =
            (attempt == Attempt::Grammar).then(|| build(&self.taught, &Self::request(&ask)));
        let body = Arc::new(Body::Route {
            prefix: self
                .prefix_of
                .get(&child)
                .unwrap_or(&self.plain_prefix)
                .clone(),
            suffix: prompt::suffix(&ask.transcript, None),
            grammar,
        });
        let deadline = self.deadline(child);
        let locks = ask.locks.clone();
        let req = GpuRequest::new(CallKind::Route, true, None, body, deadline, child, locks);
        let (id, actions) = self.queue.submit(req, now);
        self.routes.insert(
            id,
            Route {
                ask,
                attempt,
                child,
                cancelled: false,
            },
        );
        self.todo.extend(actions);
    }

    fn placement(&self, child: Child) -> Placement {
        self.driver
            .machine()
            .children()
            .find(|s| s.kind == child)
            .map_or(Placement::Cpu, |s| s.on)
    }

    fn act(&mut self, a: Action, now: Instant) {
        match a {
            Action::Start { id, child, .. } => self.start_stream(id, child, now),
            Action::Cancel { id } => {
                if let Some((_, cancel)) = self.active.as_ref().filter(|(a, _)| *a == id) {
                    cancel.cancel();
                }
            }
            Action::Finished { id, outcome } => self.on_finished(id, outcome, now),
            // Its stream ends at the same deadline; whether the child is still there is the probe's.
            Action::DeadlineMissed { child, .. } => self.probe(child),
        }
    }

    fn start_stream(&mut self, id: ReqId, child: Child, now: Instant) {
        let body = self.queue.active_body(id).cloned();
        let deadline = self.queue.active_deadline(id);
        let client = self.driver.client(child).cloned();
        let (Some(body), Some(deadline), Some(client)) = (body, deadline, client) else {
            self.todo
                .extend(self.queue.on_finished(id, GpuOutcome::ChildGone, now));
            return;
        };
        let cancel = CancelToken::new();
        self.active = Some((id, cancel.clone()));
        let tx = self.inner.clone();
        let spawned = thread::Builder::new()
            .name("http-router".into())
            .spawn(move || {
                let mut reply = Reply {
                    text: String::new(),
                    margin: 0.0,
                };
                let saved = match &*body {
                    Body::Prefix(_, saved) => saved.as_ref(),
                    _ => None,
                };
                if saved.is_some_and(|s| s.restore(&client)) {
                    let outcome = GpuOutcome::Done(Completion {
                        stop: StopReason::Length,
                        timings: None,
                    });
                    let _ = tx.send(Inner::Stream { id, outcome, reply });
                    return;
                }
                let mut first = true;
                let req = body.chat();
                let outcome = gpu::run(&client, &req, deadline, &cancel, &mut |c| {
                    if first {
                        if let Some(p) = c.probs.first() {
                            reply.margin = l2::margin(Some(p));
                        }
                        first = c.text.0.is_empty();
                    }
                    reply.text.push_str(&c.text.0);
                });
                if let (Some(saved), GpuOutcome::Done(_)) = (saved, &outcome) {
                    saved.save(&client);
                }
                let _ = tx.send(Inner::Stream { id, outcome, reply });
            });
        if spawned.is_err() {
            self.todo
                .extend(self.queue.on_finished(id, GpuOutcome::ChildGone, now));
        }
    }

    /// The driver's rule: a lost connection doesn't prove the child died, so ask `/health`. An answer
    /// brings it back into the queue; silence counts as hung, which respawns it on the next use.
    fn probe(&self, child: Child) {
        let (Some(client), Some((pid, _))) =
            (self.driver.client(child).cloned(), self.watched.get(&child))
        else {
            return;
        };
        let pid = *pid;
        let tx = self.inner.clone();
        let _ = thread::Builder::new()
            .name("child-probe".into())
            .spawn(move || {
                let mut up = false;
                for _ in 0..PROBES {
                    up = client.health(HEALTH_TIMEOUT).is_ok();
                    if up {
                        break;
                    }
                    thread::sleep(HEALTH_TIMEOUT);
                }
                let _ = tx.send(Inner::Probed { child, pid, up });
            });
    }

    fn on_finished(&mut self, id: ReqId, outcome: GpuOutcome, now: Instant) {
        // Ended here while its stream still runs (its child went): drop the connection.
        if let Some((_, cancel)) = self.active.as_ref().filter(|(a, _)| *a == id) {
            cancel.cancel();
        }
        self.active = self.active.take().filter(|(a, _)| *a != id);
        let reply = self.replies.remove(&id);
        if let Some(hear) = self.hears.remove(&id) {
            return self.hear_done(hear, outcome, reply, now);
        }
        if let Some(child) = self.prefix_reads.remove(&id) {
            // A child that went keeps nothing here; `sync_children` and the probe decide about it.
            if outcome == GpuOutcome::ChildGone || !self.watched.contains_key(&child) {
                return;
            }
            if matches!(outcome, GpuOutcome::Aborted { .. }) {
                // Stopping a command doesn't stop this: the next one would only wait for it again, and the
                // server goes on from where it was.
                self.read_prefix(child, now);
            } else {
                self.loaded.insert(child);
            }
            return;
        }
        let Some(route) = self.routes.remove(&id) else {
            return;
        };
        let Route {
            ask,
            attempt,
            child,
            cancelled,
        } = route;
        if cancelled {
            self.finish(ask.id, Routed::Cancelled, now);
            return;
        }
        let result = match outcome {
            GpuOutcome::Done(done) => {
                let reply = reply.unwrap_or(Reply {
                    text: String::new(),
                    margin: 0.0,
                });
                trail::note("route.model", || {
                    format!("{} (margin {:.2})", reply.text, reply.margin)
                });
                match self.read(&ask, &reply, done.stop, child, attempt) {
                    Verdict::Plan(plan) => Routed::Plan(plan),
                    Verdict::NoSkill => Routed::NoSkill,
                    Verdict::GiveUp => Routed::NotUnderstood,
                    Verdict::Retry => {
                        self.submit(ask, Attempt::Grammar, child, now);
                        return;
                    }
                }
            }
            GpuOutcome::Aborted { .. } => Routed::Cancelled,
            GpuOutcome::Timeout => Routed::TooSlow,
            GpuOutcome::ChildGone | GpuOutcome::NoLock | GpuOutcome::Dropped => Routed::Unavailable,
            // The child refused this request, and the same request may yet pass under the grammar.
            GpuOutcome::Failed(_) if attempt == Attempt::Free => {
                self.submit(ask, Attempt::Grammar, child, now);
                return;
            }
            GpuOutcome::Failed(_) => Routed::NotUnderstood,
        };
        self.finish(ask.id, result, now);
    }

    fn read(
        &self,
        ask: &RouteAsk,
        reply: &Reply,
        stop: StopReason,
        child: Child,
        attempt: Attempt,
    ) -> Verdict {
        let backend = self.installed.borrow().backend(self.placement(child));
        let source = PlanSource::L2 {
            margin: reply.margin,
            backend,
        };
        l2::read(
            &reply.text,
            stop,
            &self.taught,
            &Self::request(ask),
            source,
            attempt,
        )
    }

    fn cancel(&mut self, id: u64, now: Instant) {
        if let Some(at) = self.pending.iter().position(|a| a.id == id) {
            self.pending.remove(at);
            self.finish(id, Routed::Cancelled, now);
            return;
        }
        if let Some(at) = self.hears_waiting.iter().position(|a| a.id == id) {
            self.hears_waiting.remove(at);
            self.finish_hear(id, Decoded::Cancelled, now);
            return;
        }
        if self.clouds.remove(&id).is_some() {
            self.heard(id, Decoded::Cancelled);
            return;
        }
        if self.xlits.remove(&id).is_some() {
            self.finish_hear(id, Decoded::Cancelled, now);
            return;
        }
        let hearing = self
            .hears
            .iter_mut()
            .find(|(_, h)| h.id == id)
            .map(|(req, h)| {
                h.cancelled = true;
                *req
            });
        if let Some(req) = hearing {
            self.todo.extend(self.queue.abort(req));
            return;
        }
        let running = self
            .routes
            .iter_mut()
            .find(|(_, r)| r.ask.id == id)
            .map(|(req, r)| {
                r.cancelled = true;
                *req
            });
        if let Some(req) = running {
            self.todo.extend(self.queue.abort(req));
        }
    }

    /// A route that reached the machine is over: its `Wake` is balanced here.
    fn finish(&mut self, id: u64, result: Routed, now: Instant) {
        self.reply(id, result);
        self.feed(now, Event::CommandDone);
    }

    /// A decode that reached the machine is over: its `Wake` is balanced here.
    fn finish_hear(&mut self, id: u64, result: Decoded, now: Instant) {
        if !self.heard(id, result) {
            self.feed(now, Event::CommandDone);
        }
    }

    /// Returns whether it was only words so far.
    fn heard(&mut self, id: u64, result: Decoded) -> bool {
        let part = self.parts.remove(&id);
        self.tell(FromModels::Heard { id, result });
        part
    }

    fn reply(&self, id: u64, result: Routed) {
        self.tell(FromModels::Routed { id, result });
    }

    fn tell(&self, m: FromModels) {
        trail::note("models", || match &m {
            FromModels::Heard { id, result } => match result {
                Decoded::Text(t) => format!("heard {id}: {}", t.0),
                other => format!("heard {id}: {other:?}"),
            },
            FromModels::Routed { id, result } => match result {
                Routed::Plan(_) => format!("routed {id}: a plan"),
                other => format!("routed {id}: {other:?}"),
            },
            FromModels::Refused(why) => format!("the cloud refused: {why:?}"),
            FromModels::Show(_) | FromModels::State(_) => "state".into(),
        });
        // The coordinator gone means the app is ending.
        let _ = self.to_coord.send(m);
    }
}

/// Asks `/health` until the child answers or the limit passes. A loading child answers 503.
fn watch_load(
    client: &ChildClient,
    (child, pid): (Child, u32),
    limit: Duration,
    stop: &AtomicBool,
    tx: &Sender<Inner>,
) {
    let start = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if client.health(HEALTH_TIMEOUT).is_ok() {
            let _ = tx.send(Inner::Loaded { child, pid });
            return;
        }
        if start.elapsed() >= limit {
            let _ = tx.send(Inner::LoadTimedOut { child, pid });
            return;
        }
        thread::sleep(HEALTH_EVERY);
    }
}
