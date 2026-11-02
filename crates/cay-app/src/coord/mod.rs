//! The coordinator: the one thread that joins the hotkey machine, the rules router, the scheduler,
//! the workers and the island (docs/architecture.md, "Coordinator"). It owns all of their state and
//! talks to everything else through channels, and it waits only in `select!`, so with nothing to do
//! it never wakes.

pub mod models;
mod worker;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cay_core::exec::gate::{ARM_DELAY, Answer, Press, ReplyEffect, on_reply};
use cay_core::exec::step::{CardAnswer, TaskEvent, WorkerCmd};
use cay_core::input::{HotkeyMachine, Input, Output, Phase, SESSION_SILENCE_DEFAULT};
use cay_core::model::Line as ModelLine;
use cay_core::router::alias::Aliases;
use cay_core::router::l0::reply::Reply as Heard;
use cay_core::router::l0::{Context, L0Result, Rules, route};
use cay_core::sched::{
    FailWhy, Origin, SchedCmd, SchedEvent, Scheduler, TYPING_QUIET, TaskKind, TaskSpec, TaskState,
};
use cay_core::skills::SkillRegistry;
use cay_platform::{
    Anchor, Chord, Cue, HotkeyEvent, HotkeyId, Key, Mods, Platform, WindowEvent, WindowId,
};
use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::ids::{CardId, SkillId, TaskId};
use cay_skill_api::lock::Lock;
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{CancelToken, MemoryView, PreviewLine, UndoRecord, Verified};
use cay_skill_api::text::{Transcript, UserText, Word};
use crossbeam_channel::{Receiver, Sender, after, never, select, unbounded};

use self::models::{FromModels, Link, ModelSetup, RouteAsk, Routed, ToModels};
use self::worker::Job;
use crate::island::{UiCommand, UiEvent};
use crate::strings::{self, s};

/// Input this soon after the island's own or the hotkey's is the same gesture, such as Enter coming
/// up, not the user typing elsewhere (est.).
const ISLAND_GESTURE: Duration = Duration::from_millis(300);

/// How long a display change waits for "keep it" before it goes back by itself, since the change may
/// have left the user with no screen to answer on.
const KEEP_DISPLAY: Duration = Duration::from_secs(15);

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
    /// The island's own window, which is never the window to go back to.
    pub own_window: Option<WindowId>,
    pub hotkey: Chord,
    pub stop: Chord,
    /// The model path. Without it (no data folder), only rule commands run.
    pub models: Option<ModelSetup>,
}

/// A task the scheduler knows about, with what its worker told us.
struct Running {
    to_worker: Option<mpsc::Sender<WorkerCmd>>,
    cancel: CancelToken,
    job: Option<Job>,
    /// The window its command was given in, whenever it gets to start.
    target: Option<WindowId>,
    /// The sentence for a failed step.
    why: Option<UserText>,
    /// The line for a verify that could not confirm.
    unsure: Option<UserText>,
    undo: Option<(SkillId, UndoRecord)>,
    /// The line to show if the task ends stopped: set when the user declined its card.
    declined: Option<String>,
}

