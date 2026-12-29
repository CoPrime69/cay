use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cay_core::router::alias::Aliases;
use cay_core::router::l0::Rules;
use cay_core::router::normalise::Lexicon;
use cay_core::sched::TYPING_QUIET;
use cay_core::skills::SkillRegistry;
use cay_platform::fakes::{self, Fakes};
use cay_platform::{
    Chord, Cue, HotkeyEvent, HotkeyId, Key, Mods, Platform, Secret, WindowEvent, WindowId,
};
use cay_skill_api::args::Args;
use cay_skill_api::card::{CardKind, Fingerprint, Reply};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{AliasId, CardId, TaskId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::{Manifest, ManifestSet};
use cay_skill_api::memory::Learn;
use cay_skill_api::skill::{
    Ctx, MemoryView, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, TargetDesc,
    UndoRecord, Verified,
};
use cay_skill_api::text::UserText;
use crossbeam_channel::{Receiver, Sender, unbounded};

use super::*;
use crate::island::{UiCommand, UiEvent};
use crate::settings::Which;

const ARM: Duration = cay_core::exec::gate::ARM_DELAY;
const WAIT: Duration = Duration::from_secs(10);

const HOTKEY: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: true,
        shift: false,
        win: false,
    },
    key: Key::Space,
};
const STOP: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: true,
        shift: true,
        win: false,
    },
    key: Key::Backspace,
};
const ESC: Chord = Chord {
    mods: Mods {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    },
    key: Key::Escape,
};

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

/// A skill the tests script: what it says it would do, and a count of how often it acts.
struct Probe {
    toml: String,
    manifest: Manifest,
    class: ActionClass,
    locks: Vec<Lock>,
    verified: Verified,
    fail: Option<&'static str>,
    undo: Option<UndoRecord>,
    runs: Arc<AtomicUsize>,
    undone: Arc<AtomicUsize>,
    /// While this is locked, `run` waits; it stops early if cancelled.
    gate: Option<Arc<Mutex<()>>>,
}

impl Probe {
    fn new(toml: &str, class: ActionClass) -> Probe {
        Probe {
            toml: toml.to_string(),
            manifest: Manifest::from_toml(toml).unwrap(),
            class,
            locks: Vec::new(),
            verified: Verified::Yes,
            fail: None,
            undo: None,
            runs: Arc::default(),
            undone: Arc::default(),
            gate: None,
        }
    }
}

fn hash(ctx: &Ctx, s: &str) -> [u8; 32] {
    ctx.platform.crypto.sha256(&mut s.as_bytes()).unwrap()
}

impl Skill for Probe {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    fn check(&self, _: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let target = (self.class == ActionClass::ExternalSend).then(|| Fingerprint::Chat {
            channel: "WhatsApp".into(),
            recipient_hash: hash(ctx, "Mom"),
            account_hash: hash(ctx, "college"),
            compose_empty: true,
        });
        Ok(Precheck {
            looked_at: None,
            ok: true,
            warnings: Vec::new(),
            locks: self.locks.clone(),
            sizes: None,
            needs_foreground: false,
            target,
        })
    }
    fn preview(&self, _: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let send = self.class == ActionClass::ExternalSend;
        Ok(Preview {
            title: UserText("Probe".into()),
            lines: vec![PreviewLine::Kv("Thing".into(), "x".into())],
            full_text: send.then(|| UserText("on my way".into())),
            target: send.then(|| TargetDesc {
                channel: "WhatsApp".into(),
                recipient: "Mom".into(),
                account: "college".into(),
            }),
            class: self.class,
        })
    }
    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        if let Some(gate) = &self.gate {
            while gate.try_lock().is_err() {
                if ctx.cancel.is_cancelled() {
                    return Err(SkillError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        self.runs.fetch_add(1, Ordering::SeqCst);
        if let Some(why) = self.fail {
            return Err(SkillError::Precondition(UserText(why.into())));
        }
        Ok(Outcome {
            summary: UserText("did it".into()),
            output: None,
            undo: self.undo.clone(),
            verify_hint: None,
        })
    }
    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(self.verified.clone())
    }
    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        self.undone.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

const READ: &str = r#"
id = "t.read"
short = "r"
summary = "Read it"
examples = ["read now"]
phrases = ["read now"]
route = "skill"
side_effect = "read"
[verify]
kind = "custom"
"#;

const FOREGROUND: &str = r#"
id = "t.front"
short = "f"
summary = "Bring it"
examples = ["front now"]
phrases = ["front now"]
route = "skill"
side_effect = "read"
locks = ["input"]
needs_foreground = true
[verify]
kind = "custom"
"#;

const WRITE: &str = r#"
id = "t.write"
short = "w"
summary = "Write it"
examples = ["write now"]
phrases = ["write now"]
route = "skill"
side_effect = "local_write"
undo = "custom"
[verify]
kind = "custom"
"#;

const DELETE: &str = r#"
id = "t.delete"
short = "d"
summary = "Delete it"
examples = ["delete now"]
phrases = ["delete now"]
route = "skill"
side_effect = "destructive"
[verify]
kind = "custom"
"#;

const SEND: &str = r#"
id = "t.send"
short = "s"
summary = "Send it"
examples = ["message Mom"]
patterns = ["message {to}"]
route = "skill"
side_effect = "external_send"
drafts = false
[args]
to = { kind = "span", description = "who" }
[verify]
kind = "custom"
"#;

struct H {
    c: Coord,
    f: Fakes,
    ui: Receiver<UiEvent>,
    _cmd: Sender<UiCommand>,
    events: Vec<UiEvent>,
    now: Instant,
    main: HotkeyId,
    stop: HotkeyId,
}

fn start(skills: Vec<Probe>) -> H {
    start_with(skills, |_| {})
}

fn start_with(skills: Vec<Probe>, prepare: impl FnOnce(&mut Platform)) -> H {
    let (mut platform, f) = fakes::platform();
    prepare(&mut platform);
    let manifests = skills
        .iter()
        .map(|p| Manifest::from_toml(&p.toml).unwrap())
        .collect();
    let set = ManifestSet::new(manifests).unwrap();
    let objects = skills
        .into_iter()
        .map(|p| Arc::new(p) as Arc<dyn Skill>)
        .collect();
    let rules = Rules::new(&set, Lexicon::default());
    let reg = SkillRegistry::new(objects, set).ok().unwrap();
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let (ui_tx, ui) = unbounded();
    let (_cmd, cmd_rx) = unbounded();
    let c = Coord::new(Wiring {
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches: Switches {
            one_command: true,
            ..Default::default()
        },
        data: None,
        platform: Arc::new(platform),
        registry: Arc::new(reg),
        rules,
        aliases,
        memory: Arc::new(NoMemory),
        ui: UiLink {
            events: ui_tx,
            wake: Box::new(|| {}),
        },
        commands: cmd_rx,
        locked: false,
        own_windows: vec![WindowId(99)],
        hotkey: HOTKEY,
        stop: STOP,
        mic: None,
        not_games: Vec::new(),
        models: None,
    });
    let reg = f.hotkeys.state().registered.clone();
    let id = |ch: Chord| reg.iter().find(|(_, c)| *c == ch).map(|(i, _)| *i);
    let (main, stop) = (id(HOTKEY).expect("hotkey"), id(STOP).expect("stop"));
    H {
        c,
        f,
        ui,
        _cmd,
        events: Vec::new(),
        now: Instant::now(),
        main,
        stop,
    }
}

impl H {
    fn tick(&mut self, d: Duration) {
        self.now += d;
    }

    fn collect(&mut self) {
        self.events.extend(self.ui.try_iter());
    }

    fn line(&mut self, text: &str) {
        let (now, cmd) = (
            self.now,
            UiCommand::Line {
                text: text.into(),
                started: self.now,
                at: self.now,
                to_cards: false,
            },
        );
        self.c.on_ui(cmd, now);
        self.collect();
    }

    fn reply(&mut self, text: &str, started: Instant) {
        let now = self.now;
        self.c.on_ui(
            UiCommand::Line {
                text: text.into(),
                started,
                at: now,
                to_cards: true,
            },
            now,
        );
        self.collect();
    }

    fn press(&mut self, card: CardId, full: bool) {
        let now = self.now;
        self.c.on_ui(
            UiCommand::Press {
                card,
                at: now,
                held_when_shown: false,
                full_text_shown: full,
            },
            now,
        );
        self.collect();
    }

    /// Handles what the workers send until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&[UiEvent]) -> bool) {
        let limit = Instant::now() + WAIT;
        while !done(&self.events) {
            assert!(Instant::now() < limit, "no {what}: {:?}", self.events);
            if let Ok(e) = self.c.task_events().recv_timeout(Duration::from_millis(20)) {
                self.now = self.now.max(Instant::now());
                let now = self.now;
                self.c.on_task(e, now);
            }
            self.collect();
        }
    }

    fn card(&mut self) -> Card {
        self.until("card", |ev| {
            ev.iter().any(|e| matches!(e, UiEvent::Card(_)))
        });
        let i = self
            .events
            .iter()
            .rposition(|e| matches!(e, UiEvent::Card(_)))
            .unwrap();
        let UiEvent::Card(c) = self.events.remove(i) else {
            unreachable!()
        };
        *c
    }

    fn down(&mut self, id: HotkeyId) {
        let now = self.now;
        self.c.on_hotkey(HotkeyEvent::Down(id), now);
        self.collect();
    }

    fn up(&mut self, id: HotkeyId) {
        let now = self.now;
        self.c.on_hotkey(HotkeyEvent::Up(id), now);
        self.collect();
    }

    fn timer(&mut self) {
        let now = self.now;
        self.c.on_timer(now);
        self.collect();
    }

    /// Gives the harness a model path with nothing behind it, so a press really opens the fake mic.
    fn hearing(&mut self) {
        let (tx, _) = crossbeam_channel::unbounded();
        let (_, rx) = crossbeam_channel::unbounded();
        self.c.models = Some(Link {
            tx,
            rx,
            thread: std::thread::spawn(|| {}),
        });
    }

    /// Into the text box the way the island does it, from listening.
    fn go_typing(&mut self) {
        self.hearing();
        self.down(self.main);
        let now = self.now;
        self.c.on_ui(UiCommand::ListeningToTyping, now);
        self.collect();
        assert_eq!(self.c.machine_phase(), Phase::Typing);
    }

    fn esc_id(&self) -> Option<HotkeyId> {
        let reg = self.f.hotkeys.state().registered.clone();
        reg.iter().find(|(_, c)| *c == ESC).map(|(i, _)| *i)
    }
}

fn is_error(e: &UiEvent, text: &str) -> bool {
    matches!(e, UiEvent::Error { line } if line.contains(text))
}

fn done_line(ev: &[UiEvent]) -> Option<&str> {
    ev.iter().rev().find_map(|e| match e {
        UiEvent::Done { line, .. } => Some(line.as_str()),
        _ => None,
    })
}

fn send_probe() -> Probe {
    Probe::new(SEND, ActionClass::ExternalSend)
}

fn delete_probe() -> Probe {
    Probe::new(DELETE, ActionClass::Destructive)
}

// Hotkeys.

#[test]
fn both_hotkeys_are_registered_at_start_and_esc_is_not() {
    let h = start(vec![]);
    assert_eq!(h.esc_id(), None);
    assert_eq!(h.f.hotkeys.state().registered.len(), 2);
}

#[test]
fn a_taken_hotkey_is_said_and_cay_still_starts() {
    let (platform, f) = fakes::platform();
    f.hotkeys
        .log
        .fail_next("register", cay_platform::PlatformError::Busy);
    let set = ManifestSet::new(vec![]).unwrap();
    let rules = Rules::new(&set, Lexicon::default());
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let (ui_tx, ui) = unbounded();
    let (_cmd, cmd_rx) = unbounded();
    let _c = Coord::new(Wiring {
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches: Default::default(),
        data: None,
        platform: Arc::new(platform),
        registry: Arc::new(SkillRegistry::new(vec![], set).ok().unwrap()),
        rules,
        aliases,
        memory: Arc::new(NoMemory),
        ui: UiLink {
            events: ui_tx,
            wake: Box::new(|| {}),
        },
        commands: cmd_rx,
        locked: false,
        own_windows: Vec::new(),
        hotkey: HOTKEY,
        stop: STOP,
        mic: None,
        not_games: Vec::new(),
        models: None,
    });
    let ev: Vec<UiEvent> = ui.try_iter().collect();
    assert!(ev.iter().any(|e| is_error(e, "taken")), "{ev:?}");
}

#[test]
fn events_for_unregistered_ids_are_dropped() {
    let mut h = start(vec![]);
    h.down(HotkeyId(12345));
    h.up(HotkeyId(12345));
    assert!(h.events.is_empty(), "{:?}", h.events);
    assert_eq!(h.c.machine_phase(), Phase::Idle);
}

#[test]
fn an_unregistered_id_does_not_cancel_a_capture() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    h.down(HotkeyId(12345));
    assert_eq!(h.c.machine_phase(), Phase::Listening);
}

#[test]
fn an_up_queued_after_esc_was_freed_does_nothing() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    let esc = h.esc_id().unwrap();
    h.tick(Duration::from_millis(10));
    h.down(esc);
    assert_eq!(h.esc_id(), None);
    h.events.clear();
    h.up(esc);
    assert!(h.events.is_empty());
}

#[test]
fn a_disconnected_hotkey_channel_counts_as_every_key_released() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    let now = h.now;
    h.c.on_hotkeys_gone(now);
    // The capture still ends by itself.
    assert_eq!(h.c.machine_phase(), Phase::Listening);
    assert_eq!(h.c.esc_id, None);
    assert!(
        h.f.input
            .log
            .calls()
            .iter()
            .any(|c| c.starts_with("release_all"))
    );
}

