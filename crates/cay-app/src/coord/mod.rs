//! The coordinator: the one thread that joins the hotkey machine, the rules router, the scheduler,
//! the workers and the island (docs/architecture.md, "Coordinator"). It owns all of their state and
//! talks to everything else through channels, and it waits only in `select!`, so with nothing to do
//! it never wakes.

mod agents;
mod begun;
mod capture;
mod chains;
mod cues;
mod details;
mod donate;
mod early;
mod fold;
mod front;
mod icons;
mod memory;
pub mod models;
mod questions;
mod routines;
mod session;
mod settings;
mod setup;
mod small_talk;
mod so_far;
mod trouble;
mod voice;
mod ways;
mod worker;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use cay_core::exec::gate::{ARM_DELAY, Answer, Press, ReplyEffect, on_reply};
use cay_core::exec::step::{CardAnswer, TaskEvent, WorkerCmd};
use cay_core::input::{HotkeyMachine, Input, Output, Phase, Utterance};
use cay_core::model::Line as ModelLine;
use cay_core::router::alias::Aliases;
use cay_core::router::l0::reply::Reply as Heard;
use cay_core::router::l0::{Context, L0Result, Repeat, Rules, route};
use cay_core::sched::{
    FailWhy, Origin, SchedCmd, SchedEvent, Scheduler, TYPING_QUIET, TaskKind, TaskSpec, TaskState,
};
use cay_core::screen::Screens;
use cay_core::screen::quick;
use cay_core::skills::SkillRegistry;
use cay_core::speech::{SAMPLE_RATE, Spoken, is_silent};
use cay_platform::{
    Anchor, Badge, Chord, Cue, HotkeyEvent, HotkeyId, Key, Mods, Platform, Rect, WindowEvent,
    WindowId,
};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::ids::{CardId, SkillId, TaskId};
use cay_skill_api::lock::Lock;
use cay_skill_api::memory::{MemoryId, Way};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::skill::{
    CancelToken, Choice, MemoryView, PreviewLine, UndoRecord, Unheard, Verified,
};
use cay_skill_api::text::{Transcript, UserText, Word};
use cay_skill_api::trail;
use cay_skills::apps::Catalogue;
use crossbeam_channel::{Receiver, Sender, after, never, select, unbounded};

use self::agents::titled;
use self::begun::Begun;
use self::capture::{Capture, Captured, FromMic};
use self::chains::{Chains, own_plan};
use self::details::{Failed, details};
use self::early::{Ahead, Early};
use self::front::Front;
use self::icons::Icons;
use self::models::{
    Decoded, FromModels, Link, ModelSetup, RouteAsk, Routed, SpeechAsk, Stage, ToModels,
};
use self::so_far::SoFar;
use self::voice::Mood;
use self::worker::{Job, Known, Undo};
use crate::agents::{Asked, Server, Stand};
use crate::chains::{parse as chain_said, plainly};
use crate::cloud::Refused;
use crate::donate::{ClipId, Donations};
use crate::fetch::Hosts;
use crate::install::{Layout, Manifest};
use crate::island::{Details, Switches, UiCommand, UiEvent};
use crate::keys::{self, Provider};
use crate::planner::Picked;
use crate::prefs::{self, Sounds};
use crate::routines::parse as routine_said;
use crate::settings::{Download, chord_name};
use crate::strings::{self, s};
use crate::timings::{self, Row, ms};

/// How a planner hands back a game to open on one of its launcher's accounts.
const ON_ACCOUNT: &str = "launch Hades from my other account";
/// Input this soon after the island's own or the hotkey's is the same gesture, such as Enter coming
/// up, not the user typing elsewhere (est.).
const ISLAND_GESTURE: Duration = Duration::from_millis(300);

/// How long a display change waits for "keep it" before it goes back by itself, since the change may
/// have left the user with no screen to answer on.
const KEEP_DISPLAY: Duration = Duration::from_secs(15);
/// How long a message waits open for "send it" before its card folds to one line (est.).
const SEND_FOLD: Duration = Duration::from_secs(10 * 60);

/// How long after a step "again", "a little more" and "undo" still mean it (est.).
const REPEAT_WINDOW: Duration = Duration::from_secs(15);

/// How long after they asked the user still expects a window to come up over what they do (est.).
const JUST_ASKED: Duration = Duration::from_secs(30);

/// How long an outline stays on the screen (est.).
const OUTLINE_SHOWS: Duration = Duration::from_secs(6);

/// How the coordinator reaches the UI thread.
pub struct UiLink {
    pub events: Sender<UiEvent>,
    /// Wakes the UI thread after an event is queued; never waits for it.
    pub wake: Box<dyn Fn() + Send>,
}

/// Everything the coordinator is built from.
pub struct Wiring {
    pub platform: Arc<Platform>,
    pub registry: Arc<SkillRegistry>,
    pub rules: Rules,
    pub aliases: Aliases,
    pub memory: Arc<dyn MemoryView>,
    pub ui: UiLink,
    pub commands: Receiver<UiCommand>,
    /// Cay's own windows, which are never the window to go back to.
    pub own_windows: Vec<WindowId>,
    pub hotkey: Chord,
    pub stop: Chord,
    /// Part of the name of the microphone to use.
    pub mic: Option<String>,
    /// Programs that are never taken for a game, by file name in lower case.
    pub not_games: Vec<String>,
    /// The model path. Without it (no data folder), only rule commands run.
    pub models: Option<ModelSetup>,
    pub switches: Switches,
    /// Who plans what no single command does, and the screens a plan reads, which `registry` shares.
    pub planner: Option<Picked>,
    pub screens: Arc<Screens>,
    /// The apps on this PC, which `registry` shares too.
    pub apps: Arc<Catalogue>,
    /// Cay's data folder, for the settings, the routines and the timing log.
    pub data: Option<PathBuf>,
    /// The first run isn't finished: only the setup window and the tray icon are there.
    pub locked: bool,
}

/// Who a task is for. It can hold the user's text, so it has no `Debug`.
#[derive(Clone)]
enum By {
    /// The user, with the line they gave if a routine can be made of it.
    User(Option<String>),
    /// A coding agent, which knows the task by this number.
    Agent(u32),
    /// The routine that is running.
    Routine,
    /// A step of this line of joined commands. `alone`: the line has waited for something, so the
    /// user may not be looking.
    Chain { id: u32, alone: bool },
}

/// A command the model thread is routing: the window it was given over, and who gave it.
struct Pending {
    target: Option<WindowId>,
    by: By,
    /// When, for the timing log. `None`: its time is in the log already.
    asked: Option<Instant>,
    /// It came over an open microphone, so one that makes no sense may be nobody's.
    overheard: bool,
}

/// When and over which window a press began. A reply begun before a card armed never counts, and the
/// command means that window, wherever focus has gone since.
#[derive(Clone, Copy)]
struct Held {
    utt: u64,
    at: Instant,
    target: Option<WindowId>,
    /// It was said in a voice session.
    session: bool,
}

/// A task the scheduler knows about, with what its worker told us.
struct Running {
    to_worker: Option<mpsc::Sender<WorkerCmd>>,
    cancel: CancelToken,
    /// What the user said about it that its planner hasn't been told.
    unheard: Unheard,
    /// When the user last asked for it. `None`: they did not, or not now.
    asked: Option<Instant>,
    job: Option<Job>,
    /// The window its command was given in, whenever it gets to start.
    target: Option<WindowId>,
    /// The sentence for a failed step.
    why: Option<UserText>,
    /// The string for what it waits for.
    waits: Option<&'static str>,
    /// What the worker said of that step, for "Show details".
    failed: Option<Failed>,
    /// What it needs the user to pick, and the plan line that asked.
    choice: Option<(usize, Choice)>,
    /// The line for a verify that could not confirm.
    unsure: Option<UserText>,
    /// What its steps left to undo, the first first.
    undo: Vec<Undo>,
    /// What its steps said they did, for those worth saying.
    said: Vec<String>,
    /// What a planner made of the goal, to run when it is done.
    commands: Vec<String>,
    /// What it does now, in words.
    doing: String,
    /// Its words were not meant for Cay.
    not_mine: bool,
    /// The steps a goal took, and how to go that way again.
    did: Vec<String>,
    way: Option<Way>,
    /// The line it is on.
    step: usize,
    /// The line to show if the task ends stopped: set when the user declined its card.
    declined: Option<String>,
    /// Preview only: what each step would have done.
    would: Vec<String>,
    by: By,
}