pub struct Coord {
    platform: Arc<Platform>,
    registry: Arc<SkillRegistry>,
    rules: Rules,
    aliases: Aliases,
    memory: Arc<dyn MemoryView>,
    ui: UiLink,
    commands: Receiver<UiCommand>,
    own_window: Option<WindowId>,
    machine: HotkeyMachine,
    sched: Scheduler,
    sched_wake: Option<Instant>,
    main_id: Option<HotkeyId>,
    stop_id: Option<HotkeyId>,
    esc_id: Option<HotkeyId>,
    /// Register failed for this capture, so it is not tried again until the next one.
    esc_refused: bool,
    hotkeys: Receiver<HotkeyEvent>,
    windows: Receiver<WindowEvent>,
    to_coord: mpsc::Sender<TaskEvent>,
    task_events: Receiver<TaskEvent>,
    tasks: HashMap<TaskId, Running>,
    /// The finished task the island may still offer Undo for.
    undoable: Option<(TaskId, SkillId, UndoRecord)>,
    /// The card asking to keep a display change, and how to go back if nobody answers it. Its own
    /// record, since a later task replaces `undoable`.
    keep: Option<(CardId, SkillId, UndoRecord)>,
    next_task: u32,
    cards: Vec<Card>,
    /// When a card's number last changed: a reply begun before that may mean another card.
    numbers_changed: Option<Instant>,
    target: Option<WindowId>,
    last_island_input: Option<Instant>,
    stopping: bool,
    quit: bool,
    models: Option<Link>,
    /// Commands the model thread is routing, each with the window it was given over; a result for any
    /// other was taken back.
    routing: HashMap<u64, Option<WindowId>>,
    next_route: u64,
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
            .filter(|f| Some(*f) != w.own_window);
        let sched = Scheduler::new();
        let models = w.models.and_then(|m| {
            models::start(
                m,
                w.platform.clone(),
                w.registry.clone(),
                sched.model_grant(),
            )
        });
        let mut c = Coord {
            platform: w.platform,
            registry: w.registry,
            rules: w.rules,
            aliases: w.aliases,
            memory: w.memory,
            ui: w.ui,
            commands: w.commands,
            own_window: w.own_window,
            machine: HotkeyMachine::new(SESSION_SILENCE_DEFAULT),
            sched,
            sched_wake: None,
            main_id: None,
            stop_id: None,
            esc_id: None,
            esc_refused: false,
            hotkeys,
            windows,
            to_coord,
            task_events,
            tasks: HashMap::new(),
            undoable: None,
            keep: None,
            next_task: 1,
            cards: Vec::new(),
            numbers_changed: None,
            target,
            last_island_input: None,
            stopping: false,
            quit: false,
            models,
            routing: HashMap::new(),
            next_route: 1,
        };
        c.main_id = c.register(w.hotkey);
        c.stop_id = c.register(w.stop);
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
        [self.machine.next_wake(), self.sched_wake, cards]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn on_timer(&mut self, now: Instant) {
        let expired: Vec<CardId> = self
            .cards
            .iter()
            .filter(|c| c.expires.is_some_and(|e| now >= e))
            .map(|c| c.id)
            .collect();
        for id in expired {
            self.answer_card(id, CardAnswer::Declined, now);
        }
        self.machine_step(Input::Tick, now);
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
        self.machine_step(input, now);
    }

    /// The hotkey backend has gone, so no release will ever arrive: treat every key as released.
    pub fn on_hotkeys_gone(&mut self, now: Instant) {
        self.platform.input.release_all();
        if matches!(self.machine.phase(), Phase::Pressed | Phase::Holding) {
            self.machine_step(Input::HotkeyUp, now);
        }
        self.main_id = None;
        self.stop_id = None;
        self.esc_id = None;
        self.sync_esc();
    }

    pub fn on_window(&mut self, e: WindowEvent, _now: Instant) {
        if let WindowEvent::FocusChanged(w) = e
            && Some(w) != self.own_window
        {
            self.target = Some(w);
            self.tell(UiEvent::Anchor(Anchor::MonitorOf(w)));
        }
    }