// Esc is registered only while the listening island shows.

#[test]
fn esc_is_registered_on_a_press_and_goes_to_typing_with_no_gap() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    h.up(h.main);
    let esc = h.esc_id().expect("registered while listening");
    h.events.clear();
    h.down(esc);
    assert_eq!(h.esc_id(), None);
    assert_eq!(h.c.machine_phase(), Phase::Typing);
    // The text box first: a capture ending does not close it, but it would hide a bare island.
    assert!(matches!(
        h.events[..],
        [UiEvent::OpenTextBox, UiEvent::ListeningEnded]
    ));
}

#[test]
fn esc_is_held_while_listening_and_freed_at_the_second_press() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    h.up(h.main);
    h.tick(Duration::from_millis(300));
    assert!(h.esc_id().is_some());
    h.down(h.main);
    assert_eq!(h.esc_id(), None);
}

#[test]
fn a_quick_second_press_or_a_repeat_flashes_nothing() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    h.down(h.main);
    h.up(h.main);
    h.tick(Duration::from_millis(50));
    h.down(h.main);
    h.up(h.main);
    assert_eq!(h.c.machine_phase(), Phase::Listening);
    assert!(matches!(h.events[..], [UiEvent::Listening { .. }]));
    // A real second press ends it, and the old session path's line never comes.
    h.tick(Duration::from_millis(500));
    h.down(h.main);
    assert_eq!(h.c.machine_phase(), Phase::Finalising);
    assert!(!h.events.iter().any(|e| matches!(e, UiEvent::Error { .. })));
}

#[test]
fn esc_taken_by_another_app_leaves_the_capture_working() {
    let mut h = start(vec![]);
    h.hearing();
    h.f.hotkeys
        .log
        .fail_next("register", cay_platform::PlatformError::Busy);
    h.down(h.main);
    assert_eq!(h.esc_id(), None);
    assert_eq!(h.c.machine_phase(), Phase::Listening);
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Listening { .. }))
    );
}

#[test]
fn a_press_with_a_card_showing_registers_no_esc_and_focuses_it() {
    let mut h = start(vec![delete_probe()]);
    h.hearing();
    h.line("delete now");
    h.card();
    h.events.clear();
    h.down(h.main);
    assert_eq!(h.esc_id(), None, "no listening island over a card");
    assert!(
        !h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Listening { .. }))
    );
    assert!(h.events.iter().any(|e| matches!(e, UiEvent::FocusIsland)));
}

#[test]
fn a_press_with_no_model_path_says_speech_is_not_installed() {
    let mut h = start(vec![]);
    h.down(h.main);
    h.up(h.main);
    assert_eq!(h.c.machine_phase(), Phase::Idle);
    assert!(
        !h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Listening { .. }))
    );
    assert!(
        h.events
            .iter()
            .any(|e| is_error(e, "Speech isn't installed"))
    );
}

// The typed path.

#[test]
fn a_typed_miss_says_so() {
    let mut h = start(vec![]);
    h.line("make me a sandwich");
    assert!(
        h.events
            .iter()
            .any(|e| is_error(e, "Models aren't available")),
        "{:?}",
        h.events
    );
}

#[test]
fn sending_cay_away_is_no_goal() {
    let (mut h, mind) = planning(&["ask \"stuck\""]);
    h.line("close yourself");
    h.until("hidden", |e| e.iter().any(|e| matches!(e, UiEvent::Hide)));
    assert_eq!(mind.asked.load(Ordering::SeqCst), 0);
    let now = h.now;
    assert!(!h.c.route_quietly("close yourself", By::Agent(1), now));
}

#[test]
fn what_a_word_to_carry_on_came_down_to_is_no_way_of_its_own() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let runs = read.runs.clone();
    let says = ["here", "ask \"I can't\"", "do \"read now\""];
    let (mut h, _) = planning_with(vec![read], &says);
    h.line("sort out my rover notes");
    h.until("error", |e| {
        e.iter().any(|e| matches!(e, UiEvent::Error { .. }))
    });
    h.line("continue");
    h.until("the run", |_| runs.load(Ordering::SeqCst) == 1);
    h.until("the end", |e| done_line(e).is_some());
    assert!(ways(&h).is_empty());
}

#[test]
fn what_a_goal_took_down_with_it_goes_with_the_next_one() {
    let says = ["here", "ask \"I can't\"", "here", "ask \"no\""];
    let (mut h, mind) = planning(&says);
    h.line("show me my best rover notes, then turn wifi off in 10 minutes");
    h.until("error", |e| {
        e.iter().any(|e| matches!(e, UiEvent::Error { .. }))
    });
    // Of another command, or not for a planner to know.
    let id = h.c.chains.next - 1;
    h.c.left_undone(id + 1, &["find my socks".into()]);
    h.c.left_undone(id, &["my locker code is 4471".into()]);
    h.line("continue");
    h.until("the end", |_| mind.asked.load(Ordering::SeqCst) == 4);
    let asked = mind.users.lock().unwrap()[2].clone();
    let before = "Just before, the user asked: show me my best rover notes, then turn wifi off\n";
    assert!(asked.contains(before), "{asked}");
    h.until("idle", |_| true);
    h.c.set_planner(None);
    assert!(h.c.lasts.is_empty(), "another planner starts afresh");
}

#[test]
fn what_a_planner_had_before_goes_with_the_next_goal_and_nothing_else_does() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let says = [
        "here",
        "ask \"I can't\"",
        "here",
        "done \"Opened it\"",
        "yes",
        "here",
        "ask \"I can't\"",
    ];
    let (mut h, mind) = planning_with(vec![read], &says);
    h.line("sort out my rover notes");
    h.until("error", |e| {
        e.iter().any(|e| matches!(e, UiEvent::Error { .. }))
    });
    h.line("read now");
    h.until("done", |e| done_line(e).is_some());
    h.events.clear();
    h.line("continue");
    h.until("done", |e| done_line(e).is_some());
    h.line("something funnier");
    h.until("the end", |_| mind.asked.load(Ordering::SeqCst) == 7);
    let asked = mind.users.lock().unwrap().clone();
    assert!(!asked[0].contains("the user asked"), "{}", asked[0]);
    let before = "Just before, the user asked: sort out my rover notes";
    assert!(asked[2].contains(before), "{}", asked[2]);
    assert!(asked[2].contains("It was not reached."), "{}", asked[2]);
    let before = "Earlier, the user asked: sort out my rover notes (not reached)\nJust before, the user asked: continue";
    assert!(asked[5].contains(before), "{}", asked[5]);
    assert!(asked.iter().all(|a| !a.contains("read now")));

    // Long after, nothing goes.
    h.now += Duration::from_secs(60 * 60);
    mind.says
        .lock()
        .unwrap()
        .extend(["here", "ask \"I can't\""]);
    h.line("sort out my socks");
    h.until("the last", |_| mind.asked.load(Ordering::SeqCst) == 9);
    assert!(!mind.users.lock().unwrap()[7].contains("the user asked"));
}

#[test]
fn a_typed_rule_runs_through_scheduler_and_executor_to_done() {
    let p = Probe::new(READ, ActionClass::Navigate);
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("read now");
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Progress { title, .. } if title == "Read it"))
    );
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(done_line(&h.events), Some("Done"));
}

#[test]
fn a_failed_step_shows_its_sentence() {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.fail = Some("That can't be done.");
    let mut h = start(vec![p]);
    h.line("write now");
    h.until("error", |ev| {
        ev.iter().any(|e| is_error(e, "That can't be done."))
    });
}

#[test]
fn a_failed_steps_details_name_the_code_and_the_step_and_quote_nothing() {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.fail = Some("I can't find C:/secret plans.");
    let mut h = start(vec![p]);
    h.line("write now");
    h.until("error", |ev| ev.iter().any(|e| is_error(e, "secret plans")));
    let at = |f: fn(&UiEvent) -> bool| h.events.iter().position(f).unwrap();
    let details = at(|e| matches!(e, UiEvent::Details(_)));
    assert_eq!(details + 1, at(|e| matches!(e, UiEvent::Error { .. })));
    let UiEvent::Details(d) = &h.events[details] else {
        unreachable!()
    };
    assert_eq!(d.code, "precondition failed");
    assert_eq!(d.step, Some((1, Some("Write it".into()))));
}

#[test]
fn the_tray_offers_the_last_error_only_once_there_is_one() {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.fail = Some("No.");
    let mut h = start(vec![p]);
    let menus = |h: &H| h.f.tray.log.calls().len();
    let before = menus(&h);
    h.ui(UiCommand::ShowLastError);
    assert!(h.events.is_empty());
    h.line("write now");
    h.until("error", |ev| ev.iter().any(|e| is_error(e, "No.")));
    assert_eq!(menus(&h), before + 1);
    h.events.clear();
    h.ui(UiCommand::ShowLastError);
    assert!(matches!(
        h.events[..],
        [
            UiEvent::Details(_),
            UiEvent::Error { .. },
            UiEvent::FocusIsland
        ]
    ));
}

#[test]
fn a_verify_it_cannot_confirm_is_the_done_line() {
    let mut p = Probe::new(READ, ActionClass::Navigate);
    p.verified = Verified::Unknown(UserText("I can't confirm it.".into()));
    let mut h = start(vec![p]);
    h.line("read now");
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(done_line(&h.events), Some("I can't confirm it."));
}

#[test]
fn stopping_one_task_says_so_and_leaves_the_other_running() {
    let gate = Arc::new(Mutex::new(()));
    let shut = gate.lock().unwrap();
    let probe = |toml| {
        let mut p = Probe::new(toml, ActionClass::Navigate);
        p.gate = Some(gate.clone());
        p
    };
    let mut h = start(vec![probe(READ), probe(WRITE)]);
    h.line("read now");
    h.line("write now");
    let tasks: Vec<TaskId> = h
        .events
        .iter()
        .filter_map(|e| match e {
            UiEvent::Progress { task, .. } => Some(*task),
            _ => None,
        })
        .collect();
    assert_eq!(tasks.len(), 2);
    h.ui(UiCommand::StopTask(tasks[0]));
    h.until("stopped", |e| done_line(e) == Some("Stopped"));
    let ended = |h: &H, t| {
        let mut all = h.events.iter();
        all.any(|e| matches!(e, UiEvent::Ended(x) if *x == t))
    };
    assert!(ended(&h, tasks[0]) && !ended(&h, tasks[1]));
    // One that has gone already stops nothing.
    h.ui(UiCommand::StopTask(tasks[0]));
    h.events.clear();
    drop(shut);
    h.until("done", |e| done_line(e).is_some());
    assert!(ended(&h, tasks[1]));
}

#[test]
fn undo_runs_the_skills_undo_as_a_task_and_says_done() {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.undo = Some(UndoRecord::CreatedPath("C:/x".into()));
    let undone = p.undone.clone();
    let mut h = start(vec![p]);
    h.line("write now");
    h.until("done", |e| {
        e.iter()
            .any(|x| matches!(x, UiEvent::Done { undo: true, .. }))
    });
    let task = h.events.iter().find_map(|e| match e {
        UiEvent::Done { task, .. } => Some(*task),
        _ => None,
    });
    h.events.clear();
    let now = h.now;
    h.c.on_ui(UiCommand::Undo(task.unwrap()), now);
    h.until("undone", |e| done_line(e).is_some());
    assert_eq!(undone.load(Ordering::SeqCst), 1);
}

#[test]
fn enter_on_the_text_box_keeps_the_machine_in_step() {
    let mut h = start(vec![]);
    h.go_typing();
    assert_eq!(h.c.machine_phase(), Phase::Typing);
    h.line("nothing here");
    assert_eq!(h.c.machine_phase(), Phase::Idle);
}

#[test]
fn closing_the_text_box_ends_typing_in_the_machine() {
    let mut h = start(vec![]);
    h.go_typing();
    let now = h.now;
    h.c.on_ui(UiCommand::TextBoxClosed { esc: true }, now);
    assert_eq!(h.c.machine_phase(), Phase::Idle);
}

// Cards: the send gate and the arm delay.

#[test]
fn a_gated_step_shows_its_card_and_does_nothing_until_answered() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    assert_eq!(card.kind, CardKind::Delete);
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn pressing_before_the_arm_delay_does_nothing() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    h.now = card.armed_at + ARM - Duration::from_millis(1);
    h.press(card.id, false);
    assert!(h.c.has_card(card.id));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn pressing_after_the_arm_delay_runs_the_step_once() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    h.now = card.armed_at + ARM;
    h.press(card.id, false);
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, UiEvent::CardGone(id) if *id == card.id))
    );
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn a_press_is_judged_at_the_time_of_the_key_not_when_it_arrives() {
    let p = delete_probe();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    let early = card.armed_at + ARM / 2;
    h.now = card.armed_at + ARM * 3;
    let now = h.now;
    h.c.on_ui(
        UiCommand::Press {
            card: card.id,
            at: early,
            held_when_shown: false,
            full_text_shown: false,
        },
        now,
    );
    assert!(h.c.has_card(card.id));
}

#[test]
fn a_key_held_when_the_card_showed_does_not_press() {
    let mut h = start(vec![delete_probe()]);
    h.line("delete now");
    let card = h.card();
    h.now = card.armed_at + ARM * 2;
    let now = h.now;
    h.c.on_ui(
        UiCommand::Press {
            card: card.id,
            at: now,
            held_when_shown: true,
            full_text_shown: false,
        },
        now,
    );
    assert!(h.c.has_card(card.id));
}