pub struct Coord {
    platform: Arc<Platform>,
    registry: Arc<SkillRegistry>,
    rules: Rules,
    aliases: Aliases,
    planner: Option<Picked>,
    screens: Arc<Screens>,
    memory: Arc<dyn MemoryView>,
    ui: UiLink,
    commands: Receiver<UiCommand>,
    own_windows: Vec<WindowId>,
    machine: HotkeyMachine,
    sched: Scheduler,
    sched_wake: Option<Instant>,
    /// The shortcuts in use, or wanted while another app holds one.
    hotkey: Chord,
    stop: Chord,
    /// Cay's data folder, and where the model path's files are in it.
    data: Option<PathBuf>,
    files: Option<(Layout, Manifest)>,
    /// The Settings window is open, so it hears of every change.
    settings_open: bool,
    /// See [`Wiring::locked`].
    locked: bool,
    download: Download,
    hosts: Hosts,
    fetched_tx: Sender<Download>,
    fetched: Receiver<Download>,
    main_id: Option<HotkeyId>,
    stop_id: Option<HotkeyId>,
    mic: Option<String>,
    esc_id: Option<HotkeyId>,
    /// Register failed for this capture, so it is not tried again until the next one.
    esc_refused: bool,
    hotkeys: Receiver<HotkeyEvent>,
    windows: Receiver<WindowEvent>,
    to_coord: mpsc::Sender<TaskEvent>,
    task_events: Receiver<TaskEvent>,
    tasks: HashMap<TaskId, Running>,
    /// The finished task the island may still offer Undo for.
    undoable: Option<(TaskId, Vec<Undo>)>,
    /// Preview only, which every worker reads.
    preview: Arc<AtomicBool>,
    /// The pipe for coding agents, while that is on.
    agents: Option<Server>,
    asked_tx: Sender<Asked>,
    asked: Receiver<Asked>,
    agent_tasks: agents::Tasks,
    routines: routines::Routines,
    chains: Chains,
    icons: Icons,
    front: Front,
    /// The timing log, if it is on.
    timings: Option<PathBuf>,
    /// The outlines on the screen, and when they go.
    outlines: Vec<Badge>,
    outlines_until: Option<Instant>,
    /// When that task ended. Undo by words only means it for a moment; the button has no such limit.
    undoable_at: Option<Instant>,
    /// The latest scroll, volume or brightness step as first asked for, and when it last ran.
    last_step: Option<(Plan, Instant)>,
    /// The task that keeps a changed memory, and the one it takes the place of.
    changing: Option<(TaskId, MemoryId)>,
    /// The user's last commands, the latest last, for one that is about them.
    lasts: VecDeque<ways::Last>,
    /// The card asking to keep a display change, and how to go back if nobody answers it. Its own
    /// record, since a later task replaces `undoable`.
    keep: Option<(CardId, SkillId, UndoRecord)>,
    next_task: u32,
    cards: Vec<Card>,
    /// When each open send card or question was last shown, for `SEND_FOLD`.
    open_since: HashMap<CardId, Instant>,
    /// Sends that waited too long to stay open. No reply reaches one until it is shown again.
    folded: Vec<Card>,
    /// Questions that wait for the one on show to be answered, the oldest first.
    later: Vec<Card>,
    sounds: Sounds,
    /// The last failed step, for the tray's "Show the last error". Never written down.
    last_error: Option<(String, Details)>,
    /// The newest card that asked for the user with a sound, and when it asks once more.
    nudge: Option<(CardId, Instant)>,
    /// When a card's number last changed, or a folded card came back: a reply begun before that may
    /// mean another card.
    numbers_changed: Option<Instant>,
    target: Option<WindowId>,
    last_island_input: Option<Instant>,
    stopping: bool,
    quit: bool,
    models: Option<Link>,
    /// Commands the model thread is routing, each with the window it was given over; a result for any
    /// other was taken back.
    routing: HashMap<u64, Pending>,
    next_route: u64,
    /// The press the microphone is open for.
    capture: Option<(Held, Capture)>,
    captured_tx: Sender<FromMic>,
    captured: Receiver<FromMic>,
    /// The voice session, while the microphone stays open.
    session: Option<session::Session>,
    /// Settings: each press hears one command, and Cay says nothing aloud.
    one_command: bool,
    silent: bool,
    voice: voice::Voice,
    /// The words of the last line said aloud.
    said: RefCell<Vec<String>>,
    /// Words heard while a goal runs, which a planner is asked about.
    judged: HashMap<u64, session::Judged>,
    /// The words being routed came over an open microphone.
    overheard: bool,
    /// Work begun in a pause of the open capture, and a plan begun that way for the words it gave.
    early: Option<Early>,
    so_far: Option<SoFar>,
    /// What the press being spoken has begun already.
    begun: Option<Begun>,
    ahead: Option<Ahead>,
    spoken: Spoken,
    /// OpenAI hears the audio first (`crate::cloud`).
    cloud: bool,
    /// What went wrong with it, to say with the line the command ends on: the PC's own speech took over,
    /// so there is no moment of its own to say it in.
    aside: Cell<Option<&'static str>>,
    troubles: trouble::Troubles,
    /// Where donated recordings go; `None` with no data folder.
    donations: Option<Donations>,
    /// Recordings kept of utterances whose words haven't come yet.
    donated: HashMap<u64, ClipId>,
    /// The sentence being read aloud, and how many have been.
    reading: Option<donate::Reading>,
    readings: u64,
    /// Presses released, whose audio is on its way here.
    awaiting_audio: HashMap<u64, Held>,
    /// Presses whose audio the model thread is decoding, by its request id.
    hearing: HashMap<u64, Held>,
    /// Final transcripts waiting for their turn: utterances route in press order.
    finals: HashMap<u64, (String, Held)>,
}

impl Coord {
    /// Registers the hotkeys. One that another app holds is said once; the tray still works.
    pub fn new(w: Wiring) -> Coord {
        let (to_coord, relay_in) = mpsc::channel();
        let (relay_out, task_events) = unbounded();
        // The executor speaks `std::sync::mpsc`, which `select!` cannot wait on. Parked in `recv`,
        // so it never wakes on its own.
        let _ = std::thread::Builder::new()
            .name("task-relay".into())
            .spawn(move || {
                while let Ok(e) = relay_in.recv() {
                    if relay_out.send(e).is_err() {
                        break;
                    }
                }
            });
        let hotkeys = w.platform.hotkeys.events();
        let windows = w.platform.windows.events();
        let target = w
            .platform
            .windows
            .foreground()
            .filter(|f| !w.own_windows.contains(f));
        let sched = Scheduler::new();
        let (captured_tx, captured) = unbounded();
        let (asked_tx, asked) = unbounded();
        let (fetched_tx, fetched) = unbounded();
        // Without a data folder there is nothing to download into.
        let locked = w.locked && w.models.is_some();
        let files = w
            .models
            .as_ref()
            .map(|m| (m.layout.clone(), m.manifest.clone()));
        let voice = w.models.as_ref().map(|m| voice::Files {
            layout: m.layout.clone(),
            manifest: m.manifest.clone(),
            exe: m.stt_exe.clone(),
        });
        let voice = voice::Voice::new(w.platform.clone(), voice);
        let models = w.models.and_then(|m| {
            models::start(
                m,
                w.platform.clone(),
                w.registry.clone(),
                sched.model_grant(),
            )
        });
        let donations = w
            .data
            .as_deref()
            .map(|d| Donations::new(d, w.platform.clone()));
        let mut chains = Chains::new();
        chains.apps = w.apps;
        let mut c = Coord {
            platform: w.platform,
            registry: w.registry,
            rules: w.rules,
            planner: w.planner,
            screens: w.screens,
            aliases: w.aliases,
            memory: w.memory,
            ui: w.ui,
            commands: w.commands,
            own_windows: w.own_windows,
            hotkey: w.hotkey,
            stop: w.stop,
            data: w.data.clone(),
            files,
            settings_open: false,
            locked,
            download: Download::None,
            hosts: Hosts::named(),
            fetched_tx,
            fetched,
            machine: HotkeyMachine::default(),
            sched,
            sched_wake: None,
            main_id: None,
            stop_id: None,
            mic: w.mic.clone(),
            esc_id: None,
            esc_refused: false,
            hotkeys,
            windows,
            to_coord,
            task_events,
            tasks: HashMap::new(),
            undoable: None,
            preview: Arc::new(AtomicBool::new(w.switches.preview)),
            agents: None,
            asked_tx,
            asked,
            agent_tasks: agents::Tasks::default(),
            routines: routines::Routines::new(w.data.as_deref()),
            chains,
            icons: Icons::default(),
            front: Front::new(w.not_games.clone()),
            timings: w
                .data
                .as_deref()
                .filter(|_| w.switches.timings)
                .map(timings::file),
            outlines: Vec::new(),
            outlines_until: None,
            undoable_at: None,
            last_step: None,
            changing: None,
            lasts: VecDeque::new(),
            keep: None,
            next_task: 1,
            cards: Vec::new(),
            open_since: HashMap::new(),
            folded: Vec::new(),
            later: Vec::new(),
            sounds: w.switches.sounds,
            last_error: None,
            nudge: None,
            numbers_changed: None,
            target,
            last_island_input: None,
            stopping: false,
            quit: false,
            models,
            routing: HashMap::new(),
            next_route: 1,
            capture: None,
            captured_tx,
            captured,
            session: None,
            one_command: w.switches.one_command,
            silent: w.switches.silent,
            voice,
            said: RefCell::default(),
            judged: HashMap::new(),
            overheard: false,
            early: None,
            so_far: None,
            begun: None,
            ahead: None,
            spoken: if w.switches.english {
                Spoken::English
            } else {
                Spoken::default()
            },
            cloud: w.switches.cloud,
            aside: Cell::new(None),
            troubles: trouble::Troubles::default(),
            donations,
            donated: HashMap::new(),
            reading: None,
            readings: 0,
            awaiting_audio: HashMap::new(),
            hearing: HashMap::new(),
            finals: HashMap::new(),
        };
        c.machine
            .step(Instant::now(), Input::Sessions(!c.one_command));
        if let Some(d) = &c.donations {
            let _ = d.tidy(SystemTime::now());
            d.send_soon(false);
        }
        if locked {
            c.show_switches();
            c.open_settings(None);
            return c;
        }
        c.main_id = c.register(w.hotkey);
        c.stop_id = c.register(w.stop);
        if w.switches.agents {
            c.toggle_agents();
        }
        c.show_switches();
        c.refresh_names();
        c.memory.rest();
        c
    }

    fn register(&mut self, chord: Chord) -> Option<HotkeyId> {
        match self.platform.hotkeys.register(chord) {
            Ok(id) => Some(id),
            Err(_) => {
                let name = chord_name(chord);
                self.tell(UiEvent::Error {
                    line: s(strings::HOTKEY_BUSY, &[("chord", &name)]),
                });
                None
            }
        }
    }

    /// Waits for the next thing to do, until the tray says quit.
    pub fn run(mut self) {
        let mut hotkeys = self.hotkeys.clone();
        let mut windows = self.windows.clone();
        let commands = self.commands.clone();
        let tasks = self.task_events.clone();
        let captured = self.captured.clone();
        let asked = self.asked.clone();
        let fetched = self.fetched.clone();
        let signals = self.chains.signals.clone();
        let mut from_models = self.models.as_ref().map_or_else(never, |m| m.rx.clone());
        while !self.quit {
            let timer = match self.next_wake() {
                Some(at) => after(at.saturating_duration_since(Instant::now())),
                None => never(),
            };
            select! {
                recv(hotkeys) -> e => match e {
                    Ok(e) => self.on_hotkey(e, Instant::now()),
                    Err(_) => {
                        // A closed channel is always ready: stop listening to it.
                        hotkeys = never();
                        self.on_hotkeys_gone(Instant::now());
                    }
                },
                recv(windows) -> e => match e {
                    Ok(e) => self.on_window(e, Instant::now()),
                    Err(_) => windows = never(),
                },
                recv(commands) -> c => match c {
                    Ok(c) => self.on_ui(c, Instant::now()),
                    Err(_) => self.on_ui(UiCommand::Quit, Instant::now()),
                },
                recv(tasks) -> e => {
                    if let Ok(e) = e {
                        self.on_task(e, Instant::now());
                    }
                },
                recv(from_models) -> m => match m {
                    Ok(m) => self.on_models(m, Instant::now()),
                    Err(_) => from_models = never(),
                },
                recv(captured) -> c => {
                    if let Ok(c) = c {
                        self.on_mic(c, Instant::now());
                    }
                },
                recv(asked) -> a => {
                    if let Ok(a) = a {
                        self.on_asked(a, Instant::now());
                    }
                },
                recv(fetched) -> d => {
                    if let Ok(d) = d {
                        self.on_fetched(d);
                    }
                },
                recv(signals) -> e => {
                    if let Ok(e) = e {
                        self.on_signal(e, Instant::now());
                    }
                },
                recv(timer) -> _ => self.on_timer(Instant::now()),
            }
        }
        // The children end with the model thread, before the process does.
        if let Some(link) = self.models.take() {
            let _ = link.tx.send(ToModels::Quit);
            let _ = link.thread.join();
        }
    }