    pub fn on_ui(&mut self, c: UiCommand, now: Instant) {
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
            UiCommand::TextBoxClosed { esc } => {
                let input = if esc { Input::Esc } else { Input::FocusLost };
                self.machine_step(input, now);
            }
            UiCommand::ListeningToTyping => self.machine_step(Input::Esc, now),
            UiCommand::CancelThinking => {
                for (id, _) in self.routing.drain() {
                    if let Some(link) = &self.models {
                        let _ = link.tx.send(ToModels::Cancel(id));
                    }
                }
            }
            UiCommand::Undo(task) => self.start_undo(task, now),
            UiCommand::Stop => self.machine_step(Input::StopDown, now),
            UiCommand::ReleaseFocus => {
                if let Some(w) = self.target {
                    // The window may have closed; focus then stays where Windows puts it.
                    let _ = self.platform.windows.bring_forward(w);
                }
            }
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
                let Some(target) = self.routing.remove(&id) else {
                    return;
                };
                let line = match result {
                    // Focus may have moved while it was routed; the command meant the window it began over.
                    Routed::Plan(plan) => return self.submit(plan, target, now),
                    Routed::Cancelled => return,
                    Routed::NoSkill => strings::ERROR_NO_SKILL,
                    Routed::NotUnderstood => strings::MISHEARD,
                    Routed::TooSlow => strings::ERROR_TIMEOUT,
                    Routed::Unavailable => strings::ERROR_MODELS_UNAVAILABLE,
                };
                self.say(s(line, &[]));
            }
            FromModels::Show(line) => {
                let key = match line {
                    ModelLine::GpuBusy => strings::STATUS_GPU_TIER2,
                    ModelLine::SlowerMode => strings::STATUS_GPU_BUSY,
                    ModelLine::MemoryLimit => strings::STATUS_MEMORY_LIMIT,
                    ModelLine::NotInstalled(_) => return,
                };
                self.tell(UiEvent::Note(s(key, &[])));
            }
            FromModels::State(_) => {}
        }
    }

    pub fn on_task(&mut self, e: TaskEvent, now: Instant) {
        match e {
            TaskEvent::Sched(cmd) => {
                if matches!(&cmd, SchedCmd::NeedLocks { locks, .. } | SchedCmd::CardConfirmed { locks, .. } if locks.contains(&Lock::Input))
                {
                    self.note_user_input(now);
                }
                self.sched_do(cmd, now);
            }
            TaskEvent::Card(card) => {
                if self.stopping_task(card.task) {
                    return;
                }
                self.show_card(*card, now);
            }
            TaskEvent::Changed { why, .. } => self.tell(UiEvent::Note(why.0)),
            TaskEvent::Verified {
                task,
                line,
                verified,
            } => {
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
            } => {
                let skill = self.tasks.get(&task).and_then(|t| match &t.job {
                    Some(Job::Plan(plan)) => plan.lines.get(line).map(|l| l.skill.clone()),
                    _ => None,
                });
                if let (true, Some(skill), Some(t)) = (offer, skill, self.tasks.get_mut(&task)) {
                    t.undo = Some((skill, undo));
                }
            }
            TaskEvent::Failed { task, why, .. } | TaskEvent::Asked { task, why, .. } => {
                if let Some(t) = self.tasks.get_mut(&task) {
                    t.why = Some(why);
                }
            }
        }
    }

    /// Whether this worker's task has already ended; what it says now counts for nothing.
    fn stopping_task(&self, task: TaskId) -> bool {
        !self.tasks.contains_key(&task)
    }

    fn tell(&self, e: UiEvent) {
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
                    Output::StartCapture { .. } => {
                        // The microphone opens with the speech path. Over a card no listening island
                        // shows: the card stays, and a tap gives it focus.
                        self.esc_refused = false;
                        self.to_models(ToModels::Press);
                        if self.cards.is_empty() {
                            self.tell(UiEvent::Listening { session: false });
                        }
                    }
                    Output::StopCapture => self.tell(UiEvent::ListeningEnded),
                    Output::OpenTextBox => self.tell(UiEvent::OpenTextBox),
                    Output::FocusIsland => self.tell(UiEvent::FocusIsland),
                    Output::StartSession => {
                        self.esc_refused = false;
                        self.to_models(ToModels::Press);
                        self.tell(UiEvent::Listening { session: true });
                    }
                    Output::Finalise(u) => {
                        self.tell(UiEvent::ListeningEnded);
                        // No speech engine yet: every utterance's final is an empty one, now.
                        queue.push_back(Input::FinalTranscript(u.utt));
                    }
                    Output::Route(_) => self.say_models_unavailable(),
                    // The island sends the text with its Enter.
                    Output::RouteTyped => {}
                    Output::StopAll => self.stop_all(now),
                }
            }
            self.sync_esc();
        }
    }

    /// Esc is a hotkey only while the listening island shows, and is freed the moment it closes.
    fn sync_esc(&mut self) {
        let listening = self.main_id.is_some()
            && matches!(
                self.machine.phase(),
                Phase::Pressed | Phase::Holding | Phase::Session
            )
            && self.cards.is_empty();
        if listening && self.esc_id.is_none() && !self.esc_refused {
            let esc = Chord {
                mods: Mods::default(),
                key: Key::Escape,
            };
            match self.platform.hotkeys.register(esc) {
                Ok(id) => self.esc_id = Some(id),
                // Another app holds Esc: the capture still ends by its release or the hotkey.
                Err(_) => self.esc_refused = true,
            }
        } else if !listening && let Some(id) = self.esc_id.take() {
            self.platform.hotkeys.unregister(id);
        }
    }

    /// Every worker is told first, since both calls after it can wait: `release_all` behind a
    /// worker's `SendInput`, the cue on the audio device.
    fn stop_all(&mut self, now: Instant) {
        self.routing.clear();
        self.to_models(ToModels::StopAll);
        self.stopping = true;
        self.sched_do(SchedCmd::StopAll, now);
        self.stopping = false;
        self.platform.input.release_all();
        self.platform.audio.play_cue(Cue::Stop);
        self.cards.clear();
        self.sync_card_state(now);
        self.tell(UiEvent::Stopped);
        // A stop may be all a user with a blank screen can still do.
        if let Some((_, skill, record)) = self.keep.take() {
            self.run_undo(skill, record, now);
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
    fn route_model(&mut self, text: &str) {
        let Some(link) = &self.models else {
            self.say_models_unavailable();
            return;
        };
        let id = self.next_route;
        let ask = RouteAsk {
            id,
            transcript: transcript(text),
            locks: self.sched.model_grant(),
        };
        if link.tx.send(ToModels::Route(ask)).is_ok() {
            self.next_route += 1;
            self.routing.insert(id, self.target);
        } else {
            self.say_models_unavailable();
        }
    }

    /// A typed line: the rules decide it. Its first key's time is when it started, which is what a
    /// card's arm delay is measured against.
    fn on_line(&mut self, text: &str, started: Instant, to_cards: bool, now: Instant) {
        if !to_cards {
            // Enter while the machine is still counting a tap's double-tap window is ignored there,
            // and the line is routed all the same.
            self.machine_step(Input::Enter, now);
        }
        let transcript = transcript(text);
        let ctx = Context {
            list_pending: self
                .cards
                .iter()
                .any(|c| matches!(c.accepts, Reply::Number(_))),
            ..Context::default()
        };
        match route(&transcript, &self.rules, &self.aliases, &ctx) {
            L0Result::Plan(plan) => self.submit(plan, self.target, now),
            L0Result::Reply(reply) => self.on_reply_line(text, reply, started, to_cards, now),
            L0Result::ListPick(n) => {
                self.on_reply_line(text, Heard::Number(n), started, to_cards, now)
            }
            L0Result::Badge(_) | L0Result::Miss => {
                // The text box left the island thinking, and what comes back goes under a card.
                if !to_cards && !self.cards.is_empty() {
                    self.tell(UiEvent::Hide);
                }
                self.route_model(text);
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
            if self.cards.is_empty() {
                self.route_model(text);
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
                self.tell(UiEvent::Note(s(
                    strings::CARD_NEEDS,
                    &[("reply", &needed.unwrap_or_default())],
                )));
            }
            ReplyEffect::NoSuchCard(n) => {
                self.tell(UiEvent::Note(s(strings::NO_CARD, &[("n", &n.to_string())])));
            }
            ReplyEffect::NotAReply => self.say_models_unavailable(),
            // Nothing the executor shows yet takes a pick; a question's worker will.
            ReplyEffect::Ignore | ReplyEffect::Pick(..) => {}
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
                self.run_undo(skill, record, now);
            }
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
        match self.cards.iter_mut().find(|c| c.id == card.id) {
            Some(c) => *c = card.clone(),
            None => self.cards.push(card.clone()),
        }
        if self.cards.len() >= 2 {
            self.number_cards(now);
        } else {
            self.tell(UiEvent::Card(Box::new(card)));
        }
        self.sync_card_state(now);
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
        let question = self
            .cards
            .iter()
            .any(|c| matches!(c.accepts, Reply::Number(_)));
        self.to_models(ToModels::Cards { pending: any });
        self.machine_step(Input::CardPending(any), now);
        self.machine_step(Input::QuestionOpen(question), now);
    }

    fn new_task(&mut self) -> TaskId {
        let id = TaskId(self.next_task);
        self.next_task += 1;
        id
    }

    fn submit(&mut self, plan: Plan, target: Option<WindowId>, now: Instant) {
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
            title: titles.first().cloned().unwrap_or_default(),
            steps: titles,
        });
        self.add_task(task, Job::Plan(plan), target, now);
    }

    fn add_task(&mut self, task: TaskId, job: Job, target: Option<WindowId>, now: Instant) {
        self.tasks.insert(
            task,
            Running {
                to_worker: None,
                cancel: CancelToken::new(),
                job: Some(job),
                target,
                why: None,
                unsure: None,
                undo: None,
                declined: None,
            },
        );
        self.sched_do(
            SchedCmd::Submit {
                task,
                spec: TaskSpec {
                    origin: Origin::Command,
                    kind: TaskKind::Plain,
                    after: None,
                },
            },
            now,
        );
    }

    fn start_undo(&mut self, task: TaskId, now: Instant) {
        let Some((id, skill, record)) = self.undoable.take() else {
            return;
        };
        if id != task {
            return;
        }
        self.run_undo(skill, record, now);
    }

    fn run_undo(&mut self, skill: SkillId, record: UndoRecord, now: Instant) {
        let new = self.new_task();
        self.tell(UiEvent::Progress {
            task: new,
            title: s(strings::UNDOING, &[]),
            steps: vec![s(strings::UNDOING, &[])],
        });
        self.add_task(new, Job::Undo(skill, record), self.target, now);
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

    fn on_state(&mut self, task: TaskId, state: TaskState, now: Instant) {
        if !matches!(
            state,
            TaskState::Done | TaskState::Failed { .. } | TaskState::Stopped
        ) {
            return;
        }
        let Some(mut t) = self.tasks.remove(&task) else {
            return;
        };
        t.cancel.cancel();
        if let Some(w) = &t.to_worker {
            let _ = w.send(WorkerCmd::Cancel);
        }
        if let Some(i) = self.cards.iter().position(|c| c.task == task) {
            let card = self.cards.remove(i);
            self.tell(UiEvent::CardGone(card.id));
            self.sync_card_state(now);
        }
        match state {
            TaskState::Done => {
                let undo = t.undo.take();
                let line = t
                    .unsure
                    .take()
                    .map_or_else(|| s(strings::DONE_GENERIC, &[]), |u| u.0);
                self.tell(UiEvent::Done {
                    task,
                    line,
                    undo: undo.is_some(),
                });
                if let Some((skill, record @ UndoRecord::Topology(_))) = &undo {
                    self.ask_to_keep(task, skill.clone(), record.clone(), now);
                }
                self.undoable = undo.map(|(skill, record)| (task, skill, record));
            }
            TaskState::Failed { why } => {
                let line = match why {
                    FailWhy::StepFailed | FailWhy::MayHaveRun => t
                        .why
                        .take()
                        .map_or_else(|| s(strings::ERROR_TIMEOUT, &[]), |u| u.0),
                    FailWhy::StepTimedOut => s(strings::ERROR_TIMEOUT, &[]),
                };
                self.tell(UiEvent::Error { line });
            }
            TaskState::Stopped if !self.stopping => {
                if let Some(line) = t.declined.take() {
                    self.tell(UiEvent::Done {
                        task,
                        line,
                        undo: false,
                    });
                }
            }
            _ => {}
        }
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
            memory: self.memory.clone(),
            target: t.target,
            cancel: t.cancel.clone(),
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

fn chord_name(c: Chord) -> String {
    let mut parts = Vec::new();
    for (on, name) in [
        (c.mods.ctrl, "Ctrl"),
        (c.mods.alt, "Alt"),
        (c.mods.shift, "Shift"),
        (c.mods.win, "Win"),
    ] {
        if on {
            parts.push(name.to_string());
        }
    }
    parts.push(match c.key {
        Key::Char(k) => k.to_uppercase().to_string(),
        Key::F(n) => format!("F{n}"),
        other => format!("{other:?}"),
    });
    parts.join("+")
}

#[cfg(test)]
mod tests;