#[test]
fn a_typed_reply_counts_only_if_it_started_after_the_arm_delay() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    // Finished long after the card armed, but begun before it: not meant for this card.
    h.now = card.armed_at + ARM * 10;
    h.reply("yes", card.armed_at + ARM / 2);
    assert!(h.c.has_card(card.id));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    // Begun after it armed.
    h.reply("yes", card.armed_at + ARM);
    assert!(!h.c.has_card(card.id));
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn an_expired_card_cannot_be_confirmed_by_a_reply_started_before_it_expired() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    let expires = card.expires.unwrap();
    h.now = expires + Duration::from_secs(1);
    h.reply("yes", expires - Duration::from_secs(1));
    // Not answered: only its timer ends it, as not done.
    assert!(h.c.has_card(card.id));
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_card_expires_as_not_done_on_its_timer() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    let expires = card.expires.unwrap();
    assert!(h.c.next_wake().is_some_and(|w| w <= expires));
    h.now = expires;
    h.timer();
    assert!(!h.c.has_card(card.id));
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(done_line(&h.events), Some("not done"));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_send_that_waits_long_folds_and_takes_no_answer_until_it_is_shown_again() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    let card = h.card();
    h.now += SEND_FOLD;
    assert!(h.c.next_wake().is_some_and(|w| w <= h.now));
    h.timer();
    let folded = |h: &H| {
        let mut all = h.events.iter().rev();
        all.find_map(|e| match e {
            UiEvent::Folded(tasks) => Some(tasks.len()),
            _ => None,
        })
    };
    assert_eq!(folded(&h), Some(1));
    assert!(!h.c.has_card(card.id));
    h.reply("send it", h.now);
    h.press(card.id, true);
    h.ui(UiCommand::Unfold);
    assert_eq!(folded(&h), Some(0));
    assert_eq!(h.card().armed_at, card.armed_at);
    // Said before it was back.
    h.reply("send it", h.now);
    assert!(h.c.has_card(card.id));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    h.now += ARM;
    h.reply("send it", h.now);
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn stopping_everything_drops_a_folded_send() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    h.card();
    h.now += SEND_FOLD;
    h.timer();
    h.ui(UiCommand::Stop);
    h.ui(UiCommand::Unfold);
    assert!(!h.events.iter().any(|e| matches!(e, UiEvent::Card(_))));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn yes_never_confirms_a_send_and_says_which_reply_it_needs() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    let card = h.card();
    assert_eq!(card.accepts, Reply::SendIt);
    h.now = card.armed_at + ARM;
    h.reply("yes", h.now);
    assert!(h.c.has_card(card.id));
    assert!(
        h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Note(n) if n.contains("send it")))
    );
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn the_send_button_counts_only_once_the_full_text_has_shown() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    let card = h.card();
    h.now = card.armed_at + ARM;
    h.press(card.id, false);
    assert!(h.c.has_card(card.id));
    h.press(card.id, true);
    assert!(!h.c.has_card(card.id));
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn send_it_typed_on_the_card_sends_once() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    let card = h.card();
    h.now = card.armed_at + ARM;
    h.reply("send it", h.now);
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn cancelling_a_send_says_not_sent() {
    let p = send_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("message Mom");
    let card = h.card();
    h.now = card.armed_at + ARM;
    let now = h.now;
    h.c.on_ui(
        UiCommand::Dismiss {
            card: card.id,
            at: now,
        },
        now,
    );
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(done_line(&h.events), Some("Not sent. The draft is kept."));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_line_from_the_text_box_is_never_a_reply() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    h.now = card.armed_at + ARM * 2;
    h.line("yes");
    assert!(h.c.has_card(card.id));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_second_card_numbers_both_and_a_bare_yes_asks_which() {
    let a = delete_probe();
    let mut b = Probe::new(
        &DELETE
            .replace("t.delete", "t.other")
            .replace("\"d\"", "\"o\"")
            .replace("delete now", "drop now"),
        ActionClass::Destructive,
    );
    let (ra, rb) = (a.runs.clone(), b.runs.clone());
    b.class = ActionClass::Destructive;
    let mut h = start(vec![a, b]);
    h.line("delete now");
    let first = h.card();
    h.events.clear();
    h.line("drop now");
    h.until("two numbered", |ev| {
        ev.iter()
            .filter(|e| matches!(e, UiEvent::Card(c) if c.number.is_some()))
            .count()
            >= 2
    });
    h.now = first.armed_at.max(Instant::now()) + ARM;
    let later = h.now;
    h.reply("yes", later);
    assert_eq!(ra.load(Ordering::SeqCst) + rb.load(Ordering::SeqCst), 0);
    h.reply("yes 2", later);
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(rb.load(Ordering::SeqCst), 1);
    assert_eq!(ra.load(Ordering::SeqCst), 0);
}

#[test]
fn a_new_card_tells_the_machine_so_a_tap_focuses_it() {
    let mut h = start(vec![delete_probe()]);
    h.line("delete now");
    let card = h.card();
    h.now = card.armed_at + ARM;
    let now = h.now;
    h.c.on_ui(
        UiCommand::Dismiss {
            card: card.id,
            at: now,
        },
        now,
    );
    h.until("done", |e| done_line(e).is_some());
    h.events.clear();
    h.hearing();
    h.down(h.main);
    assert!(h.esc_id().is_some(), "no card left");
}

// The stop.

#[test]
fn the_stop_hotkey_ends_a_running_task_within_the_deadline() {
    let gate = Arc::new(Mutex::new(()));
    let held = gate.lock().unwrap();
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.gate = Some(gate.clone());
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("write now");
    // Let the worker reach `run`.
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_millis(100) {
        if let Ok(e) = h.c.task_events().recv_timeout(Duration::from_millis(5)) {
            let now = Instant::now();
            h.c.on_task(e, now);
        }
    }
    h.collect();
    h.events.clear();
    let pressed = Instant::now();
    h.down(h.stop);
    assert!(pressed.elapsed() < cay_core::sched::STOP_DEADLINE);
    assert!(h.events.iter().any(|e| matches!(e, UiEvent::Stopped)));
    assert!(
        h.f.input
            .log
            .calls()
            .iter()
            .any(|c| c.starts_with("release_all"))
    );
    assert!(
        h.f.audio
            .log
            .calls()
            .iter()
            .any(|c| c == &format!("play_cue({:?})", Cue::Stop))
    );
    assert_eq!(h.c.machine_phase(), Phase::Idle);
    std::thread::sleep(Duration::from_millis(50));
    drop(held);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the worker saw the cancel");
}

#[test]
fn the_stop_clears_cards_and_nothing_runs_after() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.line("delete now");
    let card = h.card();
    h.down(h.stop);
    assert!(!h.c.has_card(card.id));
    h.now = card.armed_at + ARM;
    h.press(card.id, false);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[test]
fn the_stop_button_works_like_the_hotkey() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_ui(UiCommand::Stop, now);
    h.collect();
    assert!(h.events.iter().any(|e| matches!(e, UiEvent::Stopped)));
}

/// What `release_all` saw of a task's cancel token. A real `release_all` waits behind a worker's
/// `SendInput`, so the workers must already have been told by then.
struct ReleaseSpy {
    token: Arc<Mutex<Option<CancelToken>>>,
    cancelled_at_release: Arc<Mutex<Option<bool>>>,
}

impl cay_platform::Input for ReleaseSpy {
    fn type_text(
        &self,
        _: &cay_skill_api::lock::HeldLocks,
        _: &str,
        _: &mut dyn FnMut() -> cay_platform::Result<()>,
    ) -> cay_platform::Result<()> {
        Ok(())
    }
    fn key(&self, _: &cay_skill_api::lock::HeldLocks, _: Key, _: Mods) -> cay_platform::Result<()> {
        Ok(())
    }
    fn click(
        &self,
        _: &cay_skill_api::lock::HeldLocks,
        _: cay_platform::Point,
        _: cay_platform::Button,
    ) -> cay_platform::Result<()> {
        Ok(())
    }
    fn scroll(
        &self,
        _: &cay_skill_api::lock::HeldLocks,
        _: cay_platform::Point,
        _: i32,
    ) -> cay_platform::Result<()> {
        Ok(())
    }
    fn pointer(&self) -> Option<cay_platform::Point> {
        None
    }
    fn release_all(&self) {
        let cancelled = self
            .token
            .lock()
            .unwrap()
            .as_ref()
            .map(CancelToken::is_cancelled);
        *self.cancelled_at_release.lock().unwrap() = cancelled;
    }
    fn last_input_age(&self) -> Duration {
        Duration::from_secs(60)
    }
    fn modifier_held(&self) -> bool {
        false
    }
}

#[test]
fn the_stop_tells_every_worker_before_it_touches_the_input_backend() {
    let token = Arc::new(Mutex::new(None));
    let cancelled = Arc::new(Mutex::new(None));
    let spy = ReleaseSpy {
        token: token.clone(),
        cancelled_at_release: cancelled.clone(),
    };
    let mut h = start_with(vec![delete_probe()], |p| p.input = Box::new(spy));
    h.line("delete now");
    h.card();
    *token.lock().unwrap() = Some(h.c.tasks.values().next().unwrap().cancel.clone());
    h.down(h.stop);
    assert_eq!(*cancelled.lock().unwrap(), Some(true));
}

/// A second skill to delete with, under its own id, letter and phrase.
fn another_delete(id: &str, short: &str, phrase: &str) -> Probe {
    let toml = DELETE
        .replace("t.delete", id)
        .replace("short = \"d\"", &format!("short = \"{short}\""))
        .replace("delete now", phrase);
    Probe::new(&toml, ActionClass::Destructive)
}

#[test]
fn a_reply_started_before_the_numbers_changed_counts_for_nothing() {
    let a = delete_probe();
    let b = another_delete("t.other", "o", "drop now");
    let c = another_delete("t.third", "t", "toss now");
    let runs = [a.runs.clone(), b.runs.clone(), c.runs.clone()];
    let mut h = start(vec![a, b, c]);
    h.line("delete now");
    let first = h.card();
    h.events.clear();
    h.line("drop now");
    let numbered = |ev: &[UiEvent]| {
        ev.iter()
            .filter(|e| matches!(e, UiEvent::Card(c) if c.number.is_some()))
            .count()
            >= 2
    };
    h.until("two numbered", numbered);
    h.events.clear();
    // The user starts typing "yes 1", for the first card.
    h.now = h.now.max(Instant::now()) + ARM * 2;
    let started = h.now;
    h.tick(Duration::from_millis(10));
    // That card goes and a third arrives, which makes the second card number 1.
    let now = h.now;
    h.c.on_ui(
        UiCommand::Dismiss {
            card: first.id,
            at: now,
        },
        now,
    );
    h.line("toss now");
    h.until("renumbered", numbered);
    assert!(h.c.cards.iter().any(|c| c.number == Some(1)));
    // Every card's own arm delay is long over, so only the renumbering can hold the reply.
    for c in &mut h.c.cards {
        c.armed_at = started - ARM;
    }
    h.reply("yes 1", started);
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(
        runs.iter().map(|r| r.load(Ordering::SeqCst)).sum::<usize>(),
        0
    );
    assert_eq!(h.c.cards.len(), 2, "no card was answered");
}

#[test]
fn a_task_keeps_the_window_of_its_command() {
    let mut h = start(vec![delete_probe()]);
    let now = h.now;
    h.c.on_window(WindowEvent::FocusChanged(WindowId(5)), now);
    h.line("delete now");
    h.c.on_window(WindowEvent::FocusChanged(WindowId(6)), now);
    assert_eq!(h.c.tasks.values().next().unwrap().target, Some(WindowId(5)));
}

#[test]
fn a_miss_behind_a_card_leaves_nothing_thinking() {
    let mut h = start(vec![delete_probe()]);
    h.line("delete now");
    h.card();
    h.events.clear();
    h.line("what is this");
    assert!(
        h.events.iter().any(|e| matches!(e, UiEvent::Hide)),
        "the text box left the island thinking: {:?}",
        h.events
    );
}

// Keeping a display change.

fn display_probe() -> Probe {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.undo = Some(UndoRecord::Topology(vec![1, 2, 3]));
    p
}

#[test]
fn a_display_change_nobody_keeps_goes_back_by_itself() {
    let p = display_probe();
    let undone = p.undone.clone();
    let mut h = start(vec![p]);
    h.line("write now");
    let card = h.card();
    assert!(card.expires.is_some());
    assert_eq!(undone.load(Ordering::SeqCst), 0);
    h.now = card.expires.unwrap();
    h.timer();
    h.until("the change undone", |ev| {
        ev.iter()
            .filter(|e| matches!(e, UiEvent::Done { .. }))
            .count()
            >= 2
    });
    assert_eq!(undone.load(Ordering::SeqCst), 1);
}

#[test]
fn keeping_a_display_change_leaves_it() {
    let p = display_probe();
    let undone = p.undone.clone();
    let mut h = start(vec![p]);
    h.line("write now");
    let card = h.card();
    h.now = card.armed_at + ARM;
    h.press(card.id, false);
    assert!(!h.c.has_card(card.id));
    h.now = card.expires.unwrap() + ARM;
    h.timer();
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(undone.load(Ordering::SeqCst), 0);
}

#[test]
fn the_stop_during_the_keep_prompt_changes_the_display_back() {
    let p = display_probe();
    let undone = p.undone.clone();
    let mut h = start(vec![p]);
    h.line("write now");
    h.card();
    h.events.clear();
    h.down(h.stop);
    h.until("the change undone", |ev| {
        ev.iter().any(|e| matches!(e, UiEvent::Done { .. }))
    });
    assert_eq!(undone.load(Ordering::SeqCst), 1);
}

#[test]
fn another_task_finishing_does_not_lose_the_way_back() {
    let p = display_probe();
    let undone = p.undone.clone();
    let mut h = start(vec![p, Probe::new(READ, ActionClass::Navigate)]);
    h.line("write now");
    let card = h.card();
    h.events.clear();
    h.line("read now");
    h.until("the other task", |e| done_line(e).is_some());
    h.events.clear();
    h.now = h.now.max(card.expires.unwrap());
    h.timer();
    h.until("the change undone", |e| done_line(e).is_some());
    assert_eq!(undone.load(Ordering::SeqCst), 1);
}