    /// The soonest time anything here is waiting for; `None` when nothing is timed.
    pub fn next_wake(&self) -> Option<Instant> {
        let cards = self.cards.iter().filter_map(|c| c.expires).min();
        [
            self.sched_wake,
            cards,
            self.next_fold(),
            self.outlines_until,
            self.chains.next_wake(),
            self.next_nudge(),
            self.next_idle(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn on_timer(&mut self, now: Instant) {
        if self.outlines_until.is_some_and(|at| now >= at) {
            self.clear_outlines();
        }
        let expired: Vec<CardId> = self
            .cards
            .iter()
            .filter(|c| c.expires.is_some_and(|e| now >= e))
            .map(|c| c.id)
            .collect();
        for id in expired {
            self.answer_card(id, CardAnswer::Declined, now);
        }
        self.fold_cards(now);
        self.chain_timers(now);
        self.nudge_again(now);
        self.end_if_idle(now);
        if self.input_waiting() {
            self.note_user_input(now);
        }
        self.sched_do(SchedCmd::Tick, now);
    }

    pub fn on_hotkey(&mut self, e: HotkeyEvent, now: Instant) {
        let (id, down) = match e {
            HotkeyEvent::Down(id) => (id, true),
            HotkeyEvent::Up(id) => (id, false),
        };
        let input = if Some(id) == self.main_id {
            if down {
                Input::HotkeyDown
            } else {
                Input::HotkeyUp
            }
        } else if Some(id) == self.stop_id && down {
            Input::StopDown
        } else if Some(id) == self.esc_id && down {
            Input::Esc
        } else {
            // An id no longer registered: its event was queued before it was freed.
            return;
        };
        self.last_island_input = Some(now);
        self.judge_front(now);
        if input == Input::HotkeyDown {
            self.catch_up_front(now);
        }
        self.machine_step(input, now);
    }

    /// The hotkey backend has gone, so no release will ever arrive: treat every key as released. A
    /// capture under way still ends by itself.
    pub fn on_hotkeys_gone(&mut self, now: Instant) {
        self.platform.input.release_all();
        self.machine_step(Input::HotkeyUp, now);
        self.main_id = None;
        self.stop_id = None;
        self.esc_id = None;
        self.sync_esc();
    }

    /// A window that comes to the front without its event, as one seen on Chrome starting, would leave a
    /// command to the window before it. So a press asks Windows.
    fn catch_up_front(&mut self, now: Instant) {
        let front = self.platform.windows.foreground();
        let front = front.filter(|w| !self.own_windows.contains(w));
        if let Some(w) = front.filter(|w| self.target != Some(*w)) {
            trail::note("front", || "a window came to the front unseen".into());
            self.on_window(WindowEvent::FocusChanged(w), now);
        }
    }

    pub fn on_window(&mut self, e: WindowEvent, now: Instant) {
        let WindowEvent::FocusChanged(w) = e else {
            return self.judge_front(now);
        };
        if !self.own_windows.contains(&w) {
            self.target = Some(w);
            self.tell(UiEvent::Anchor(Anchor::MonitorOf(w)));
        }
        self.now_in_front(w, now);
    }

    pub fn on_ui(&mut self, c: UiCommand, now: Instant) {
        if self.locked && matches!(c, UiCommand::Line { .. } | UiCommand::ToggleAgents) {
            return;
        }
        match c {
            UiCommand::Line {
                text,
                started,
                at,
                to_cards,
            } => {
                self.last_island_input = Some(at);
                self.on_line(&text, started, to_cards, now);
            }
            UiCommand::Press {
                card,
                at,
                held_when_shown,
                full_text_shown,
            } => {
                self.last_island_input = Some(at);
                let answer = Answer::Pressed(Press {
                    card,
                    held_when_shown,
                    full_text_shown,
                    // The Confirmations setting's default, until settings exist.
                    card_buttons_send: true,
                });
                self.answer(answer, at, now);
            }
            UiCommand::Pick { n, at } => {
                self.last_island_input = Some(at);
                let answer = Answer::Said {
                    reply: Heard::Number(n),
                    in_session: false,
                };
                self.answer(answer, at, now);
            }
            UiCommand::Dismiss { card, at } => {
                self.last_island_input = Some(at);
                self.answer(Answer::Dismissed(card), at, now);
            }
            // The microphone is open beside it, and stays so.
            UiCommand::TextBoxClosed { .. } if self.machine.in_session() => {}
            UiCommand::EndSession => self.machine_step(Input::EndSession, now),
            UiCommand::TextBoxClosed { esc } => {
                let input = if esc { Input::Esc } else { Input::FocusLost };
                self.machine_step(input, now);
            }
            UiCommand::ListeningToTyping => self.machine_step(Input::Esc, now),
            UiCommand::CancelThinking => {
                for (id, p) in std::mem::take(&mut self.routing) {
                    self.ended(p.by, Stand::Failed(s(strings::STOPPED, &[])), now);
                    if let Some(link) = &self.models {
                        let _ = link.tx.send(ToModels::Cancel(id));
                    }
                }
                self.undonate();
                // Each answers with `Decoded::Cancelled`, which the hotkey machine is waiting for.
                for id in self.hearing.keys() {
                    if let Some(link) = &self.models {
                        let _ = link.tx.send(ToModels::Cancel(*id));
                    }
                }
            }
            UiCommand::Undo(task) => self.start_undo(task, now),
            UiCommand::TogglePreview => {
                self.preview.fetch_xor(true, Ordering::SeqCst);
                self.show_switches();
            }
            UiCommand::ToggleAgents => {
                self.toggle_agents();
                self.show_switches();
                self.keep_switch(prefs::CODING_AGENTS, self.agents.is_some());
            }
            UiCommand::ToggleEnglish => {
                self.spoken = match self.spoken {
                    Spoken::English => Spoken::HinglishAndEnglish,
                    Spoken::HinglishAndEnglish => Spoken::English,
                };
                self.show_switches();
                self.keep_switch(prefs::ENGLISH_ONLY, self.spoken == Spoken::English);
            }
            UiCommand::ToggleSessions => {
                self.one_command = !self.one_command;
                self.machine_step(Input::Sessions(!self.one_command), now);
                self.show_switches();
                self.keep_switch(prefs::ONE_COMMAND, self.one_command);
            }
            UiCommand::ToggleAloud => {
                self.silent = !self.silent;
                self.show_switches();
                self.keep_switch(prefs::SILENT, self.silent);
            }
            UiCommand::ToggleCloud => {
                self.cloud = !self.cloud;
                if self.cloud && keys::get(&*self.platform.secrets, Provider::OpenAi).is_none() {
                    self.cloud = false;
                    self.say(s(strings::CLOUD_NO_KEY, &[]));
                }
                self.show_switches();
                self.keep_switch(prefs::CLOUD_SPEECH, self.cloud);
            }
            UiCommand::OpenSettings => self.open_settings(None),
            UiCommand::Mend(status) => self.open_settings(Some(status)),
            UiCommand::SettingsClosed => {
                self.settings_open = false;
                self.reading = None;
            }
            UiCommand::ToggleAutostart => self.toggle_autostart(),
            UiCommand::SetHotkey(which, chord) => self.set_hotkey(which, chord),
            UiCommand::DefaultHotkeys => self.default_hotkeys(),
            UiCommand::ListMics => self.list_mics(),
            UiCommand::SetMic(name) => self.set_mic(name),
            UiCommand::SetSounds(sounds) => self.set_sounds(sounds),
            UiCommand::NotAGame => self.not_a_game(now),
            UiCommand::MayBeAGame(name) => self.may_be_a_game(&name),
            UiCommand::ShowLastError => {
                if let Some((line, details)) = self.last_error.clone() {
                    self.tell(UiEvent::Details(details));
                    self.tell(UiEvent::Error { line });
                    self.tell(UiEvent::FocusIsland);
                }
            }
            UiCommand::SetPlanner(text) => self.set_planner(text),
            UiCommand::Remember(text, instead) => self.remember(&text, instead, now),
            UiCommand::Forget(id) => {
                self.memory.forget(&id);
                self.refresh_names();
            }
            UiCommand::SaveKey(provider, key) => self.save_key(provider, key),
            UiCommand::ForgetKey(provider) => self.forget_key(provider),
            UiCommand::Donate(wish) => self.on_wish(wish),
            UiCommand::Open(link) => self.open_link(link),
            UiCommand::Download(picks) => self.start_download(picks),
            UiCommand::FinishSetup { autostart } => self.finish_setup(autostart),
            UiCommand::Stop => self.machine_step(Input::StopDown, now),
            UiCommand::Unfold => self.unfold_cards(now),
            UiCommand::StopTask(task) => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.declined = Some(s(strings::STOPPED, &[]));
                    self.sched_do(SchedCmd::Cancel(task), now);
                }
            }
            UiCommand::ReleaseFocus => {
                if let Some(w) = self.target {
                    // The window may have closed; focus then stays where Windows puts it.
                    let _ = self.platform.windows.bring_forward(w);
                }
            }
            UiCommand::Dormant => self.icons.forget(),
            UiCommand::LookAtFront => self.look_at_front(now),
            UiCommand::Quit => {
                self.machine_step(Input::StopDown, now);
                for id in [self.main_id.take(), self.stop_id.take(), self.esc_id.take()]
                    .into_iter()
                    .flatten()
                {
                    self.platform.hotkeys.unregister(id);
                }
                self.quit = true;
            }
        }
    }

    /// What the model thread says. A route the user took back, or that a stop ended, counts for nothing.
    pub fn on_models(&mut self, m: FromModels, now: Instant) {
        match m {
            FromModels::Routed { id, result } => {
                let pending = self.routing.remove(&id);
                let Some(Pending {
                    target,
                    by,
                    asked,
                    overheard,
                }) = pending
                else {
                    return self.routed_early(id, result, now);
                };
                if let (Some(file), Some(asked)) = (&self.timings, asked) {
                    let ok = matches!(result, Routed::Plan(_));
                    timings::log_route(file, now.saturating_duration_since(asked), ok);
                }
                let missed = matches!(result, Routed::NoSkill | Routed::NotUnderstood);
                if missed && overheard {
                    if let By::User(Some(text)) = &by {
                        self.heard(&text.clone(), true, now);
                    }
                    return self.tell(UiEvent::Hide);
                }
                self.troubles.unplanned = self.planner.is_none() && missed;
                let line = match result {
                    // Focus may have moved while it was routed; the command meant the window it began over.
                    Routed::Plan(plan) => return self.submit_for(plan, target, by, now),
                    Routed::Cancelled => {
                        return self.ended(by, Stand::Failed(s(strings::STOPPED, &[])), now);
                    }
                    Routed::NoSkill => strings::ERROR_NO_SKILL,
                    Routed::NotUnderstood => strings::MISHEARD,
                    Routed::TooSlow => strings::ERROR_TIMEOUT,
                    Routed::Unavailable => strings::ERROR_MODELS_UNAVAILABLE,
                };
                self.ended(by, Stand::Failed(s(line, &[])), now);
                self.say(s(line, &[]));
            }
            FromModels::Heard { id, result } => {
                if self.heard_part(id, &result, now) {
                    return;
                }
                let Some(press) = self.hearing.remove(&id) else {
                    return self.heard_early(id, result, now);
                };
                self.donated.remove(&press.utt);
                let line = match result {
                    Decoded::Text(text) if !text.0.trim().is_empty() => {
                        self.finals.insert(press.utt, (text.0, press));
                        None
                    }
                    // A noise, such as a door.
                    Decoded::Text(_) if press.session => None,
                    Decoded::Text(_) => Some(strings::HEARD_NOTHING),
                    Decoded::NotInstalled => Some(strings::SPEECH_NOT_INSTALLED),
                    Decoded::TooSlow => Some(strings::ERROR_TIMEOUT),
                    Decoded::Unavailable => Some(strings::ERROR_MODELS_UNAVAILABLE),
                    Decoded::Cancelled => None,
                };
                if let Some(line) = line {
                    self.say(s(line, &[]));
                }
                if line == Some(strings::SPEECH_NOT_INSTALLED) {
                    self.machine_step(Input::EndSession, now);
                }
                self.machine_step(Input::FinalTranscript(press.utt), now);
            }
            FromModels::Refused(why) => {
                // Another command may have said so already.
                if !self.cloud {
                    return;
                }
                let line = match why {
                    Refused::NoKey => strings::CLOUD_NO_KEY,
                    Refused::Key => strings::CLOUD_BAD_KEY,
                    Refused::Credit => strings::CLOUD_NO_CREDIT,
                    Refused::Unreachable => strings::CLOUD_UNREACHABLE,
                };
                if why != Refused::Unreachable {
                    self.cloud = false;
                    self.show_switches();
                    self.keep_switch(prefs::CLOUD_SPEECH, false);
                }
                self.aside.set(Some(line));
            }
            // The setup window is all there is until it is finished.
            FromModels::Show(_) if self.locked => {}
            FromModels::Show(line) => {
                let key = match line {
                    ModelLine::GpuBusy => strings::STATUS_GPU_TIER2,
                    ModelLine::SlowerMode => strings::STATUS_GPU_BUSY,
                    ModelLine::CardFailed => strings::STATUS_CARD_FAILED,
                    ModelLine::MemoryLimit => strings::STATUS_MEMORY_LIMIT,
                    ModelLine::NotInstalled(_) => return,
                };
                self.troubles.slow = Some(key);
                self.tell_trouble();
            }
            FromModels::State(to) => self.troubles.models_now(to),
        }
    }

    /// A press's audio has arrived. Only sound worth decoding goes on to the model thread; each other way
    /// out tells the hotkey machine, which waits for a final from every utterance. The listening island
    /// stays until here, so it turns straight into thinking or the line to say, with nothing between.
    fn on_captured(&mut self, c: Captured, now: Instant) {
        // Still the open capture: it ended by itself, not by a second press.
        if self.capture.as_ref().is_some_and(|(p, _)| p.utt == c.utt) {
            self.machine_step(Input::EndOfSpeech, now);
        }
        let Some(press) = self.awaiting_audio.remove(&c.utt) else {
            return;
        };
        trail::note("mic", || match &c.audio {
            Some(samples) => loudness(samples),
            None => "it could not be opened".into(),
        });
        let early = self.take_early(&c);
        self.end_so_far();
        let mut decoded = None;
        let mut donated = None;
        self.troubles.no_mic = c.audio.is_none();
        let line = match c.audio {
            None => Some(strings::MIC_UNAVAILABLE),
            Some(samples) if is_silent(&samples) => Some(strings::HEARD_NOTHING),
            Some(samples) => {
                // An open microphone hears people who agreed to nothing.
                donated = (!press.session).then(|| samples.clone());
                match early {
                    Some((id, text)) => {
                        self.hearing.insert(id, press);
                        self.show_hearing();
                        decoded = text.map(|result| FromModels::Heard { id, result });
                        None
                    }
                    None => self.hear(samples, press),
                }
            }
        };
        match line {
            Some(strings::HEARD_NOTHING) if press.session => {}
            Some(line) => self.say(s(line, &[])),
            None if press.session => {}
            None => self.cue(Cue::Heard),
        }
        // A new press may already be listening.
        if self.machine.phase() != Phase::Listening {
            self.tell(UiEvent::ListeningEnded);
        }
        if line.is_some() {
            self.machine_step(Input::FinalTranscript(press.utt), now);
        }
        if let Some(decoded) = decoded {
            self.on_models(decoded, now);
        }
        // Last, as it takes some 10 to 30 ms.
        if let Some(samples) = donated {
            self.donate(press.utt, &samples);
        }
    }

    /// Keeps the audio if the user donates their voice. Never looks at what was said, so no transcript
    /// decides which are kept.
    fn donate(&mut self, utt: u64, samples: &[i16]) {
        // A recording lost costs the command nothing.
        let kept = self
            .donations
            .as_ref()
            .and_then(|d| d.keep(samples, SystemTime::now()).ok()?);
        if kept.is_some() {
            if let Some(d) = &self.donations {
                d.send_soon(false);
            }
            self.show_settings(None);
        }
        if let Some(id) = kept
            && self.hearing.values().any(|p| p.utt == utt)
        {
            self.donated.insert(utt, id);
        }
    }

    /// A command taken back before its words came is not kept.
    fn undonate(&mut self) {
        for (_, id) in self.donated.drain() {
            if let Some(d) = &self.donations {
                let _ = d.delete(&id, SystemTime::now());
            }
        }
    }

    /// Passes audio on and shows the island thinking, as Enter does for a typed line. Returns the line to
    /// say instead when the model thread is gone.
    fn hear(&mut self, samples: Vec<i16>, press: Held) -> Option<&'static str> {
        let Some(id) = self.ask_to_hear(samples, Stage::Finished) else {
            return Some(strings::ERROR_MODELS_UNAVAILABLE);
        };
        self.hearing.insert(id, press);
        self.show_hearing();
        None
    }