#[test]
fn a_second_change_keeps_the_first_way_back() {
    let p = display_probe();
    let mut h = start(vec![p]);
    h.line("write now");
    let first = h.card();
    h.events.clear();
    h.line("write now");
    let second = h.card();
    assert_eq!(h.c.cards.len(), 1, "one prompt, for the latest change");
    assert_ne!(first.id, second.id);
    let (_, _, record) = h.c.keep.as_ref().unwrap();
    assert!(matches!(record, UndoRecord::Topology(_)));
}

#[test]
fn another_undo_asks_nothing() {
    let mut p = Probe::new(WRITE, ActionClass::LocalUndoable);
    p.undo = Some(UndoRecord::CreatedPath("C:/x".into()));
    let mut h = start(vec![p]);
    h.line("write now");
    h.until("done", |e| done_line(e).is_some());
    assert!(h.c.cards.is_empty());
}

// Foreground steps and the typing rule.

#[test]
fn a_foreground_step_waits_while_the_user_types_elsewhere() {
    let mut p = Probe::new(FOREGROUND, ActionClass::Navigate);
    p.locks = vec![Lock::Input];
    let runs = p.runs.clone();
    let mut h = start(vec![p]);
    h.f.input.state().last_input_age = Duration::ZERO;
    // The line's own Enter was well before this input.
    let earlier = Instant::now();
    let now = earlier;
    h.c.on_ui(
        UiCommand::Line {
            text: "front now".into(),
            started: earlier - Duration::from_secs(5),
            at: earlier - Duration::from_secs(5),
            to_cards: false,
        },
        now,
    );
    let until = Instant::now() + Duration::from_millis(200);
    while Instant::now() < until {
        if let Ok(e) = h.c.task_events().recv_timeout(Duration::from_millis(5)) {
            let n = Instant::now();
            h.c.on_task(e, n);
        }
    }
    assert_eq!(runs.load(Ordering::SeqCst), 0, "still waiting");
    let waits = |h: &H| -> Vec<Option<&str>> {
        let each = |e: &UiEvent| match e {
            UiEvent::Waiting { why, .. } => Some(*why),
            _ => None,
        };
        h.events.iter().filter_map(each).collect()
    };
    h.collect();
    assert_eq!(waits(&h), [Some(strings::WAITING_TYPING)]);
    // Quiet now: the next wake lets it go.
    h.f.input.state().last_input_age = TYPING_QUIET * 2;
    std::thread::sleep(TYPING_QUIET);
    let n = Instant::now();
    h.c.on_timer(n);
    h.collect();
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(waits(&h), [Some(strings::WAITING_TYPING), None]);
}

#[test]
fn the_enter_that_sent_the_line_does_not_count_as_the_user_typing() {
    let mut p = Probe::new(FOREGROUND, ActionClass::Navigate);
    p.locks = vec![Lock::Input];
    let mut h = start(vec![p]);
    h.f.input.state().last_input_age = Duration::ZERO;
    let begin = Instant::now();
    h.now = begin;
    h.line("front now");
    h.until("done", |e| done_line(e).is_some());
    assert!(begin.elapsed() < TYPING_QUIET, "{:?}", begin.elapsed());
}

// Focus goes back to the window the user was in.

#[test]
fn focus_returns_to_the_last_foreign_window() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_window(WindowEvent::FocusChanged(WindowId(5)), now);
    h.c.on_window(WindowEvent::FocusChanged(WindowId(99)), now);
    h.c.on_ui(UiCommand::ReleaseFocus, now);
    assert!(
        h.f.windows
            .log
            .calls()
            .iter()
            .any(|c| c.contains("bring_forward(WindowId(5))"))
    );
}

#[test]
fn a_press_gets_the_planner_ready_for_the_question_that_comes() {
    let (mut h, mind) = planning(&["here"]);
    let now = h.now;
    h.c.on_hotkey(HotkeyEvent::Down(h.main), now);
    let limit = Instant::now() + WAIT;
    while mind.readied.lock().unwrap().is_empty() && Instant::now() < limit {
        std::thread::sleep(Duration::from_millis(2));
    }
    let readied = mind.readied.lock().unwrap().first().cloned();
    assert_eq!(mind.asked.load(Ordering::SeqCst), 0, "nothing is asked yet");
    let examples = h.c.examples();
    assert_eq!(readied, Some(cay_core::planner::opening_system(&examples)));
    let minds = Arc::clone(&h.c.planner.as_ref().unwrap().minds);
    let words = transcript("open the first video");
    cay_core::planner::first_place(&*minds.planner, &words, &examples, &CancelToken::new());
    assert_eq!(mind.systems.lock().unwrap().first().cloned(), readied);
}

#[test]
fn a_press_has_the_list_of_apps_read_meanwhile() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_hotkey(HotkeyEvent::Down(h.main), now);
    let limit = Instant::now() + WAIT;
    while h.f.shell.state().apps_reads == 0 {
        assert!(Instant::now() < limit, "nobody read it");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Runs what the tasks send for a while, by the test's clock.
fn run_on(h: &mut H, d: Duration) {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if let Ok(e) = h.c.task_events().recv_timeout(Duration::from_millis(5)) {
            let now = h.now.max(Instant::now());
            h.c.on_task(e, now);
        }
    }
    h.collect();
}

#[test]
fn what_the_user_just_asked_to_open_opens_while_they_use_the_mouse() {
    let opens = || {
        let toml = format!("only_opens = true{FOREGROUND}");
        let mut p = Probe::new(&toml, ActionClass::Navigate);
        p.locks = vec![Lock::Input];
        let runs = p.runs.clone();
        let mut h = start(vec![p]);
        h.f.input.state().last_input_age = Duration::ZERO;
        h.now = Instant::now();
        (h, runs)
    };
    // The line's own Enter was well before this input.
    let ask = |h: &mut H| {
        let (now, at) = (h.now, h.now - Duration::from_secs(5));
        let line = UiCommand::Line {
            text: "front now".into(),
            started: at,
            at,
            to_cards: false,
        };
        h.c.on_ui(line, now);
        h.collect();
    };
    let (mut h, runs) = opens();
    ask(&mut h);
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    let waited = |h: &H| {
        h.events
            .iter()
            .any(|e| matches!(e, UiEvent::Waiting { why: Some(_), .. }))
    };
    assert!(!waited(&h), "{:?}", h.events);

    // Nobody at the PC asked for these just now.
    for by in [By::Agent(1), By::Routine] {
        let (mut h, runs) = opens();
        let now = h.now;
        assert!(h.c.route_quietly("front now", by, now));
        run_on(&mut h, Duration::from_millis(200));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(waited(&h), "{:?}", h.events);
    }
    let (mut h, runs) = opens();
    ask(&mut h);
    h.tick(JUST_ASKED);
    run_on(&mut h, Duration::from_millis(200));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "by now they do something else"
    );
}

#[test]
fn a_press_finds_the_window_in_front_when_its_event_never_came() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_window(WindowEvent::FocusChanged(WindowId(5)), now);
    h.f.windows.state().foreground = Some(WindowId(7));
    h.c.on_hotkey(HotkeyEvent::Down(h.main), now);
    assert_eq!(h.c.target, Some(WindowId(7)));
    // The island itself is no window to work in.
    h.f.windows.state().foreground = Some(WindowId(99));
    h.c.on_hotkey(HotkeyEvent::Down(h.main), now);
    assert_eq!(h.c.target, Some(WindowId(7)));
}

#[test]
fn the_island_opens_on_the_monitor_of_the_last_foreign_window() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_window(WindowEvent::FocusChanged(WindowId(5)), now);
    h.collect();
    assert!(h.events.iter().any(|e| matches!(
        e,
        UiEvent::Anchor(cay_platform::Anchor::MonitorOf(WindowId(5)))
    )));
}

// Idle.

#[test]
fn idle_has_nothing_to_wake_for() {
    let h = start(vec![]);
    assert_eq!(h.c.next_wake(), None);
}

#[test]
fn after_a_finished_command_there_is_nothing_to_wake_for() {
    let mut h = start(vec![Probe::new(READ, ActionClass::Navigate)]);
    h.line("read now");
    h.until("done", |e| done_line(e).is_some());
    h.timer();
    assert_eq!(h.c.next_wake(), None);
}

#[test]
fn quit_stops_every_task_and_frees_the_hotkeys() {
    let mut h = start(vec![]);
    let now = h.now;
    h.c.on_ui(UiCommand::Quit, now);
    assert!(h.c.quitting());
    assert!(h.f.hotkeys.state().registered.is_empty());
}

// The running loop.

#[test]
fn the_loop_wakes_the_ui_for_events_and_ends_on_quit() {
    static WOKEN: OnceLock<Arc<AtomicUsize>> = OnceLock::new();
    let woken = WOKEN.get_or_init(Arc::default).clone();
    let (platform, _f) = fakes::platform();
    let set = ManifestSet::new(vec![]).unwrap();
    let rules = Rules::new(&set, Lexicon::default());
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let (ui_tx, ui) = unbounded();
    let (cmd, cmd_rx) = unbounded();
    let count = woken.clone();
    let c = Coord::new(Wiring {
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches: Default::default(),
        data: None,
        platform: Arc::new(platform),
        registry: Arc::new(SkillRegistry::new(vec![], set).ok().unwrap()),
        rules,
        aliases,
        memory: Arc::new(NoMemory),
        ui: UiLink {
            events: ui_tx,
            wake: Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        },
        commands: cmd_rx,
        locked: false,
        own_windows: Vec::new(),
        hotkey: HOTKEY,
        stop: STOP,
        mic: None,
        not_games: Vec::new(),
        models: None,
    });
    let t = std::thread::spawn(move || c.run());
    let now = Instant::now();
    cmd.send(UiCommand::Line {
        text: "nothing".into(),
        started: now,
        at: now,
        to_cards: false,
    })
    .unwrap();
    assert!(matches!(
        ui.recv_timeout(WAIT).unwrap(),
        UiEvent::Error { .. }
    ));
    // The wake follows the event.
    let limit = Instant::now() + WAIT;
    while woken.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < limit);
        std::thread::yield_now();
    }
    cmd.send(UiCommand::Quit).unwrap();
    t.join().unwrap();
    let _ = TaskId(0);
}

/// A coordinator whose model thread is these two channels, and a line the rules miss, sent to it.
fn routed_line(h: &mut H) -> (super::models::RouteAsk, Receiver<super::models::ToModels>) {
    use super::models::{Link, ToModels};

    let (tx, asks) = unbounded();
    let (_to_coord, rx) = unbounded();
    h.c.models = Some(Link {
        tx,
        rx,
        thread: std::thread::spawn(|| {}),
    });
    h.c.on_ui(
        UiCommand::Line {
            text: "nothing a rule knows".into(),
            started: h.now,
            at: h.now,
            to_cards: false,
        },
        h.now,
    );
    let ask = loop {
        if let ToModels::Route(ask) = asks.try_recv().unwrap() {
            break ask;
        }
    };
    (ask, asks)
}

fn returned_plan(h: &mut H, ask: super::models::RouteAsk) {
    use cay_skill_api::plan::{Plan, PlanLine, PlanSource};

    use super::models::{FromModels, Routed};

    let plan = Plan {
        source: PlanSource::L0,
        lines: vec![PlanLine {
            skill: Manifest::from_toml(WRITE).unwrap().id,
            args: Args::default(),
            refs: Vec::new(),
        }],
        transcript: ask.transcript,
        list_version: None,
        wants_draft: false,
    };
    h.c.on_models(
        FromModels::Routed {
            id: ask.id,
            result: Routed::Plan(plan),
        },
        h.now,
    );
}

#[test]
fn a_routed_plan_runs_against_the_window_its_command_began_over() {
    let mut h = start(vec![Probe::new(WRITE, ActionClass::LocalUndoable)]);
    h.c.on_window(WindowEvent::FocusChanged(WindowId(1)), h.now);
    let (ask, _asks) = routed_line(&mut h);
    // Focus moves while the model thinks.
    h.c.on_window(WindowEvent::FocusChanged(WindowId(2)), h.now);
    returned_plan(&mut h, ask);
    let targets: Vec<_> = h.c.tasks.values().map(|t| t.target).collect();
    assert_eq!(targets, [Some(WindowId(1))]);
}

#[test]
fn a_plan_already_on_its_way_when_the_user_takes_it_back_runs_nothing() {
    let mut h = start(vec![Probe::new(WRITE, ActionClass::LocalUndoable)]);
    let (ask, _asks) = routed_line(&mut h);
    h.c.on_ui(UiCommand::CancelThinking, h.now);
    returned_plan(&mut h, ask);
    assert!(h.c.tasks.is_empty());
}

#[test]
fn a_plan_already_on_its_way_when_the_stop_comes_runs_nothing() {
    let mut h = start(vec![Probe::new(WRITE, ActionClass::LocalUndoable)]);
    let (ask, _asks) = routed_line(&mut h);
    h.c.on_ui(UiCommand::Stop, h.now);
    returned_plan(&mut h, ask);
    assert!(h.c.tasks.is_empty());
}

impl H {
    fn ui(&mut self, c: UiCommand) {
        self.c.on_ui(c, self.now);
        self.collect();
    }

    /// What the open Settings window was last told.
    fn settings(&self) -> Option<&crate::settings::State> {
        self.events.iter().rev().find_map(|e| match e {
            UiEvent::OpenSettings(s) | UiEvent::Settings(s) => Some(&**s),
            _ => None,
        })
    }
}

#[test]
fn settings_hear_of_every_change_only_while_open() {
    let mut h = start(Vec::new());
    h.ui(UiCommand::TogglePreview);
    assert_eq!(h.settings(), None);
    h.ui(UiCommand::OpenSettings);
    assert!(h.settings().unwrap().switches.preview);
    h.ui(UiCommand::TogglePreview);
    assert!(!h.settings().unwrap().switches.preview);
    h.ui(UiCommand::ToggleAutostart);
    assert_eq!(h.settings().unwrap().autostart, Some(true));
    h.ui(UiCommand::SettingsClosed);
    h.events.clear();
    h.ui(UiCommand::TogglePreview);
    assert_eq!(h.settings(), None);
}

#[test]
fn a_shortcut_another_app_holds_leaves_the_old_one_working() {
    let mut h = start(Vec::new());
    h.ui(UiCommand::OpenSettings);
    h.f.hotkeys
        .log
        .fail_next("register", cay_platform::PlatformError::Busy);
    let new = Chord {
        key: Key::Char('k'),
        ..HOTKEY
    };
    h.ui(UiCommand::SetHotkey(Which::Command, new));
    let state = h.settings().unwrap();
    assert!(state.trouble.is_some());
    assert_eq!(state.hotkey, Some(HOTKEY));
    let held = |h: &H| -> Vec<Chord> {
        let state = h.f.hotkeys.state();
        state.registered.iter().map(|(_, c)| *c).collect()
    };
    assert!(held(&h).contains(&HOTKEY));
    h.ui(UiCommand::SetHotkey(Which::Command, new));
    assert_eq!(h.settings().unwrap().hotkey, Some(new));
    assert!(held(&h).contains(&new) && !held(&h).contains(&HOTKEY));
    h.ui(UiCommand::DefaultHotkeys);
    assert_eq!(held(&h).len(), 2);
    assert_eq!(
        h.settings().unwrap().hotkey,
        Some(crate::args::DEFAULT_HOTKEY)
    );
}

#[test]
fn a_saved_key_turns_nothing_on_and_removing_it_turns_cloud_speech_off() {
    let mut h = start(Vec::new());
    h.ui(UiCommand::OpenSettings);
    h.ui(UiCommand::SaveKey(
        Provider::OpenAi,
        Secret(b"hunter2".to_vec()),
    ));
    let state = h.settings().unwrap();
    assert!(state.keys.is_empty() && state.trouble.is_some());
    h.ui(UiCommand::SaveKey(
        Provider::OpenAi,
        Secret(b" sk-test \r\n".to_vec()),
    ));
    let state = h.settings().unwrap();
    assert!(state.keys == [Provider::OpenAi] && !state.switches.cloud);
    assert_eq!(state.trouble, None);
    h.ui(UiCommand::ToggleCloud);
    assert!(h.settings().unwrap().switches.cloud);
    h.ui(UiCommand::ForgetKey(Provider::OpenAi));
    let state = h.settings().unwrap();
    assert!(state.keys.is_empty() && !state.switches.cloud);
}

#[test]
fn the_microphone_list_ticks_the_one_a_command_would_use() {
    let mut h = start(Vec::new());
    let device = |name: &str, output, loopback, default| cay_platform::AudioDevice {
        id: cay_platform::DeviceId(name.into()),
        name: name.into(),
        output,
        loopback,
        default_for: cay_platform::Roles {
            console: default,
            ..Default::default()
        },
    };
    h.f.audio.state().devices = vec![
        device("Speakers", true, false, true),
        device("Stereo Mix", false, true, false),
        device("Array", false, false, true),
        device("Headset (Buds)", false, false, false),
    ];
    let listed = |h: &mut H| {
        h.ui(UiCommand::ListMics);
        let last = h.events.iter().rev().find_map(|e| match e {
            UiEvent::Mics(m) => Some(m.clone()),
            _ => None,
        });
        last.unwrap()
    };
    let mics = listed(&mut h);
    assert_eq!(mics.default.as_deref(), Some("Array"));
    assert_eq!((mics.names.len(), mics.picked), (2, None));
    h.ui(UiCommand::SetMic(Some("Headset (Buds)".into())));
    assert_eq!(listed(&mut h).picked, Some(1));
    h.ui(UiCommand::SetMic(Some("Gone".into())));
    assert_eq!(listed(&mut h).picked, None);
}

#[test]
fn a_choice_is_kept_for_the_next_start() {
    let data = std::env::temp_dir().join(format!("cay-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let mut h = start(Vec::new());
    h.c.data = Some(data.clone());
    h.ui(UiCommand::OpenSettings);
    h.ui(UiCommand::ToggleEnglish);
    h.ui(UiCommand::SetMic(Some("Headset".into())));
    h.ui(UiCommand::TogglePreview);
    h.ui(UiCommand::SetSounds(Sounds::Safety));
    assert_eq!(h.settings().unwrap().switches.sounds, Sounds::Safety);
    let mut next = crate::args::Options::default();
    prefs::apply(&prefs::file(&data), &mut next);
    assert!(next.switches.english);
    assert_eq!(next.switches.sounds, Sounds::Safety);
    assert_eq!(next.mic.as_deref(), Some("Headset"));
    assert!(!next.switches.preview, "Preview only ends with the run");
    // One the user broke is left for them, and said.
    std::fs::write(prefs::file(&data), "broken = ").unwrap();
    h.ui(UiCommand::ToggleEnglish);
    assert!(h.settings().unwrap().trouble.is_some());
    assert_eq!(
        std::fs::read_to_string(prefs::file(&data)).unwrap(),
        "broken = "
    );
}

/// A planner that answers from a script, and once that is over thinks until it is cancelled.
#[derive(Clone, Default)]
struct Scripted {
    says: Arc<Mutex<VecDeque<&'static str>>>,
    asked: Arc<AtomicUsize>,
    cancelled: Arc<AtomicUsize>,
    systems: Arc<Mutex<Vec<String>>>,
    users: Arc<Mutex<Vec<String>>>,
    readied: Arc<Mutex<Vec<String>>>,
}

impl cay_core::planner::Mind for Scripted {
    fn ready(&self, system: &str) {
        self.readied.lock().unwrap().push(system.into());
    }

    fn ask(
        &self,
        ask: &cay_core::planner::Ask,
        cancel: &CancelToken,
    ) -> std::result::Result<String, UserText> {
        self.systems.lock().unwrap().push(ask.system.into());
        self.users.lock().unwrap().push(ask.user.into());
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(say) = self.says.lock().unwrap().pop_front() {
            return Ok(say.into());
        }
        let limit = Instant::now() + WAIT;
        while !cancel.is_cancelled() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(2));
        }
        if cancel.is_cancelled() {
            self.cancelled.fetch_add(1, Ordering::SeqCst);
        }
        Err(UserText("The script is over.".into()))
    }
}

/// A coordinator whose planner, over a window with nothing in it, says these lines.
fn planning(says: &[&'static str]) -> (H, Scripted) {
    planning_with(Vec::new(), says)
}

fn planning_with(skills: Vec<Probe>, says: &[&'static str]) -> (H, Scripted) {
    let mind = Scripted::default();
    mind.says.lock().unwrap().extend(says);
    let mut h = start(skills);
    let crypto = Arc::new(fakes::FakeCrypto::default());
    let secrets = Arc::new(fakes::FakeSecrets::default());
    h.c.memory = Arc::new(crate::memory::Store::open(None, None, crypto, secrets).0);
    h.c.planner = Some(crate::planner::Picked {
        choice: crate::planner::Choice::usual(crate::keys::Provider::Anthropic),
        minds: Arc::new(crate::planner::Minds {
            planner: Box::new(mind.clone()),
            checker: Box::new(mind.clone()),
            trouble: Default::default(),
        }),
    });
    let mut a11y = h.f.a11y.state();
    a11y.tree.insert(WindowId(1), Vec::new());
    a11y.integrity
        .insert(WindowId(1), cay_platform::Integrity::Medium);
    drop(a11y);
    h.c.on_window(WindowEvent::FocusChanged(WindowId(1)), h.now);
    (h, mind)
}

#[test]
fn a_line_the_rules_miss_is_a_goal_that_ends_with_the_planners_summary() {
    let (mut h, mind) = planning(&["here", "done \"The bill is 42 rupees\"", "yes"]);
    h.line("how much is my bill");
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(done_line(&h.events), Some("The bill is 42 rupees"));
    assert_eq!(mind.asked.load(Ordering::SeqCst), 3);
}

#[test]
fn a_command_that_names_nothing_here_is_a_goal_when_someone_plans() {
    for line in [
        "open sesame street",
        "hey, could you start up sesame street",
    ] {
        let (mut h, mind) = planning(&["here", "done \"It is open\"", "yes"]);
        h.line(line);
        h.until("done", |e| done_line(e).is_some());
        assert_eq!(done_line(&h.events), Some("It is open"), "{line}");
        // Whoever plans gets every word as it was said.
        let users = mind.users.lock().unwrap();
        assert!(users[0].contains(line), "{}", users[0]);
    }
}

#[test]
fn a_planner_hands_back_what_cay_does_itself_and_only_once() {
    let hand = "do \"read now\"\ndo \"find my bill\"";
    // The second command is no rule's, so it is planned, and may not be handed back again.
    let says = [hand, "do \"find my bill\"", "done \"Found it\"", "yes"];
    let read = Probe::new(READ, ActionClass::Navigate);
    let runs = read.runs.clone();
    let (mut h, mind) = planning_with(vec![read], &says);
    h.line("have a look and then find my bill for me please");
    h.until("done", |e| done_line(e) == Some("Found it"));
    assert_eq!(mind.asked.load(Ordering::SeqCst), 4);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(h.c.tasks.is_empty());
}

#[test]
fn only_the_users_own_words_reach_the_planner() {
    let (mut h, mind) = planning(&["here"]);
    let now = h.now;
    for by in [By::Agent(1), By::Routine] {
        assert!(h.c.route_quietly("how much is my bill", by, now));
        h.collect();
        assert!(h.c.tasks.is_empty());
        assert!(h.events.drain(..).any(|e| is_error(&e, "Models aren't")));
    }
    assert_eq!(mind.asked.load(Ordering::SeqCst), 0);
}

/// The ways kept, as Settings shows them.
fn ways(h: &H) -> Vec<Way> {
    let rows = h.c.memory.rows().into_iter();
    rows.filter_map(|r| match r.what {
        Learn::Way(way) => Some(way),
        _ => None,
    })
    .collect()
}

#[test]
fn commands_a_goal_came_down_to_run_at_once_the_next_time() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let runs = read.runs.clone();
    let (mut h, mind) = planning_with(vec![read], &["do \"read now\""]);
    for (time, said) in ["have a look at this for me", "Have a look at this please"]
        .into_iter()
        .enumerate()
    {
        h.line(said);
        h.until("the run", |_| runs.load(Ordering::SeqCst) > time);
        h.until("the end", |e| done_line(e).is_some());
        assert_eq!(mind.asked.load(Ordering::SeqCst), 1, "{said}");
        h.events.clear();
    }
    let kept = ways(&h);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].commands, ["read now"]);
}

#[test]
fn commands_that_fail_or_work_out_a_number_are_not_kept() {
    let mut read = Probe::new(READ, ActionClass::Navigate);
    read.fail = Some("it is broken");
    let (mut h, _) = planning_with(vec![read], &["do \"read now\""]);
    h.line("have a look at this for me");
    h.until("the end", |e| {
        e.iter().any(|e| matches!(e, UiEvent::Error { .. }))
    });
    assert!(ways(&h).is_empty());
    let mut way = Way {
        goal: "wake me tomorrow".into(),
        commands: vec!["set an alarm for 22 May".into()],
        ..Way::default()
    };
    assert!(!h.c.learn_way(way.clone()));
    way.goal = "wake me on 22 May".into();
    assert!(h.c.learn_way(way.clone()));
    way.goal = "keep tomorrow free for me".into();
    way.commands = vec!["block my calendar on Wednesday".into()];
    assert!(!h.c.learn_way(way.clone()));
    way.goal = "keep wed free for me".into();
    assert!(h.c.learn_way(way));
}

#[test]
fn a_correction_holds_the_next_time_and_can_be_changed_or_deleted() {
    let says = [
        "here",
        "done \"Opened the first\"",
        "yes",
        "here",
        "done \"Opened the second\"",
        "yes",
        "here",
        "done \"Opened the second\"",
        "yes",
    ];
    let (mut h, mind) = planning(&says);
    h.line("open my rover notes for me please");
    h.until("done", |e| done_line(e) == Some("Opened the first"));
    assert!(ways(&h).is_empty(), "nothing opened, so there is no way");
    h.line("no, I meant the second one");
    h.until("done", |e| {
        done_line(e).is_some_and(|l| l.starts_with("Opened the second"))
    });
    let line = done_line(&h.events).unwrap();
    assert!(line.contains("remember that for next time"), "{line}");
    let asked = mind.users.lock().unwrap().clone();
    assert!(!asked[0].contains("Just before"));
    assert!(asked[3].contains("Just before, the user asked: open my rover notes"));
    let kept = ways(&h);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].goal, "open my rover notes for me please");
    assert_eq!(kept[0].also, ["no, I meant the second one"]);

    // Said again later, it knows.
    h.now += Duration::from_secs(60 * 60);
    h.events.clear();
    h.line("open my rover notes");
    h.until("done", |e| done_line(e).is_some());
    let asked = mind.users.lock().unwrap().clone();
    assert!(asked[6].contains("I meant the second one"), "{}", asked[6]);
    assert!(!asked[6].contains("Just before"));

    let id = h.c.memory.rows().pop().unwrap().id;
    h.ui(UiCommand::Remember("always the third one".into(), Some(id)));
    assert_eq!(ways(&h)[0].also, ["always the third one"]);
    let id = h.c.memory.rows().pop().unwrap().id;
    h.ui(UiCommand::Forget(id));
    assert!(ways(&h).is_empty());
}