    /// Returns the decode's id; `None` when the model thread is gone.
    fn ask_to_hear(&mut self, samples: Vec<i16>, stage: Stage) -> Option<u64> {
        let id = self.next_route;
        let ask = SpeechAsk {
            id,
            samples,
            spoken: self.spoken,
            stage,
            cloud: self.cloud,
        };
        self.models.as_ref()?.tx.send(ToModels::Hear(ask)).ok()?;
        self.next_route += 1;
        Some(id)
    }

    fn show_hearing(&self) {
        // In a session most of what is heard comes to nothing, so nothing shows before the words.
        if self.cards.is_empty() && self.session.is_none() {
            self.tell(UiEvent::Thinking {
                transcript: String::new(),
            });
        }
    }

    pub fn on_task(&mut self, e: TaskEvent, now: Instant) {
        match e {
            // It comes up over whatever the user does by now, so it waits like any other step.
            TaskEvent::Sched(SchedCmd::OnlyOpens { task }) if !self.just_asked(task, now) => {}
            TaskEvent::Sched(cmd) => {
                trail::note("task", || format!("{cmd:?}"));
                if matches!(&cmd, SchedCmd::NeedLocks { locks, .. } | SchedCmd::CardConfirmed { locks, .. } if locks.contains(&Lock::Input))
                {
                    self.note_user_input(now);
                }
                self.sched_do(cmd, now);
            }
            TaskEvent::Timed {
                skill,
                looked,
                waited,
                acted,
                checked,
                ok,
            } => {
                trail::note("step.time", || {
                    let [l, w, a, c] = [looked, waited, acted, checked].map(ms);
                    let id = &skill.0;
                    format!("{id}: looked {l} ms, waited {w}, acted {a}, checked {c}, ok {ok}")
                });
                if let Some(file) = &self.timings {
                    let row = Row {
                        skill: skill.0.to_string(),
                        look: ms(looked),
                        wait: ms(waited),
                        act: ms(acted),
                        check: ms(checked),
                        ok,
                        ..Row::default()
                    };
                    timings::log(file, row);
                }
            }
            TaskEvent::Card(mut card) => {
                if self.stopping_task(card.task) {
                    return;
                }
                if let Some(t) = self.tasks.get(&card.task) {
                    card.title.0 = titled(card.title.0, &t.by);
                }
                self.add_what_follows(&mut card);
                self.show_card(*card, now);
            }
            TaskEvent::Would {
                task,
                title,
                asks,
                at,
                line,
            } => {
                let said = match (title.0.as_str(), asks) {
                    ("", _) => s(strings::PREVIEW_REST, &[]),
                    (title, true) => s(strings::PREVIEW_ASKS, &[("title", title)]),
                    (title, false) => title.to_owned(),
                };
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.would.push(said);
                    if let Some(rect) = at {
                        self.outline(rect, now);
                    }
                }
                self.tell(UiEvent::StepDone { task, line });
            }
            TaskEvent::Changed { why, .. } => self.tell(UiEvent::Note(why.0)),
            TaskEvent::Verified {
                task,
                line,
                verified,
                said,
            } => {
                trail::note("step.done", || match &verified {
                    Verified::Unknown(why) => format!("{} (unsure: {})", said.0, why.0),
                    _ => said.0.clone(),
                });
                self.step_said(task, line, said);
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.step = line + 1;
                }
                if let Verified::Unknown(why) = verified
                    && let Some(t) = self.tasks.get_mut(&task)
                {
                    t.unsure = Some(why);
                }
                self.tell(UiEvent::StepDone { task, line });
            }
            TaskEvent::Undo {
                task,
                undo,
                offer,
                line,
            } => self.step_left(task, line, undo, offer),
            TaskEvent::Failed {
                task,
                why,
                code,
                skill,
                line,
                choice,
            } => {
                trail::note("step.failed", || {
                    let skill = skill.as_ref().map_or("", |s| &s.0);
                    format!("{skill} line {line}, code {code:?}: {}", why.0)
                });
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.failed = Some(Failed { line, code, skill });
                    t.why = Some(why);
                    t.choice = choice.map(|c| (line, *c));
                }
            }
            TaskEvent::Doing { task, title } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    let title = titled(title.0, &t.by);
                    t.doing.clone_from(&title);
                    let steps = vec![title.clone()];
                    self.tell(UiEvent::Progress { task, title, steps });
                }
            }
            TaskEvent::Told { task, line } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.said.push(line.0);
                    // It looked at the window to say so, which says more than a step's own check.
                    t.unsure = None;
                }
            }
            TaskEvent::Commands { task, commands } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.commands = commands.into_iter().map(|c| c.0).collect();
                }
            }
            TaskEvent::Withdrawn(task) => self.card_withdrawn(task, now),
            TaskEvent::NotMine(task) => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.not_mine = true;
                }
            }
            TaskEvent::Went { task, did, way } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.did = did.into_iter().map(|d| d.0).collect();
                    t.way = way.map(|w| *w);
                }
            }
            TaskEvent::Asked { task, why, .. } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.why = Some(why);
                }
            }
        }
    }

    fn just_asked(&self, task: TaskId, now: Instant) -> bool {
        let asked = self.tasks.get(&task).and_then(|t| t.asked);
        asked.is_some_and(|at| now.saturating_duration_since(at) < JUST_ASKED)
    }

    /// Whether this worker's task has already ended; what it says now counts for nothing.
    fn stopping_task(&self, task: TaskId) -> bool {
        !self.tasks.contains_key(&task)
    }

    fn tell(&self, mut e: UiEvent) {
        self.tell_trouble();
        trail_of(&e);
        if let UiEvent::Done { line, .. } | UiEvent::Error { line } = &mut e
            && let Some(aside) = self.aside.take()
        {
            *line = format!("{line} {}", s(aside, &[]));
        }
        match &e {
            UiEvent::Done { line, .. } => self.say_aloud(line, Mood::Happy),
            UiEvent::Error { line } => self.say_aloud(line, Mood::Soft),
            _ => {}
        }
        self.cue_waiting(matches!(
            e,
            UiEvent::Card(_) | UiEvent::Done { .. } | UiEvent::Error { .. }
        ));
        // The UI thread gone means the app is ending.
        if self.ui.events.send(e).is_ok() {
            (self.ui.wake)();
        }
    }

    fn input_waiting(&self) -> bool {
        self.sched.waiting().any(|(_, l)| l.contains(&Lock::Input))
    }

    /// There is no keyboard hook, so while a foreground step waits this reads how long ago the user's
    /// last input was. Input that belongs to the island's own gesture does not count.
    fn note_user_input(&mut self, now: Instant) {
        let age = self.platform.input.last_input_age();
        let when = now.checked_sub(age).unwrap_or(now);
        let own = self
            .last_island_input
            .is_some_and(|at| when <= at + ISLAND_GESTURE);
        if age < TYPING_QUIET && !own {
            self.sched_do(SchedCmd::UserInput { island: false }, now);
        }
    }

    fn machine_step(&mut self, input: Input, now: Instant) {
        let mut queue = VecDeque::from([input]);
        while let Some(input) = queue.pop_front() {
            for out in self.machine.step(now, input) {
                match out {
                    Output::StartCapture { utt, session, .. } => {
                        self.esc_refused = false;
                        self.to_models(ToModels::Press);
                        self.get_ready();
                        self.start_capture(utt, session, now);
                        if self.capture.is_none() {
                            // Nothing can hear it, so nothing would end it: say why, with no island.
                            queue.push_back(if session {
                                self.say_unheard();
                                Input::EndSession
                            } else {
                                Input::EndOfSpeech
                            });
                        } else if session {
                            self.session_began(now);
                            self.tell(UiEvent::Listening { session: true });
                        } else if self.cards.is_empty() {
                            // Over a card no listening island shows: the card stays, with focus.
                            self.tell(UiEvent::Listening { session: false });
                        }
                        if self.capture.is_some() {
                            self.cue(Cue::Listen);
                        }
                    }
                    Output::StopCapture => {
                        self.capture = None;
                        self.session_over();
                        self.drop_early();
                        self.end_so_far();
                        self.drop_begun();
                        self.tell(UiEvent::ListeningEnded);
                    }
                    Output::OpenTextBox => {
                        self.get_ready();
                        self.tell(UiEvent::OpenTextBox);
                    }
                    Output::FocusIsland => self.tell(UiEvent::FocusIsland),
                    Output::Next(u) => {
                        if let Some((press, _)) = &mut self.capture {
                            self.awaiting_audio.insert(u.utt, *press);
                            press.utt = u.utt + 1;
                        }
                    }
                    Output::Finalise(u) => {
                        self.session_over();
                        if !self.finish_capture(u) {
                            self.tell(UiEvent::ListeningEnded);
                            queue.push_back(Input::FinalTranscript(u.utt));
                        }
                    }
                    Output::Route(u) => self.route_utterance(u, now),
                    // The island sends the text with its Enter.
                    Output::RouteTyped => {}
                    Output::StopAll => self.stop_all(now),
                }
            }
            self.sync_esc();
        }
    }

    /// Opens the microphone for a press. Without a model path nothing could read it.
    fn start_capture(&mut self, utt: u64, session: bool, now: Instant) {
        if self.models.is_none() {
            return;
        }
        let press = Held {
            utt,
            at: now,
            target: self.target,
            session,
        };
        // Or the command would be kept as the sentence being read.
        if self.reading.take().is_some() {
            self.show_settings(None);
        }
        self.capture = capture::start(
            self.platform.clone(),
            self.mic.clone(),
            utt,
            session,
            self.captured_tx.clone(),
        )
        .map(|capture| (press, capture));
    }

    /// The utterance is over. Returns whether a final will follow on its own; otherwise whatever there is
    /// to say about it has been said and its final is an empty one, now.
    fn finish_capture(&mut self, u: Utterance) -> bool {
        match self.capture.take().filter(|(p, _)| p.utt == u.utt) {
            Some((press, capture)) => {
                self.awaiting_audio.insert(u.utt, press);
                capture.finish();
                true
            }
            None => {
                self.say_unheard();
                false
            }
        }
    }

    /// Nothing can hear the user: says why.
    fn say_unheard(&mut self) {
        let line = if self.models.is_none() {
            strings::SPEECH_NOT_INSTALLED
        } else {
            self.troubles.no_mic = true;
            strings::MIC_UNAVAILABLE
        };
        self.say(s(line, &[]));
    }

    /// An utterance's turn: its words enter the same way a typed line does. One with no words has said
    /// why already.
    fn route_utterance(&mut self, u: Utterance, now: Instant) {
        let Some((text, press)) = self.finals.remove(&u.utt) else {
            return self.drop_ahead();
        };
        if press.session {
            trail::note("hear.session", || text.clone());
            let focus = std::mem::replace(&mut self.target, press.target);
            self.overheard = true;
            self.route_in_session(&text, press, now);
            self.overheard = false;
            self.target = focus;
            return self.drop_ahead();
        }
        let to_cards = !self.cards.is_empty() && self.can_answer_cards(press.at);
        if !to_cards {
            self.tell(UiEvent::Thinking {
                transcript: text.clone(),
            });
        }
        // Nothing else runs on this thread until the line is in, so no focus event is lost.
        let focus = std::mem::replace(&mut self.target, press.target);
        trail::note("hear.command", || text.clone());
        if to_cards || !self.finish_begun(u.utt, &text, now) {
            self.route_line(&text, press.at, to_cards, now);
        }
        self.target = focus;
        self.drop_ahead();
    }

    /// Esc is a hotkey only while the listening island shows, and is freed the moment it closes.
    fn sync_esc(&mut self) {
        // A session goes on for long, and Esc is the other apps' key.
        let listening = self.main_id.is_some()
            && !self.machine.in_session()
            && self.machine.phase() == Phase::Listening
            && self.cards.is_empty();
        if listening && self.esc_id.is_none() && !self.esc_refused {
            let esc = Chord {
                mods: Mods::default(),
                key: Key::Escape,
            };
            match self.platform.hotkeys.register(esc) {
                Ok(id) => self.esc_id = Some(id),
                // Another app holds Esc: the capture still ends by itself or by the hotkey.
                Err(_) => self.esc_refused = true,
            }
        } else if !listening && let Some(id) = self.esc_id.take() {
            self.platform.hotkeys.unregister(id);
        }
    }

    /// Every worker is told first, since both calls after it can wait: `release_all` behind a
    /// worker's `SendInput`, the cue on the audio device.
    fn stop_all(&mut self, now: Instant) {
        self.early = None;
        self.so_far = None;
        self.begun = None;
        self.ahead = None;
        self.undonate();
        if self.reading.take().is_some() {
            self.show_settings(None);
        }
        self.capture = None;
        let session = self.session.is_some();
        self.session_over();
        self.awaiting_audio.clear();
        self.hearing.clear();
        self.finals.clear();
        self.stop_work(now);
        if session {
            self.tell(UiEvent::ListeningEnded);
        }
    }

    /// Stops what Cay is doing, and leaves the microphone as it is.
    fn stop_work(&mut self, now: Instant) {
        self.routines.stop();
        let dropped = self.chains.stop();
        self.agent_tasks.end_all(&s(strings::STOPPED, &[]));
        self.clear_outlines();
        self.routing.clear();
        self.judged.clear();
        self.to_models(ToModels::StopAll);
        self.stopping = true;
        self.sched_do(SchedCmd::StopAll, now);
        self.stopping = false;
        self.platform.input.release_all();
        self.cue(Cue::Stop);
        self.cards.clear();
        self.later.clear();
        if !self.folded.is_empty() {
            self.folded.clear();
            self.say_folded();
        }
        self.sync_card_state(now);
        self.tell(UiEvent::Stopped);
        if !dropped.is_empty() {
            self.say_dropped(&dropped);
        }
        // A stop may be all a user with a blank screen can still do.
        if let Some((_, skill, record)) = self.keep.take() {
            self.run_undo(vec![Undo::now(skill, record)], now);
        }
    }

    fn to_models(&self, m: ToModels) {
        if let Some(link) = &self.models {
            // The thread gone means no model path: a route then says so through `route_model`.
            let _ = link.tx.send(m);
        }
    }

    fn say_models_unavailable(&self) {
        self.say(s(strings::ERROR_MODELS_UNAVAILABLE, &[]));
    }

    /// An outcome with nothing to run: over a card it is a note, so the card stays.
    fn say(&self, line: String) {
        if self.cards.is_empty() {
            self.tell(UiEvent::Error { line });
        } else {
            self.tell(UiEvent::Note(line));
        }
    }

    /// The rules missed: the router child takes the command, under the scheduler's grant for a request
    /// with no step. The result arrives through `on_models`.
    fn route_model(&mut self, text: &str, target: Option<WindowId>, by: By, now: Instant) {
        // Only for the user's own words, said now: nobody else's may start something open-ended.
        if let (Some(picked), By::User(_) | By::Chain { alone: false, .. }) = (&self.planner, &by) {
            let minds = picked.minds.clone();
            // What a planner handed back and the rules can't read is planned, never handed back again.
            let examples = match by {
                By::Chain { id, .. } if self.chains.planned(id) => Vec::new(),
                _ => self.examples(),
            };
            let before = match by {
                By::Chain { id, .. } => self.chains.before(id),
                _ => Vec::new(),
            };
            let mut known = Known {
                examples,
                before,
                names: self.names_in(text),
                overheard: self.overheard && matches!(by, By::User(_)),
                earlier: Vec::new(),
                fixes: None,
                way: None,
            };
            self.recall(text, &by, &mut known, now);
            if let (Some((way, true)), By::User(_)) = (&known.way, &by)
                && !way.commands.is_empty()
            {
                let way = way.clone();
                return self.run_planned(way.commands.clone(), by, Some(way), now);
            }
            let job = Job::Goal(goal(text), minds, Box::new(known));
            return self.start_goal(job, target, by, now);
        }
        let unavailable = Stand::Failed(s(strings::ERROR_MODELS_UNAVAILABLE, &[]));
        let Some(link) = &self.models else {
            self.ended(by, unavailable, now);
            self.say_models_unavailable();
            return;
        };
        let transcript = transcript(text);
        if let Some(ahead) = self.ahead.take_if(|a| a.transcript == transcript) {
            return self.use_ahead(ahead, target, by, now);
        }
        let id = self.next_route;
        let ask = RouteAsk {
            id,
            transcript,
            locks: self.sched.model_grant(),
        };
        if link.tx.send(ToModels::Route(ask)).is_ok() {
            self.next_route += 1;
            let asked = Some(now);
            let pending = Pending {
                target,
                by,
                asked,
                overheard: self.overheard,
            };
            self.routing.insert(id, pending);
        } else {
            self.ended(by, unavailable, now);
            self.say_models_unavailable();
        }
    }

    /// A typed line: the rules decide it. Its first key's time is when it started, which is what a
    /// card's arm delay is measured against.
    fn on_line(&mut self, text: &str, started: Instant, to_cards: bool, now: Instant) {
        trail::note("typed", || text.to_owned());
        if !to_cards {
            // Enter from a text box the machine did not open, as the tray's, is ignored there, and the
            // line is routed all the same.
            self.machine_step(Input::Enter, now);
        }
        self.route_line(text, started, to_cards, now);
    }

    fn recent_step(&self, now: Instant) -> Option<&Plan> {
        self.last_step
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at) < REPEAT_WINDOW)
            .map(|(plan, _)| plan)
    }

    /// "Again": half is always half of the step first asked for, so it never shrinks to nothing.
    fn repeat(&mut self, how: Repeat, now: Instant) {
        let Some(mut plan) = self.recent_step(now).cloned() else {
            return;
        };
        self.last_step = Some((plan.clone(), now));
        if how == Repeat::Half {
            quick::halve(&mut plan);
        }
        self.submit(plan, self.target, now);
    }

    /// "Undo" means what Cay did last, if that can still be taken back, else the app's own undo.
    fn undo_by_words(&mut self, plan: Plan, now: Instant) {
        if self.preview.load(Ordering::SeqCst) {
            self.say(s(strings::PREVIEW_NO_UNDO, &[]));
            return;
        }
        let recent = self
            .undoable_at
            .is_some_and(|at| now.saturating_duration_since(at) < REPEAT_WINDOW);
        if let Some((_, steps)) = self.undoable.take_if(|_| recent) {
            self.run_undo(steps, now);
        } else if let Some(mut back) = self.recent_step(now).cloned() {
            self.last_step = None;
            quick::reverse(&mut back);
            self.submit(back, self.target, now);
        } else {
            self.submit(plan, self.target, now);
        }
    }

    fn by_rules(&self, text: &str, to_cards: bool, now: Instant) -> L0Result {
        let ctx = Context {
            list_pending: self.cards.iter().any(|c| c.kind == CardKind::Question),
            repeatable: !to_cards && self.recent_step(now).is_some(),
            ..Context::default()
        };
        let found = route(&transcript(text), &self.rules, &self.aliases, &ctx);
        self.without_model(text, found, true)
    }

    /// One command's words, typed or said: the rules, then the model router.
    fn route_line(&mut self, whole: &str, started: Instant, to_cards: bool, now: Instant) {
        // An answer to a card is heard as it was said, and a model gets every word.
        let plain = if to_cards {
            whole.to_owned()
        } else {
            plainly(whole)
        };
        let text = &*plain;
        let by = By::User(Some(whole.to_owned()));
        self.chains.apps.asked(started);
        if self.cards.is_empty()
            && let Some(said) = routine_said(text)
        {
            return self.on_routine(said, now);
        }
        if self.cards.is_empty() && self.undo_last_change(text, now) {
            return;
        }
        if to_cards && self.answer_question(text, started, now) {
            return;
        }
        if to_cards && self.pick_by_words(text, now) {
            return;
        }
        if !to_cards
            && self.cards.is_empty()
            && let Some(line) = small_talk::answer(whole).or_else(|| small_talk::answer(text))
        {
            let task = self.new_task();
            return self.tell(UiEvent::Done {
                task,
                line: s(line, &[]),
                undo: false,
            });
        }
        if !to_cards && let Some(steps) = chain_said(text) {
            return self.start_chain(steps, now);
        }
        // A planner may know what a line means that names nothing on this PC as the rules read it.
        let known = |c: &Coord, p: &Plan| c.planner.is_none() || c.all_there(p);
        if !to_cards && let Some(plan) = own_plan(text).filter(|p| known(self, p)) {
            return self.submit_for(plan, self.target, by, now);
        }
        let found = self.by_rules(text, to_cards, now);
        trail::note("route.rules", || match &found {
            L0Result::Plan(_) => "a plan".into(),
            other => format!("{other:?}"),
        });
        if !to_cards && let Some(plan) = self.bare_app(text, &found) {
            return self.submit_for(plan, self.target, by, now);
        }
        if !to_cards && self.opens_nothing(&found) && self.plain_commands(text, now) {
            return;
        }
        match found {
            L0Result::Plan(plan) if !to_cards && !known(self, &plan) => {
                self.route_model(whole, self.target, by, now);
            }
            L0Result::Plan(plan) if quick::is_undo(&plan) => self.undo_by_words(plan, now),
            L0Result::Plan(plan) => {
                // Whatever comes between a step and "again" makes it mean something else.
                self.last_step = quick::is_step(&plan).then(|| (plan.clone(), now));
                self.submit_for(plan, self.target, by, now);
            }
            L0Result::Repeat(how) => self.repeat(how, now),
            L0Result::Reply(reply) => self.on_reply_line(text, reply, started, to_cards, now),
            L0Result::ListPick(n) => {
                self.on_reply_line(text, Heard::Number(n), started, to_cards, now)
            }
            L0Result::Badge(_) | L0Result::Miss => {
                // The text box left the island thinking, and what comes back goes under a card.
                if !to_cards && !self.cards.is_empty() {
                    self.tell(UiEvent::Hide);
                }
                self.route_model(whole, self.target, by, now);
            }
        }
    }

    fn on_reply_line(
        &mut self,
        text: &str,
        reply: Heard,
        started: Instant,
        to_cards: bool,
        now: Instant,
    ) {
        if !to_cards {
            // From the text box, where no card shows: not a reply, whatever it says.
            let goal = |t: &Running| matches!(t.job, Some(Job::Goal(..)));
            if reply == Heard::No && self.tasks.values().any(goal) {
                // "Stop" over a goal under way is for it, not a goal of its own.
                self.machine_step(Input::StopDown, now);
            } else if reply == Heard::EndSession {
                self.go_away(now);
            } else if self.cards.is_empty() {
                self.route_model(text, self.target, By::User(Some(text.to_owned())), now);
            } else {
                self.tell(UiEvent::Hide);
            }
            return;
        }
        let answer = Answer::Said {
            reply,
            in_session: false,
        };
        self.answer(answer, started, now);
    }

    /// The user is done with Cay for now.
    fn go_away(&mut self, now: Instant) {
        self.machine_step(Input::EndSession, now);
        self.tell(UiEvent::Hide);
    }

    /// Applies one answer. `at` is when the reply began, so a key or an utterance from before a card
    /// armed never counts however late it arrives; a card that has expired by `now` is gone first,
    /// since `on_reply` reads both times from its one argument.
    fn answer(&mut self, answer: Answer, at: Instant, now: Instant) {
        if matches!(answer, Answer::Said { .. })
            && self
                .numbers_changed
                .is_some_and(|changed| at < changed + ARM_DELAY)
        {
            return;
        }
        let live: Vec<Card> = self
            .cards
            .iter()
            .filter(|c| c.expires.is_none_or(|e| now < e))
            .cloned()
            .collect();
        match on_reply(answer, &live, at) {
            ReplyEffect::Confirm(id) if self.is_planners(id) => {
                self.say_to_question(id, s(strings::CARD_YES_BUTTON, &[]));
            }
            ReplyEffect::Confirm(id) => self.answer_card(id, CardAnswer::Confirmed, now),
            ReplyEffect::Cancel(id) => self.answer_card(id, CardAnswer::Declined, now),
            ReplyEffect::CancelAll => {
                let ids: Vec<CardId> = self.cards.iter().map(|c| c.id).collect();
                for id in ids {
                    self.answer_card(id, CardAnswer::Declined, now);
                }
            }
            ReplyEffect::AskNumber => self.number_cards(now),
            ReplyEffect::NeedsReply(id) => {
                let needed = self
                    .cards
                    .iter()
                    .find(|c| c.id == id)
                    .map(|c| match &c.accepts {
                        Reply::SendIt => s(strings::CARD_SEND_BUTTON, &[]).to_lowercase(),
                        Reply::Yes { verb, .. } => verb.clone(),
                        _ => String::new(),
                    });
                let line = s(
                    strings::CARD_NEEDS,
                    &[("reply", &needed.unwrap_or_default())],
                );
                // Never the phrase itself: heard back from the speakers, it would be the answer.
                self.say_aloud(&s(strings::CARD_NEEDS_ALOUD, &[]), Mood::Plain);
                self.tell(UiEvent::Note(line));
            }
            ReplyEffect::NoSuchCard(n) => {
                self.tell(UiEvent::Note(s(strings::NO_CARD, &[("n", &n.to_string())])));
            }
            ReplyEffect::NotAReply => self.say_models_unavailable(),
            ReplyEffect::Pick(id, n) if self.is_planners(id) => self.pick_for_planner(id, n),
            ReplyEffect::Pick(id, n) => self.picked(id, n, now),
            ReplyEffect::Ignore => {}
        }
        self.sync_card_state(now);
    }

    fn answer_card(&mut self, id: CardId, answer: CardAnswer, now: Instant) {
        let Some(i) = self.cards.iter().position(|c| c.id == id) else {
            return;
        };
        let card = self.cards.remove(i);
        self.tell(UiEvent::CardGone(id));
        if self.keep.as_ref().is_some_and(|k| k.0 == id) {
            if let Some((_, skill, record)) = self.keep.take()
                && answer == CardAnswer::Declined
            {
                self.run_undo(vec![Undo::now(skill, record)], now);
            }
            return;
        }
        if self.question_gone(id, now) {
            return;
        }
        let Some(t) = self.tasks.get_mut(&card.task) else {
            return;
        };
        if answer == CardAnswer::Declined {
            let key = if matches!(card.kind, CardKind::Send | CardKind::Email) {
                strings::NOT_SENT
            } else {
                strings::NOT_DONE
            };
            t.declined = Some(s(key, &[]));
        }
        if let Some(w) = &t.to_worker {
            let _ = w.send(WorkerCmd::Card {
                shown: card.armed_at,
                answer,
            });
        }
    }

    fn show_card(&mut self, card: Card, now: Instant) {
        if self.question_before(&card) {
            return self.later.push(card);
        }
        let (id, new) = (card.id, !self.has_card(card.id));
        let folded = self.folded.len();
        self.folded.retain(|c| c.id != id);
        if card.accepts == Reply::SendIt || card.kind == CardKind::Question {
            self.open_since.insert(id, now);
        }
        self.judge_front(now);
        match self.cards.iter_mut().find(|c| c.id == card.id) {
            Some(c) => *c = card.clone(),
            None => self.cards.push(card.clone()),
        }
        if self.cards.len() >= 2 {
            self.number_cards(now);
        } else {
            self.tell(UiEvent::Card(Box::new(card.clone())));
        }
        if self.folded.len() != folded {
            self.say_folded();
        }
        self.find_icon(&card);
        self.sync_card_state(now);
        if new {
            self.needs_you(id, now);
            self.say_aloud(&card.title.0, Mood::Plain);
        }
    }

    /// With two or more waiting, each gets its number and is shown again with it.
    fn number_cards(&mut self, now: Instant) {
        for (i, c) in self.cards.iter_mut().enumerate() {
            let number = Some(i as u8 + 1);
            // Taking a first number moves no reply onto another card; a changed one can.
            if c.number.is_some_and(|old| Some(old) != number) {
                self.numbers_changed = Some(now);
            }
            c.number = number;
        }
        let shown: Vec<Card> = self.cards.clone();
        for c in shown {
            self.tell(UiEvent::Card(Box::new(c)));
        }
    }

    fn sync_card_state(&mut self, now: Instant) {
        let any = !self.cards.is_empty();
        let question = self.cards.iter().any(|c| c.kind == CardKind::Question);
        self.to_models(ToModels::Cards { pending: any });
        self.machine_step(Input::CardPending(any), now);
        self.machine_step(Input::QuestionOpen(question), now);
        if !question && !self.later.is_empty() {
            // What was said before it showed was not for it.
            self.numbers_changed = Some(now);
            let card = self.later.remove(0);
            self.show_card(card, now);
        }
    }

    fn new_task(&mut self) -> TaskId {
        let id = TaskId(self.next_task);
        self.next_task += 1;
        id
    }

    fn outline(&mut self, rect: Rect, now: Instant) {
        self.outlines.push(Badge {
            label: String::new(),
            rect,
        });
        // Without an overlay that can draw them, the words still say it.
        let _ = self.platform.overlay.badges(&self.outlines);
        self.outlines_until = Some(now + OUTLINE_SHOWS);
    }

    fn clear_outlines(&mut self) {
        if self.outlines_until.take().is_some() {
            self.outlines.clear();
            let _ = self.platform.overlay.badges(&[]);
        }
    }

    fn submit(&mut self, plan: Plan, target: Option<WindowId>, now: Instant) {
        self.submit_for(plan, target, By::User(None), now);
    }

    fn submit_for(&mut self, plan: Plan, target: Option<WindowId>, by: By, now: Instant) {
        self.clear_outlines();
        if let By::Chain { id, alone } = by
            && !self.chain_allows(&plan, id, alone)
        {
            let line = s(strings::CHAIN_NOT_ALONE, &[]);
            self.say(line.clone());
            return self.ended(by, Stand::Failed(line), now);
        }
        trail::note("plan", || {
            let lines: Vec<String> = plan.lines.iter().map(told).collect();
            format!("{:?}: {}", plan.source, lines.join("; "))
        });
        let task = self.new_task();
        let titles: Vec<String> = plan
            .lines
            .iter()
            .map(|l| {
                self.registry
                    .manifests()
                    .get(&l.skill.0)
                    .map_or_else(String::new, |m| m.summary.clone())
            })
            .collect();
        self.tell(UiEvent::Progress {
            task,
            title: titled(titles.first().cloned().unwrap_or_default(), &by),
            steps: titles,
        });
        self.add_task(task, Job::Plan(plan), target, by, now);
    }

    /// One example of each thing Cay does without a window to work in, for a planner to copy.
    fn examples(&self) -> Vec<String> {
        // These work on what is in front, or have words of their own, as "open" does.
        const NOT: [&str; 7] = [
            "quick.", "page.", "screen.", "browser.", "memory.", "app.", "t16.",
        ];
        let all = self.registry.manifests().iter();
        all.filter(|m| !NOT.iter().any(|n| m.id.0.starts_with(n)))
            .filter(|m| self.registry.get(&m.id).is_some())
            .filter_map(|m| m.examples.first().cloned())
            // Only a command can say which account of its launcher a game opens on.
            .chain([ON_ACCOUNT.to_owned()])
            .collect()
    }

    fn start_goal(&mut self, job: Job, target: Option<WindowId>, by: By, now: Instant) {
        self.clear_outlines();
        let task = self.new_task();
        let title = titled(s(strings::PLANNING, &[]), &by);
        let steps = vec![title.clone()];
        self.tell(UiEvent::Progress { task, title, steps });
        self.add_task(task, job, target, by, now);
    }

    fn add_task(&mut self, task: TaskId, job: Job, target: Option<WindowId>, by: By, now: Instant) {
        let kind = match job {
            Job::Goal(..) => TaskKind::Loop,
            _ => TaskKind::Plain,
        };
        let by_user = matches!(by, By::User(_) | By::Chain { alone: false, .. });
        if !by_user {
            // A line of the user's own was noted as it came in.
            self.chains.apps.asked(now);
        }
        self.tasks.insert(
            task,
            Running {
                to_worker: None,
                cancel: CancelToken::new(),
                unheard: Unheard::default(),
                asked: by_user.then_some(now),
                job: Some(job),
                target,
                why: None,
                failed: None,
                waits: None,
                choice: None,
                unsure: None,
                undo: Vec::new(),
                said: Vec::new(),
                commands: Vec::new(),
                doing: String::new(),
                not_mine: false,
                did: Vec::new(),
                way: None,
                step: 0,
                declined: None,
                would: Vec::new(),
                by,
            },
        );
        self.sched_do(
            SchedCmd::Submit {
                task,
                spec: TaskSpec {
                    origin: Origin::Command,
                    kind,
                    after: None,
                },
            },
            now,
        );
    }

    fn start_undo(&mut self, task: TaskId, now: Instant) {
        if self.preview.load(Ordering::SeqCst) {
            self.say(s(strings::PREVIEW_NO_UNDO, &[]));
            return;
        }
        let Some((id, steps)) = self.undoable.take() else {
            return;
        };
        if id != task {
            return;
        }
        self.run_undo(steps, now);
    }

    fn run_undo(&mut self, steps: Vec<Undo>, now: Instant) {
        self.last_undone();
        let new = self.new_task();
        self.tell(UiEvent::Progress {
            task: new,
            title: s(strings::UNDOING, &[]),
            steps: vec![s(strings::UNDOING, &[])],
        });
        self.add_task(new, Job::Undo(steps), self.target, By::User(None), now);
    }

    /// A display change waits to be kept. With one already waiting, the way back stays the oldest:
    /// the screen before that change is the last one known to work.
    fn ask_to_keep(&mut self, task: TaskId, skill: SkillId, record: UndoRecord, now: Instant) {
        let (skill, record) = match self.keep.take() {
            Some((id, skill, record)) => {
                self.cards.retain(|c| c.id != id);
                self.tell(UiEvent::CardGone(id));
                (skill, record)
            }
            None => (skill, record),
        };
        let id = CardId(task.0.wrapping_mul(256).wrapping_add(255));
        let seconds = KEEP_DISPLAY.as_secs().to_string();
        let card = Card {
            id,
            task,
            kind: CardKind::Unknown,
            title: UserText(s(strings::KEEP_DISPLAY_TITLE, &[])),
            body: CardBody::Preview(vec![PreviewLine::Warning(s(
                strings::KEEP_DISPLAY_BODY,
                &[("seconds", &seconds)],
            ))]),
            accepts: Reply::Yes {
                verb: "keep it".into(),
                verb_hi: "rakho".into(),
            },
            number: None,
            armed_at: now,
            target_fingerprint: Fingerprint::None,
            expires: Some(now + KEEP_DISPLAY),
        };
        self.keep = Some((id, skill, record));
        self.show_card(card, now);
    }

    /// Passes a command to the scheduler and carries out what follows, in order. A command about a
    /// task that has ended is refused there and counts for nothing: a worker may still be winding
    /// down after a stop.
    fn sched_do(&mut self, cmd: SchedCmd, now: Instant) {
        let mut todo = VecDeque::from([cmd]);
        while let Some(cmd) = todo.pop_front() {
            let mut out = Vec::new();
            if self.sched.handle(cmd, now, &mut out).is_err() {
                continue;
            }
            self.sched_wake = None;
            for e in out {
                self.on_sched_event(e, now, &mut todo);
            }
        }
    }

    fn on_sched_event(&mut self, e: SchedEvent, now: Instant, todo: &mut VecDeque<SchedCmd>) {
        match e {
            SchedEvent::Start { task, step, .. } => self.spawn(task, step),
            SchedEvent::Granted {
                task,
                locks,
                reverify,
            } => {
                if let Some(w) = self.tasks.get(&task).and_then(|t| t.to_worker.as_ref()) {
                    let _ = w.send(WorkerCmd::Granted { locks, reverify });
                }
            }
            SchedEvent::Revoked { task, locks } => {
                if let Some(w) = self.tasks.get(&task).and_then(|t| t.to_worker.as_ref()) {
                    let _ = w.send(WorkerCmd::Revoked(locks));
                }
            }
            // The scheduler ends a task with its state first, and `on_state` stops the worker there.
            SchedEvent::Cancel(_) => {}
            SchedEvent::State(task, state) => self.on_state(task, state, now),
            // No "after that" is planned yet; refuse rather than guess.
            SchedEvent::AskDependency { task, .. } => todo.push_back(SchedCmd::Cancel(task)),
            // Nothing asks "keep going?" yet, so a task past its limit ends here.
            SchedEvent::AskKeepGoing(task) => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.why = Some(UserText(s(strings::ERROR_TIMEOUT, &[])));
                }
                todo.push_back(SchedCmd::TaskFailed { task });
            }
            // The tasks table is wired with memory; until then nothing comes back after a restart.
            SchedEvent::Persist(_) | SchedEvent::Forget(_) => {}
            SchedEvent::WakeAt(at) => self.sched_wake = Some(at),
        }
    }

    /// Says what a task waits for, or that it no longer does.
    fn waits(&mut self, task: TaskId, why: Option<&'static str>) {
        if let Some(t) = self.tasks.get_mut(&task)
            && t.waits != why
        {
            t.waits = why;
            self.tell(UiEvent::Waiting { task, why });
        }
    }

    fn on_state(&mut self, task: TaskId, state: TaskState, now: Instant) {
        if !matches!(
            state,
            TaskState::Done | TaskState::Failed { .. } | TaskState::Stopped
        ) {
            let why = match state {
                TaskState::WaitingYou => Some(strings::WAITING_TYPING),
                TaskState::WaitingGame => Some(strings::WAITING_GAME),
                TaskState::WaitingLocks { .. } => Some(strings::WAITING_TASK),
                // Every task is queued for a moment, so saying so would flash.
                _ => None,
            };
            return self.waits(task, why);
        }
        self.waits(task, None);
        let Some(mut t) = self.tasks.remove(&task) else {
            return;
        };
        self.tell(UiEvent::Ended(task));
        t.cancel.cancel();
        if let Some(w) = &t.to_worker {
            let _ = w.send(WorkerCmd::Cancel);
        }
        if !t.not_mine {
            self.still_wanted(now);
        }
        let idle = self.tasks.is_empty();
        if idle {
            self.platform.a11y.release();
        }
        if let Some(i) = self.cards.iter().position(|c| c.task == task) {
            let card = self.cards.remove(i);
            self.tell(UiEvent::CardGone(card.id));
            self.sync_card_state(now);
        }
        self.later.retain(|c| c.task != task);
        if self.folded.iter().any(|c| c.task == task) {
            self.folded.retain(|c| c.task != task);
            self.say_folded();
        }
        match state {
            TaskState::Done if t.not_mine => {
                self.not_mine(task, &t.by, now);
                self.ended(t.by, Stand::Done(String::new()), now);
            }
            TaskState::Done => {
                if !t.commands.is_empty() {
                    self.tell(UiEvent::Hide);
                    let way = Coord::way_of(&t, &t.commands);
                    return self.run_planned(t.commands, t.by, way, now);
                }
                let verified = t.would.is_empty() && t.unsure.is_none();
                let mut undo = std::mem::take(&mut t.undo);
                let by_user = matches!(t.by, By::User(_));
                self.take_place(task, &mut undo);
                let learned = self.learn_from(t.job.as_ref(), &undo, by_user);
                // An end Cay is not sure of teaches nothing.
                let learned = if verified && self.learn_goal(&mut t) {
                    Some(s(strings::LEARNED_WAY, &[]))
                } else {
                    learned
                };
                let line = if t.would.is_empty() {
                    t.said.extend(t.unsure.take().map(|u| u.0));
                    if t.said.is_empty() {
                        t.said.push(s(strings::DONE_GENERIC, &[]));
                    }
                    t.said.extend(learned);
                    sentences(&t.said)
                } else {
                    s(strings::PREVIEWED, &[("steps", &t.would.join("; "))])
                };
                if let Some(Job::Plan(plan)) = &t.job
                    && quick::is_show(plan)
                {
                    self.outlines_until = Some(now + OUTLINE_SHOWS);
                }
                if !t.would.is_empty() && matches!(t.by, By::User(_)) {
                    // Only a command that did something can go in a routine.
                    t.by = By::User(None);
                }
                self.tell(if self.ends_unseen(&t) {
                    UiEvent::Quiet(task)
                } else {
                    UiEvent::Done {
                        task,
                        line: line.clone(),
                        undo: !undo.is_empty(),
                    }
                });
                if verified {
                    self.cue(Cue::Done);
                }
                if let Some(Undo { skill, record, .. }) = undo
                    .iter()
                    .find(|u| matches!(u.record, UndoRecord::Topology(_)))
                {
                    self.ask_to_keep(task, skill.clone(), record.clone(), now);
                }
                self.undoable = (!undo.is_empty()).then_some((task, undo));
                self.undoable_at = Some(now);
                self.note_last(&t, &line, false, now);
                self.ended(t.by, Stand::Done(line), now);
            }
            TaskState::Failed { .. }
                if t.choice.is_some() && matches!(t.job, Some(Job::Plan(_))) =>
            {
                // The progress line goes; the question takes its place.
                self.tell(UiEvent::Hide);
                if let (Some((line, choice)), Some(Job::Plan(plan))) = (t.choice, t.job) {
                    self.ask_choice(choice, line, plan, t.target, t.by, now);
                }
            }
            TaskState::Failed { why } => {
                let details = details(&t, why, &self.registry);
                let line = match why {
                    FailWhy::StepFailed | FailWhy::MayHaveRun => t
                        .why
                        .take()
                        .map_or_else(|| s(strings::ERROR_TIMEOUT, &[]), |u| u.0),
                    FailWhy::StepTimedOut => s(strings::ERROR_TIMEOUT, &[]),
                };
                let line = self
                    .stopped_halfway(task, &mut t, now)
                    .map_or(line.clone(), |did| {
                        s(strings::STOPPED_HALFWAY, &[("did", &did), ("why", &line)])
                    });
                if self.ends_unseen(&t) {
                    self.tell(UiEvent::Quiet(task));
                } else {
                    let first = self
                        .last_error
                        .replace((line.clone(), details.clone()))
                        .is_none();
                    if first {
                        self.show_tray();
                    }
                    self.tell(UiEvent::Details(details));
                    self.tell(UiEvent::Error { line: line.clone() });
                }
                self.note_last(&t, &line, true, now);
                self.ended(t.by, Stand::Failed(line), now);
            }
            TaskState::Stopped if !self.stopping => {
                let did = self.stopped_halfway(task, &mut t, now);
                self.note_last(&t, &s(strings::NOT_DONE, &[]), true, now);
                self.ended(t.by, Stand::Failed(s(strings::NOT_DONE, &[])), now);
                if let Some(line) = t.declined.take() {
                    let line = did.map_or(line.clone(), |did| format!("{did}. {line}"));
                    self.tell(UiEvent::Done {
                        task,
                        line,
                        undo: false,
                    });
                }
            }
            _ => self.note_last(&t, &s(strings::NOT_DONE, &[]), true, now),
        }
        if idle {
            self.memory.rest();
        }
    }

    /// What a task that stopped early had done, which can be undone like a finished one's steps.
    fn stopped_halfway(&mut self, task: TaskId, t: &mut Running, now: Instant) -> Option<String> {
        if !t.undo.is_empty() {
            self.undoable = Some((task, std::mem::take(&mut t.undo)));
            self.undoable_at = Some(now);
        }
        (!t.said.is_empty()).then(|| t.said.join(". "))
    }

    fn spawn(&mut self, task: TaskId, step: usize) {
        let Some(t) = self.tasks.get_mut(&task) else {
            return;
        };
        let Some(job) = t.job.clone() else {
            return;
        };
        let (to_worker, from_coord) = mpsc::channel();
        t.to_worker = Some(to_worker);
        worker::spawn(worker::Spawn {
            task,
            step,
            job,
            platform: self.platform.clone(),
            registry: self.registry.clone(),
            screens: self.screens.clone(),
            memory: self.memory.clone(),
            preview: self.preview.clone(),
            target: t.target,
            cancel: t.cancel.clone(),
            unheard: t.unheard.clone(),
            to_coord: self.to_coord.clone(),
            from_coord,
        });
    }

    /// The channel the workers' events arrive on.
    pub fn task_events(&self) -> Receiver<TaskEvent> {
        self.task_events.clone()
    }

    pub fn machine_phase(&self) -> Phase {
        self.machine.phase()
    }

    pub fn has_card(&self, id: CardId) -> bool {
        self.cards.iter().any(|c| c.id == id)
    }

    pub fn quitting(&self) -> bool {
        self.quit
    }
}