#[test]
fn a_way_that_failed_or_was_undone_is_not_taken_again() {
    let (mut h, _) = planning(&["ask \"It is gone\""]);
    let way = |also: &[&str]| Way {
        goal: "look at my notes for a while".into(),
        also: also.iter().map(|a| (*a).into()).collect(),
        commands: vec!["read now".into()],
        ..Way::default()
    };
    assert!(h.c.learn_way(way(&[])));
    h.c.way_failed("look at my notes for a while");
    assert!(ways(&h).is_empty());
    // What the user added still holds.
    assert!(h.c.learn_way(way(&["the blue ones"])));
    h.c.way_failed("look at my notes for a while");
    let kept = ways(&h);
    assert!(kept[0].commands.is_empty() && kept[0].also == ["the blue ones"]);
}

#[test]
fn what_a_command_found_never_reaches_a_planner_with_the_next_one() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let (mut h, mind) = planning_with(vec![read], &["here", "ask \"I can't\""]);
    h.line("read now");
    h.until("done", |e| done_line(e).is_some());
    let found = done_line(&h.events).unwrap().to_owned();
    h.line("no, I meant the other one over there");
    h.until("the question", |_| mind.asked.load(Ordering::SeqCst) == 2);
    for asked in mind.users.lock().unwrap().iter() {
        assert!(asked.contains("Just before, the user asked: read now"));
        assert!(
            !asked.contains(&found) && !asked.contains("It ended with"),
            "{asked}"
        );
    }
}

/// The end, with word that the answer is remembered.
fn found_him(ev: &[UiEvent]) -> bool {
    done_line(ev).is_some_and(|l| l.starts_with("Found him") && l.contains("remember that"))
}

const WHICH: &str = "ask \"Which Rahul?\" \"Rahul Sharma\" \"Rahul Verma\"";

#[test]
fn a_planners_question_waits_and_takes_a_number_or_any_words() {
    for reply in [
        None,
        Some("the tall one from college"),
        Some("no"),
        Some("done"),
        Some("2"),
    ] {
        let (mut h, mind) = planning(&["here", WHICH, "done \"Found him\"", "yes"]);
        h.line("find rahul for me please");
        let card = h.card();
        assert_eq!(card.title.0, "Which Rahul?");
        assert_eq!(card.expires, None);
        assert!(h.events.iter().all(|e| !matches!(e, UiEvent::Error { .. })));
        assert!(h.c.has_card(card.id));
        h.now += Duration::from_secs(5);
        let at = h.now;
        match reply {
            Some(text) => h.reply(text, at),
            None => h.ui(UiCommand::Pick { n: 2, at }),
        }
        assert!(!h.c.has_card(card.id), "{reply:?}");
        h.until("done", |e| {
            done_line(e).is_some_and(|l| l.starts_with("Found him"))
        });
        // A bare "no" says nothing without its question, so there is nothing to remember.
        let bare = matches!(reply, Some("no" | "done"));
        assert_eq!(found_him(&h.events), !bare, "{reply:?}");
        assert_eq!(mind.asked.load(Ordering::SeqCst), 4, "{reply:?}");
    }
}

#[test]
fn a_question_folds_after_a_while_and_is_answered_once_it_is_back() {
    let (mut h, _) = planning(&["here", WHICH, "done \"Found him\"", "yes"]);
    h.line("find rahul for me please");
    let card = h.card();
    h.now += Duration::from_secs(60 * 60);
    h.timer();
    assert!(!h.c.has_card(card.id));
    let folded = [(card.task, CardKind::Question)];
    let says = |e: &UiEvent| matches!(e, UiEvent::Folded(f) if *f == folded);
    assert!(h.events.iter().any(says), "{:?}", h.events);
    // Another question comes meanwhile, so the folded one waits for it.
    let mut other = card.clone();
    other.id = CardId(9_999);
    other.task = TaskId(9_999);
    let now = h.now;
    h.c.show_card(other.clone(), now);
    h.ui(UiCommand::Unfold);
    assert!(h.c.has_card(other.id) && !h.c.has_card(card.id));
    h.now += ARM;
    let at = h.now;
    h.ui(UiCommand::Dismiss { card: other.id, at });
    assert!(h.c.has_card(card.id));
    h.now += ARM;
    h.reply("the second one", h.now);
    h.until("done", found_him);
}

#[test]
fn stop_or_cancel_ends_a_planners_question_and_its_task() {
    for word in ["stop", "cancel", ""] {
        let (mut h, _) = planning(&["here", WHICH]);
        h.line("find rahul for me please");
        let card = h.card();
        h.now += Duration::from_secs(5);
        let at = h.now;
        if word.is_empty() {
            h.ui(UiCommand::Dismiss { card: card.id, at });
        } else {
            h.reply(word, at);
        }
        h.until("end", |e| done_line(e).is_some());
        assert_eq!(done_line(&h.events), Some("not done"), "{word}");
        assert!(h.c.tasks.is_empty());
    }
}

#[test]
fn words_from_before_a_question_showed_do_not_answer_it() {
    let (mut h, _) = planning(&["here", WHICH]);
    h.line("find rahul for me please");
    let card = h.card();
    h.reply("rahul verma", card.armed_at);
    assert!(h.c.has_card(card.id));
}

#[test]
fn a_second_question_waits_for_the_first() {
    let (mut h, _) = planning(&["here", WHICH]);
    h.line("find rahul for me please");
    let first = h.card();
    let mut second = first.clone();
    second.id = CardId(9_999);
    second.task = TaskId(9_999);
    let now = h.now;
    h.c.show_card(second.clone(), now);
    assert!(!h.c.has_card(second.id));
    h.now += Duration::from_secs(5);
    let at = h.now;
    h.ui(UiCommand::Pick { n: 1, at });
    assert!(h.c.has_card(second.id) && !h.c.has_card(first.id));
    // Said while the first one showed, so it is for neither.
    h.reply("rahul verma", at);
    assert!(h.c.has_card(second.id));
}

#[test]
fn a_planner_that_cannot_go_on_is_not_said_to_have_timed_out() {
    let (mut h, _) = planning(&["here", "ask \"There is no Rahul here.\""]);
    h.line("find rahul for me please");
    h.until("end", |e| {
        e.iter().any(|e| matches!(e, UiEvent::Error { .. }))
    });
    assert!(
        h.events
            .iter()
            .any(|e| is_error(e, "There is no Rahul here."))
    );
    let details = h.events.iter().find_map(|e| match e {
        UiEvent::Details(d) => Some(d.code.clone()),
        _ => None,
    });
    assert_eq!(details.as_deref(), Some("stopped"));
}

#[test]
fn the_word_stop_and_the_stop_button_end_a_goal() {
    for word in [true, false] {
        let (mut h, mind) = planning(&["here"]);
        h.line("how much is my bill");
        let limit = Instant::now() + WAIT;
        while mind.asked.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < limit, "{:?}", h.events);
            if let Ok(e) = h.c.task_events().recv_timeout(Duration::from_millis(5)) {
                h.c.on_task(e, Instant::now());
            }
        }
        if word {
            h.line("stop");
        } else {
            h.ui(UiCommand::Stop);
        }
        assert!(h.c.tasks.is_empty(), "by word: {word}");
        assert!(h.events.iter().any(|e| matches!(e, UiEvent::Stopped)));
        while mind.cancelled.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < limit, "the planner was never told");
            std::thread::yield_now();
        }
        assert_eq!(mind.asked.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn a_planner_is_picked_kept_and_turned_off_in_settings() {
    let data = std::env::temp_dir().join(format!("cay-planner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let mut h = start(Vec::new());
    h.c.data = Some(data.clone());
    let kept = || {
        let mut o = crate::args::Options::default();
        prefs::apply(&prefs::file(&data), &mut o);
        o.planner.map(|p| p.to_string())
    };
    h.ui(UiCommand::OpenSettings);
    assert_eq!(h.settings().unwrap().planner, None);
    let pick = |text: &str| UiCommand::SetPlanner(Some(text.into()));
    h.ui(pick(" Anthropic:m-1 "));
    let state = h.settings().unwrap();
    assert_eq!(state.planner.as_deref(), Some("anthropic:m-1"));
    assert_eq!(state.trouble, None);
    assert_eq!(kept().as_deref(), Some("anthropic:m-1"));
    // One that can't be read changes nothing, and is not shown back.
    h.ui(pick("sk-ant-x"));
    let state = h.settings().unwrap();
    assert!(!state.trouble.as_ref().unwrap().contains("sk-ant-x"));
    assert_eq!(state.planner.as_deref(), Some("anthropic:m-1"));
    assert_eq!(kept().as_deref(), Some("anthropic:m-1"));
    assert!(!format!("{:?}", pick("sk-ant-x")).contains("sk-ant"));
    h.ui(UiCommand::SetPlanner(None));
    assert_eq!(h.settings().unwrap().planner, None);
    assert_eq!(kept(), None);
    assert!(h.c.planner.is_none());
    // A company can't plan without its key, and another's key is not its key.
    h.ui(pick("anthropic:m-1"));
    h.ui(UiCommand::ForgetKey(crate::keys::Provider::OpenAi));
    assert!(h.c.planner.is_some());
    h.ui(UiCommand::ForgetKey(crate::keys::Provider::Anthropic));
    assert!(h.c.planner.is_none());
    assert_eq!(kept(), None);
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
#[cfg(windows)]
fn cay_is_only_its_setup_until_the_models_arrive_and_the_user_finishes() {
    use crate::doctor::tests::{pin, temp, zip_with_server};
    use crate::fetch::testserver::{Serve, serve};
    use crate::settings::Download;

    let (root, zips) = (temp("first-run"), temp("first-run-zips"));
    let (zip, small) = (zip_with_server(&zips, "cpu"), vec![7u8; 400]);
    let zip_s = serve(zip.clone(), vec![Serve::Status(404), Serve::Honest]);
    let small_s = serve(small.clone(), vec![Serve::Honest]);
    let manifest = crate::install::Manifest {
        router: pin(1, "router.gguf", b"unused"),
        small_router: pin(small_s.port, "small.gguf", &small),
        merged_router: None,
        speech: None,
        cpu: vec![pin(zip_s.port, "cpu.zip", &zip)],
        cuda: vec![],
        vulkan: vec![],
    };
    let mut h = start(Vec::new());
    for id in [h.c.main_id.take(), h.c.stop_id.take()]
        .into_iter()
        .flatten()
    {
        h.c.platform.hotkeys.unregister(id);
    }
    h.c.locked = true;
    h.c.hosts = Hosts::local();
    h.c.files = Some((
        crate::install::Layout { root: root.clone() },
        manifest.clone(),
    ));
    h.c.data = Some(root.clone());
    let (tx, asks) = unbounded();
    h.c.models = Some(Link {
        tx,
        rx: crossbeam_channel::never(),
        thread: std::thread::spawn(|| {}),
    });
    let wait = |h: &mut H| loop {
        let d = h.c.fetched.recv_timeout(WAIT).unwrap();
        h.c.on_fetched(d.clone());
        h.collect();
        if !matches!(d, Download::Running { .. }) {
            return d;
        }
    };
    let saved = || {
        let mut o = crate::args::Options::default();
        prefs::apply(&prefs::file(&root), &mut o);
        o.setup_done
    };

    h.ui(UiCommand::OpenSettings);
    let state = h.settings().unwrap();
    assert!(state.setup.as_ref().unwrap().needed > 0);
    // The shortcuts are free to have, and not yet had.
    assert_eq!(state.hotkey, Some(HOTKEY));
    assert!(h.f.hotkeys.state().registered.is_empty());
    h.line("open x");
    assert!(h.c.tasks.is_empty());
    h.ui(UiCommand::FinishSetup { autostart: true });
    assert!(h.settings().unwrap().setup.is_some(), "nothing can run yet");

    h.ui(UiCommand::Download(None));
    assert!(matches!(wait(&mut h), Download::Failed(_)));
    assert_eq!(saved(), Some(false));
    assert!(asks.is_empty());
    h.ui(UiCommand::Download(None));
    assert_eq!(wait(&mut h), Download::Done);
    // They load at once, so the first command doesn't wait for that.
    assert!(matches!(asks.try_recv(), Ok(ToModels::Press)));
    assert_eq!(h.settings().unwrap().setup.as_ref().unwrap().needed, 0);

    h.ui(UiCommand::FinishSetup { autostart: true });
    let state = h.settings().unwrap();
    assert!(state.setup.is_none());
    assert_eq!(state.autostart, Some(true));
    assert_eq!(h.f.hotkeys.state().registered.len(), 2);
    assert_eq!(saved(), Some(true));
}

// Sound cues.

fn cues(h: &H) -> Vec<String> {
    let calls = h.f.audio.log.calls();
    let cues = calls.iter().filter_map(|c| c.strip_prefix("play_cue("));
    cues.map(|c| c.trim_end_matches(')').to_owned()).collect()
}

/// What the microphone heard, all at this level, as the capture hands it over.
fn captured(h: &mut H, level: i16) {
    let utt = h.c.capture.as_ref().unwrap().0.utt;
    let now = h.now;
    let c = Captured {
        utt,
        audio: Some(vec![level; 16_000]),
        as_paused: false,
    };
    h.c.on_captured(c, now);
    h.collect();
}

#[test]
fn a_press_sounds_listen_once_the_microphone_opens_and_speech_ending_sounds_heard() {
    let mut h = start(vec![]);
    h.down(h.main);
    assert_eq!(cues(&h), [""; 0], "nothing can hear it");
    let mut h = start(vec![]);
    let (tx, _models) = unbounded();
    h.c.models = Some(Link {
        tx,
        rx: crossbeam_channel::never(),
        thread: std::thread::spawn(|| {}),
    });
    h.down(h.main);
    h.up(h.main);
    assert_eq!(cues(&h), ["Listen"]);
    captured(&mut h, 3000);
    assert_eq!(cues(&h), ["Listen", "Heard"]);
}

#[test]
fn silence_and_esc_after_a_press_make_no_sound_of_their_own() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    captured(&mut h, 0);
    assert!(h.events.iter().any(|e| matches!(e, UiEvent::Error { .. })));
    assert_eq!(cues(&h), ["Listen"]);
    let mut h = start(vec![]);
    h.go_typing();
    assert_eq!(cues(&h), ["Listen"]);
}

#[test]
fn only_a_task_whose_last_step_was_verified_sounds_done() {
    let run = |change: fn(&mut Probe)| {
        let mut p = Probe::new(READ, ActionClass::Navigate);
        change(&mut p);
        let mut h = start(vec![p]);
        h.line("read now");
        h.until("end", |e| {
            e.iter()
                .any(|x| matches!(x, UiEvent::Done { .. } | UiEvent::Error { .. }))
        });
        cues(&h)
    };
    assert_eq!(run(|_| {}), ["Done"]);
    assert!(run(|p| p.fail = Some("That can't be done.")).is_empty());
    assert!(run(|p| p.verified = Verified::Unknown(UserText("Maybe.".into()))).is_empty());
}

#[test]
fn a_card_asks_with_a_sound_and_once_more_after_ten_seconds() {
    let mut h = start(vec![delete_probe()]);
    h.line("delete now");
    let card = h.card();
    assert_eq!(cues(&h), ["NeedsYou"]);
    let again = h.c.next_nudge().unwrap();
    assert!(h.c.next_wake().is_some_and(|w| w <= again));
    h.now = again - Duration::from_millis(1);
    h.timer();
    assert_eq!(cues(&h).len(), 1);
    h.now = again;
    h.timer();
    assert_eq!(cues(&h), ["NeedsYou", "NeedsYou"]);
    assert_eq!(h.c.next_nudge(), None);
    h.tick(Duration::from_secs(20));
    h.timer();
    assert!(h.c.has_card(card.id));
    assert_eq!(cues(&h).len(), 2, "never more");
}

#[test]
fn a_card_answered_in_time_does_not_ask_again() {
    let mut h = start(vec![delete_probe()]);
    h.line("delete now");
    let card = h.card();
    let again = h.c.next_nudge().unwrap();
    h.now = card.armed_at + ARM;
    h.press(card.id, false);
    assert_eq!(h.c.next_nudge(), None);
    h.now = again;
    h.timer();
    assert_eq!(cues(&h), ["NeedsYou"]);
}

#[test]
fn a_card_makes_no_sound_for_someone_already_at_the_island() {
    let mut h = start(vec![delete_probe()]);
    h.f.windows.state().foreground = Some(WindowId(99));
    h.line("delete now");
    h.card();
    assert!(cues(&h).is_empty());
    assert_eq!(h.c.next_nudge(), None);
}

#[test]
fn in_front_of_a_fullscreen_game_only_a_card_makes_a_sound_and_only_once() {
    for (sounds, left) in [(Sounds::All, &["NeedsYou"][..]), (Sounds::None, &[])] {
        let mut h = with_game(vec![
            delete_probe(),
            Probe::new(READ, ActionClass::Navigate),
        ]);
        h.c.sounds = sounds;
        h.front(GAME);
        h.line("read now");
        h.until("quiet", |e| {
            e.iter().any(|x| matches!(x, UiEvent::Quiet(_)))
        });
        assert!(cues(&h).is_empty());
        h.line("delete now");
        h.card();
        assert_eq!(h.c.next_nudge(), None);
        h.down(h.stop);
        assert_eq!(cues(&h), left);
    }
}

#[test]
fn a_card_from_before_a_game_does_not_nag_behind_it() {
    let mut h = with_game(vec![delete_probe()]);
    h.line("delete now");
    h.card();
    let again = h.c.next_nudge().unwrap();
    h.front(GAME);
    assert_eq!(
        cues(&h),
        ["NeedsYou", "NeedsYou"],
        "the card, then the game"
    );
    h.now = again;
    h.timer();
    assert_eq!(cues(&h).len(), 2);
}

#[test]
fn the_sounds_setting_keeps_the_two_safety_cues_or_none() {
    for (sounds, left) in [
        (Sounds::Safety, &["NeedsYou", "Stop"][..]),
        (Sounds::None, &[]),
    ] {
        let mut h = start(vec![
            delete_probe(),
            Probe::new(READ, ActionClass::Navigate),
        ]);
        h.c.sounds = sounds;
        h.hearing();
        h.line("read now");
        h.until("done", |e| done_line(e).is_some());
        h.line("delete now");
        h.card();
        h.down(h.main);
        h.down(h.stop);
        assert_eq!(cues(&h), left);
    }
}

// A game with the whole screen.

const GAME: WindowId = WindowId(7);
const DESK: WindowId = WindowId(8);

impl H {
    /// A window comes to the front. The game is whatever has the screen to itself.
    fn front(&mut self, w: WindowId) {
        let state = if w == GAME {
            cay_platform::NotifState::FullscreenD3d
        } else {
            cay_platform::NotifState::AcceptsNotifications
        };
        self.f.shell.state().notif = state;
        self.f.windows.state().foreground = Some(w);
        let now = self.now;
        self.c.on_window(WindowEvent::FocusChanged(w), now);
        self.collect();
    }

    fn cues(&self) -> usize {
        let all = self.f.audio.log.calls();
        all.iter().filter(|c| c.contains("NeedsYou")).count()
    }
}

fn with_game(skills: Vec<Probe>) -> H {
    let h = start(skills);
    for (w, pid) in [(GAME, 70), (DESK, 80)] {
        let p = cay_platform::ProcInfo {
            pid,
            exe: format!(r"C:\Apps\{pid}.exe").into(),
        };
        h.f.processes.state().procs.push(p.clone());
        h.f.windows.state().processes.insert(w, p);
    }
    h
}

fn withheld(ev: &[UiEvent]) -> Vec<bool> {
    let each = |e: &UiEvent| match e {
        UiEvent::Withhold(on) => Some(*on),
        _ => None,
    };
    ev.iter().filter_map(each).collect()
}

#[test]
fn the_island_goes_for_a_game_and_is_back_with_the_next_window() {
    let mut h = with_game(vec![]);
    h.front(DESK);
    h.front(GAME);
    h.front(GAME);
    h.front(DESK);
    h.front(GAME);
    // Cay's own window is not the game.
    h.front(WindowId(99));
    assert_eq!(withheld(&h.events), [true, false, true, false]);
    let icons = h.f.tray.log.calls();
    let icons: Vec<_> = icons.iter().filter(|c| c.contains("set_icon")).collect();
    assert_eq!(icons.len(), 4);
    assert!(icons[0].contains("Dot") && icons[3].contains("Idle"));
    assert_eq!(h.cues(), 0, "nothing waited");
}

#[test]
fn a_game_that_takes_the_screen_later_is_seen_without_a_change_of_window() {
    let mut h = with_game(vec![]);
    h.front(GAME);
    h.front(DESK);
    h.events.clear();
    // Its process is known now; this time it starts in a window.
    h.f.windows.state().foreground = Some(GAME);
    h.c.chains.seen_folder(r"C:\Apps".into(), h.now);
    h.f.shell.state().notif = cay_platform::NotifState::AcceptsNotifications;
    h.c.on_window(WindowEvent::FocusChanged(GAME), h.now);
    h.collect();
    assert!(withheld(&h.events).is_empty());
    h.f.windows.state().full.push(GAME);
    h.c.on_ui(UiCommand::LookAtFront, h.now);
    h.collect();
    assert_eq!(withheld(&h.events), [true]);
    h.f.windows.state().full.clear();
    h.c.on_ui(UiCommand::LookAtFront, h.now);
    h.collect();
    assert_eq!(withheld(&h.events), [true, false]);
}

#[test]
fn what_the_user_says_is_no_game_never_hides_the_island_again_until_they_take_it_back() {
    let data = std::env::temp_dir().join(format!("cay-not-game-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    let mut h = with_game(vec![]);
    h.c.data = Some(data.clone());
    let kept = || {
        let mut o = crate::args::Options::default();
        prefs::apply(&prefs::file(&data), &mut o);
        o.not_games
    };
    h.ui(UiCommand::NotAGame);
    assert!(kept().is_empty(), "nothing hid it yet");
    h.front(GAME);
    // Opening the tray's menu takes the game from the front first.
    h.front(DESK);
    h.ui(UiCommand::NotAGame);
    assert!(!h.c.chains.playing(), "the models may load again");
    assert_eq!(kept(), ["70.exe"]);
    h.front(GAME);
    h.front(DESK);
    assert_eq!(withheld(&h.events), [true, false]);
    h.ui(UiCommand::MayBeAGame("70.exe".into()));
    assert!(kept().is_empty());
    h.front(GAME);
    assert_eq!(withheld(&h.events), [true, false, true]);
    // Said while it still has the screen: the island is back at once.
    h.ui(UiCommand::NotAGame);
    assert_eq!(withheld(&h.events), [true, false, true, false]);
}

#[test]
fn a_game_that_ends_gives_the_island_back() {
    let mut h = with_game(vec![]);
    h.front(GAME);
    h.f.processes.exit(70);
    let signals = h.c.chains.signals.clone();
    h.c.on_signal(signals.recv_timeout(WAIT).unwrap(), h.now);
    h.collect();
    assert_eq!(withheld(&h.events), [true, false]);
}

#[test]
fn a_card_behind_a_game_cues_once_and_a_spoken_yes_never_answers_it() {
    let p = delete_probe();
    let runs = p.runs.clone();
    let mut h = with_game(vec![p]);
    h.hearing();
    h.front(GAME);
    h.line("delete now");
    let card = h.card();
    assert_eq!(h.cues(), 1);
    h.c.tell(UiEvent::Card(Box::new(card.clone())));
    assert_eq!(h.cues(), 1);

    let yes = |h: &mut H, utt: u64, at: Instant| {
        let press = Held {
            session: false,
            utt,
            at,
            target: None,
        };
        h.c.finals.insert(utt, ("delete it".into(), press));
        let u = Utterance {
            utt,
            clarification: false,
        };
        let now = h.now;
        h.c.route_utterance(u, now);
        h.collect();
    };
    h.tick(ARM);
    let over_the_game = h.now;
    yes(&mut h, 1, over_the_game);
    h.front(DESK);
    h.tick(ARM);
    // Begun over the game, heard after it.
    yes(&mut h, 2, over_the_game);
    assert!(h.c.has_card(card.id));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    let now = h.now;
    yes(&mut h, 3, now);
    h.until("done", |ev| done_line(ev).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn over_a_game_a_rule_command_runs_and_says_nothing() {
    let p = Probe::new(READ, ActionClass::Navigate);
    let runs = p.runs.clone();
    let mut h = with_game(vec![p]);
    h.front(GAME);
    h.line("read now");
    h.until("end", |ev| {
        ev.iter().any(|e| matches!(e, UiEvent::Quiet(_)))
    });
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(done_line(&h.events), None);
    assert_eq!(h.cues(), 0);
}

#[test]
fn esc_over_a_game_only_drops_the_capture() {
    let mut h = with_game(vec![]);
    h.hearing();
    h.front(GAME);
    h.down(h.main);
    assert_eq!(h.c.machine_phase(), Phase::Listening);
    h.down(h.esc_id().unwrap());
    assert_eq!(h.c.machine_phase(), Phase::Idle);
    let opens = |e: &UiEvent| matches!(e, UiEvent::OpenTextBox);
    assert!(!h.events.iter().any(opens));
}

#[test]
fn what_a_model_worked_out_over_a_game_waits_with_one_cue() {
    let (mut h, _) = planning(&["here", "done \"The bill is 42 rupees\"", "yes"]);
    h.f.shell.state().notif = cay_platform::NotifState::FullscreenD3d;
    let p = cay_platform::ProcInfo {
        pid: 70,
        exe: r"C:\Apps\70.exe".into(),
    };
    h.f.processes.state().procs.push(p.clone());
    h.f.windows.state().processes.insert(WindowId(1), p);
    h.c.on_window(WindowEvent::FocusChanged(WindowId(1)), h.now);
    h.line("how much is my bill");
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(withheld(&h.events), [true]);
    assert_eq!(h.cues(), 1);
}

fn troubles(h: &H) -> Vec<Option<&'static str>> {
    let of = |e: &UiEvent| match e {
        UiEvent::Trouble(key) => Some(*key),
        _ => None,
    };
    h.events.iter().filter_map(of).collect()
}

#[test]
fn a_missing_microphone_stays_on_the_island_until_one_hears() {
    let mut h = start(vec![]);
    h.hearing();
    h.down(h.main);
    let utt = h.c.capture.as_ref().unwrap().0.utt;
    let silent = |audio| capture::Captured {
        utt,
        audio,
        as_paused: false,
    };
    h.c.on_captured(silent(None), h.now);
    h.collect();
    assert_eq!(troubles(&h), [Some(strings::STATUS_NO_MIC)]);
    h.c.troubles.no_mic = false;
    h.c.tell(UiEvent::Hide);
    h.collect();
    assert_eq!(troubles(&h), [Some(strings::STATUS_NO_MIC), None]);
}

#[test]
fn slower_models_show_until_they_load_in_full() {
    use cay_core::model::{Lifecycle, Line, Tier};
    let mut h = start(vec![]);
    let say = |h: &mut H, m| {
        h.c.on_models(m, h.now);
        h.c.tell(UiEvent::Hide);
    };
    let at = |tier| FromModels::State(Lifecycle::Active { tier });
    say(&mut h, FromModels::Show(Line::SlowerMode));
    say(&mut h, at(Tier::Cpu));
    say(&mut h, at(Tier::Gpu1));
    say(&mut h, FromModels::Show(Line::MemoryLimit));
    say(&mut h, FromModels::State(Lifecycle::Dormant));
    h.collect();
    let want = [
        Some(strings::STATUS_GPU_BUSY),
        None,
        Some(strings::STATUS_MEMORY_LIMIT),
    ];
    assert_eq!(troubles(&h), want);
}

#[test]
fn a_request_nobody_could_plan_says_the_planner_is_off() {
    let mut h = start(vec![]);
    let (ask, _asks) = routed_line(&mut h);
    let result = Routed::NoSkill;
    h.c.on_models(FromModels::Routed { id: ask.id, result }, h.now);
    h.collect();
    assert_eq!(troubles(&h), [Some(strings::STATUS_PLANNER_OFF)]);
    let (mut h, _mind) = planning(&["done \"Found it\"", "yes"]);
    let minds = h.c.planner.as_ref().unwrap().minds.clone();
    minds.trouble.set(Some(strings::STATUS_PLANNER_SIGNED_OUT));
    h.c.tell(UiEvent::Hide);
    h.collect();
    assert_eq!(troubles(&h), [Some(strings::STATUS_PLANNER_SIGNED_OUT)]);
}

// Voice sessions.

/// In a session, with the models' end of the channel, which must stay open.
fn in_session(h: &mut H) -> Receiver<ToModels> {
    let (tx, models) = unbounded();
    h.c.models = Some(Link {
        tx,
        rx: crossbeam_channel::never(),
        thread: std::thread::spawn(|| {}),
    });
    h.ui(UiCommand::ToggleSessions);
    h.down(h.main);
    h.up(h.main);
    assert!(h.c.machine.in_session());
    models
}

impl H {
    fn utt(&self) -> u64 {
        self.c.capture.as_ref().unwrap().0.utt
    }

    fn mic(&mut self, m: FromMic) {
        let now = self.now;
        self.c.on_mic(m, now);
        self.collect();
    }

    /// Says something in a session, half a second from now, and lets it be heard.
    fn says(&mut self, text: &str) {
        self.tick(Duration::from_millis(500));
        let (utt, at) = (self.utt(), self.now);
        self.mic(FromMic::Started { utt, at });
        self.tick(Duration::from_secs(2));
        self.mic(FromMic::Done(Captured {
            utt,
            audio: Some(vec![3000; 16_000]),
            as_paused: false,
        }));
        self.decoded(utt, text);
    }

    fn decoded(&mut self, utt: u64, text: &str) {
        let asked = self.c.hearing.iter().find(|(_, p)| p.utt == utt);
        let id = *asked.expect("a decode").0;
        let result = Decoded::Text(UserText(text.into()));
        let now = self.now;
        self.c.on_models(FromModels::Heard { id, result }, now);
        self.collect();
    }

    /// What the island was told of each thing said, and whether it was for Cay.
    fn heard(&self) -> Vec<(&str, bool)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                UiEvent::Heard { said, ignored } => Some((said.as_str(), !ignored)),
                _ => None,
            })
            .collect()
    }

    /// Lets a planner's answer about whose words they are arrive.
    fn judged(&mut self) {
        let signal = self.c.chains.signals.recv_timeout(WAIT).expect("an answer");
        let now = self.now;
        self.c.on_signal(signal, now);
        self.collect();
    }

    fn aloud(&self) -> Vec<String> {
        let calls = self.f.audio.log.calls();
        calls
            .into_iter()
            .filter(|c| c.starts_with("speak"))
            .collect()
    }
}

#[test]
fn a_session_takes_one_command_after_another_with_one_press() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let runs = read.runs.clone();
    let mut h = start(vec![read]);
    let _models = in_session(&mut h);
    for n in 1..=3 {
        h.says("read now");
        h.until("done", |_| runs.load(Ordering::SeqCst) == n);
        h.until("end", |e| {
            e.iter()
                .filter(|e| matches!(e, UiEvent::Done { .. }))
                .count()
                == n
        });
    }
    assert!(h.c.machine.in_session());
    assert_eq!(h.heard(), [("read now", true); 3]);
    assert_eq!(h.aloud().len(), 3, "{:?}", h.aloud());
    // Its end closes the microphone, and what was said by then still runs.
    h.tick(Duration::from_secs(1));
    h.down(h.main);
    assert!(h.c.capture.is_none() && h.c.session.is_none());
}

#[test]
fn a_session_opens_the_microphone_once_and_takes_no_esc() {
    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    assert_eq!(h.esc_id(), None);
    h.ui(UiCommand::TextBoxClosed { esc: true });
    assert!(
        h.c.machine.in_session(),
        "a text box beside it changes nothing"
    );
    h.ui(UiCommand::EndSession);
    assert!(!h.c.machine.in_session() && h.c.capture.is_none());
    assert!(matches!(h.events.last(), Some(UiEvent::ListeningEnded)));
}

#[test]
fn words_end_a_session_and_so_do_quiet_minutes_a_game_and_a_lost_microphone() {
    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    h.says("that's all");
    assert!(h.c.session.is_none() && h.c.capture.is_none());

    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    let idle = h.c.next_wake().expect("it is timed");
    h.now = idle;
    let utt = h.utt();
    h.mic(FromMic::Started { utt, at: idle });
    h.timer();
    assert!(h.c.machine.in_session(), "not in the middle of a sentence");
    h.c.spoke_up();
    h.now = h.c.next_wake().unwrap();
    h.timer();
    assert!(!h.c.machine.in_session());

    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    let now = h.now;
    h.c.machine_step(Input::GameFront(true), now);
    assert!(h.c.session.is_none() && h.c.capture.is_none());

    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    let utt = h.utt();
    h.mic(FromMic::Lost { utt: utt + 7 });
    assert!(h.c.machine.in_session(), "an older one's");
    h.mic(FromMic::Lost { utt });
    assert!(!h.c.machine.in_session());
    assert!(h.events.iter().any(|e| is_error(e, "microphone")));
}

#[test]
fn a_noise_in_a_session_says_nothing() {
    let mut h = start(vec![]);
    let _models = in_session(&mut h);
    let before = h.events.len();
    h.says("");
    let utt = h.utt();
    h.mic(FromMic::Done(Captured {
        utt,
        audio: Some(vec![0; 16_000]),
        as_paused: false,
    }));
    assert_eq!(h.events.len(), before, "{:?}", &h.events[before..]);
    assert!(h.c.machine.in_session());
}

#[test]
fn a_send_needs_its_whole_phrase_in_a_session() {
    let send = send_probe();
    let runs = send.runs.clone();
    let mut h = start(vec![send]);
    let _models = in_session(&mut h);
    h.says("message Mom");
    h.card();
    for no in ["yes", "send", "ok", "one", "haan"] {
        h.says(no);
        assert_eq!(h.c.cards.len(), 1, "{no}");
        assert_eq!(runs.load(Ordering::SeqCst), 0, "{no}");
    }
    h.says("send it");
    h.until("done", |e| done_line(e).is_some());
    assert_eq!(runs.load(Ordering::SeqCst), 1);
}

#[test]
fn stop_ends_the_work_at_once_and_leaves_the_microphone_open() {
    let mut read = Probe::new(READ, ActionClass::Navigate);
    let gate = Arc::new(Mutex::new(()));
    read.gate = Some(gate.clone());
    let held = gate.lock().unwrap();
    let mut h = start(vec![read]);
    let _models = in_session(&mut h);
    h.says("read now");
    assert_eq!(h.c.tasks.len(), 1);
    // At the pause, before it is sure that no more words come.
    h.tick(Duration::from_secs(1));
    let (utt, at) = (h.utt(), h.now);
    h.mic(FromMic::Started { utt, at });
    let samples = vec![3000; 16_000];
    h.mic(FromMic::Paused { utt, samples });
    let id = h.c.next_route - 1;
    let now = h.now;
    let result = Decoded::Text(UserText("Stop.".into()));
    h.c.on_models(FromModels::Heard { id, result }, now);
    h.collect();
    assert!(h.c.tasks.is_empty(), "{:?}", h.events);
    assert!(h.events.iter().any(|e| matches!(e, UiEvent::Stopped)));
    assert!(h.c.machine.in_session());
    // The same words, once they are all in, do nothing more.
    let told = h.events.len();
    h.mic(FromMic::Done(Captured {
        utt,
        audio: Some(vec![3000; 16_000]),
        as_paused: true,
    }));
    assert_eq!(h.events.len(), told, "{:?}", &h.events[told..]);
    drop(held);
}

#[test]
fn a_planners_question_takes_an_options_name_or_place() {
    for (said, want) in [
        ("the second one", "Rahul Verma"),
        ("Sharma", "Rahul Sharma"),
        ("dusra wala", "Rahul Verma"),
        ("the one from college", "the one from college"),
    ] {
        let ask = "ask \"Which Rahul?\" \"Rahul Sharma\" \"Rahul Verma\"";
        let (mut h, mind) = planning(&["here", ask, "done \"Found\"", "yes"]);
        let _models = in_session(&mut h);
        h.says("find rahul for me please");
        h.card();
        h.says(said);
        h.until("done", |e| {
            done_line(e).is_some_and(|l| l.starts_with("Found"))
        });
        let users = mind.users.lock().unwrap().clone();
        let answer = format!("Their answer: {want}");
        assert!(users[2].contains(&answer), "{said}: {}", users[2]);
    }
}

#[test]
fn words_nobody_meant_for_cay_do_nothing() {
    let (mut h, _) = planning(&["ignore"]);
    let _models = in_session(&mut h);
    h.says("and that is why the bridge fell down");
    h.until("end", |e| e.iter().any(|e| matches!(e, UiEvent::Quiet(_))));
    assert_eq!(done_line(&h.events), None);
    assert!(!h.heard().last().unwrap().1);
    // A stray answer never reaches a planner.
    h.says("yes");
    h.says("the second one");
    assert!(h.c.tasks.is_empty());
}

#[test]
fn more_about_a_goal_reaches_its_planner_and_the_rest_does_not() {
    let (mut h, mind) = planning(&["here", "ask \"Which month?\""]);
    let _models = in_session(&mut h);
    h.says("how much is my bill");
    h.card();
    // Long after the question, so it may be anyone's.
    h.tick(Duration::from_secs(60));
    mind.says.lock().unwrap().push_back("ignore");
    h.says("and that is why the bridge fell down");
    h.judged();
    assert_eq!(h.c.cards.len(), 1, "the question waits");
    let more = ["same", "done \"It is 42\"", "yes"];
    mind.says.lock().unwrap().extend(more);
    h.says("the one from last October");
    h.judged();
    h.until("done", |e| {
        done_line(e).is_some_and(|l| l.starts_with("It is 42"))
    });
    let users = mind.users.lock().unwrap().clone();
    let last = &users[4];
    assert!(last.contains("the one from last October"), "{last}");
    assert!(!last.contains("bridge"), "{last}");
}

#[test]
fn more_about_a_goal_ends_the_question_its_planner_is_at() {
    let (mut h, mind) = planning(&["here"]);
    let _models = in_session(&mut h);
    h.says("how much is my bill");
    let asked = |mind: &Scripted, n| {
        let limit = Instant::now() + WAIT;
        while mind.asked.load(Ordering::SeqCst) < n && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(mind.asked.load(Ordering::SeqCst), n);
    };
    // Its next step, which it would think about for long.
    asked(&mind, 2);
    let more = ["same", "done \"It is 42\"", "yes"];
    mind.says.lock().unwrap().extend(more);
    let readied = mind.readied.lock().unwrap().len();
    h.says("the one from last October");
    h.judged();
    h.until("done", |e| {
        done_line(e).is_some_and(|l| l.starts_with("It is 42"))
    });
    assert_eq!(mind.cancelled.load(Ordering::SeqCst), 1);
    let users = mind.users.lock().unwrap().clone();
    assert!(users[3].contains("the one from last October"), "{users:?}");
    let ended = |e: &UiEvent| matches!(e, UiEvent::Error { .. } | UiEvent::Stopped);
    assert!(!h.events.iter().any(ended), "{:?}", h.events);
    // What asks whose words they are got ready as they began, and not before a goal.
    let whose = mind.systems.lock().unwrap()[2].clone();
    let limit = Instant::now() + WAIT;
    while !mind.readied.lock().unwrap()[readied..].contains(&whose) {
        assert!(Instant::now() < limit, "nobody got it ready");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(!mind.readied.lock().unwrap()[..readied].contains(&whose));
}

#[test]
fn cays_own_voice_is_no_command() {
    let read = Probe::new(READ, ActionClass::Navigate);
    let runs = read.runs.clone();
    let mut h = start(vec![read]);
    let _models = in_session(&mut h);
    h.now = Instant::now();
    h.c.say_aloud("You can read now, and I'll wait.", Mood::Plain);
    h.says("read now");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(h.c.tasks.is_empty());
    let calls = h.f.audio.log.calls();
    assert!(calls.iter().any(|c| c.starts_with("hush")), "{calls:?}");
}

#[test]
fn nothing_is_said_aloud_outside_a_session_or_when_turned_off() {
    let mut h = start(vec![Probe::new(READ, ActionClass::Navigate)]);
    h.line("read now");
    h.until("done", |e| done_line(e).is_some());
    assert!(h.aloud().is_empty());
    let _models = in_session(&mut h);
    h.ui(UiCommand::ToggleAloud);
    h.events.clear();
    h.says("read now");
    h.until("done", |e| done_line(e).is_some());
    assert!(h.aloud().is_empty());
}