/// What the user asked for as a task of its own: the words, and the step a planner takes over.
fn goal(text: &str) -> Plan {
    Plan {
        source: PlanSource::L0,
        transcript: transcript(text),
        lines: vec![PlanLine {
            skill: SkillId("t16.step".into()),
            args: Args::default(),
            refs: Vec::new(),
        }],
        list_version: None,
        wants_draft: false,
    }
}

/// What each step said, as sentences of one line.
fn sentences(said: &[String]) -> String {
    let mut out = String::new();
    for line in said.iter().map(|l| l.trim()) {
        if !out.is_empty() {
            let ended = out.ends_with(['.', '!', '?', '…', '।']);
            out.push_str(if ended { " " } else { ". " });
        }
        out.push_str(line);
    }
    out
}

fn transcript(text: &str) -> Transcript {
    Transcript {
        words: text
            .split_whitespace()
            .map(|w| Word {
                w: w.to_string(),
                t0: None,
                t1: None,
            })
            .collect(),
        script_share: 1.0,
        utt_id: 0,
    }
}

#[cfg(test)]
mod chain_tests;
#[cfg(test)]
mod tests;

/// What the island is told, for the debug log.
fn trail_of(e: &UiEvent) {
    trail::note("island", || {
        let said = match e {
            UiEvent::Thinking { transcript } => transcript.clone(),
            UiEvent::Card(c) => c.title.0.clone(),
            UiEvent::Note(line) | UiEvent::Done { line, .. } | UiEvent::Error { line } => {
                line.clone()
            }
            UiEvent::Progress { title, steps, .. } => format!("{title}: {}", steps.join(", ")),
            UiEvent::Waiting { why, .. } => why.unwrap_or("nothing").to_owned(),
            UiEvent::Details(d) => d.code.clone(),
            _ => String::new(),
        };
        format!("{e:?} {said}")
    });
}

/// A step and what it was given, for the debug log.
fn told(line: &PlanLine) -> String {
    let args = line.args.0.iter().map(|(name, arg)| {
        let value = match arg.value() {
            ArgValue::Text(t) | ArgValue::Alias(_, t) => format!("{t:?}"),
            other => format!("{other:?}"),
        };
        format!("{name} = {value}")
    });
    format!("{}({})", line.skill.0, args.collect::<Vec<_>>().join(", "))
}

/// How loud each tenth of a second was, and when sound began, for the debug log.
fn loudness(samples: &[i16]) -> String {
    let rms = |c: &[i16]| {
        let sum: f64 = c.iter().map(|&s| f64::from(s).powi(2)).sum();
        (sum / c.len() as f64).sqrt() as u32
    };
    let levels: Vec<u32> = samples.chunks(SAMPLE_RATE / 10).map(rms).collect();
    let first = samples.iter().position(|s| s.unsigned_abs() > 2);
    format!(
        "{} ms, first sound at {:?} ms, level each 100 ms {levels:?}",
        samples.len() * 1000 / SAMPLE_RATE,
        first.map(|at| at * 1000 / SAMPLE_RATE),
    )
}
