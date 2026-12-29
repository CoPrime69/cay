//! A pretend app behind the `A11y` and `Input` traits, which reacts as a chat app would, and the real
//! scheduler behind a scripted coordinator on the real clock.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cay_platform::fakes::{FakeClipboard, FakeWindows, Fakes};
use cay_platform::{
    A11y, AppInstance, Button, Element, HeldLocks, Input, Integrity, Key, Lock, Mods, Platform,
    PlatformError, Point, Rect, Result, WindowId, WindowInfo,
};
use cay_skill_api::card::{Card, CardBody, Reply};
use cay_skill_api::ids::TaskId;
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::notes::AppNote;
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{CancelToken, ExtensionApi, MemoryView, Skill};

use crate::exec::TaskProvenance;
use crate::exec::screen::StepChooser;
use crate::exec::step::{CardAnswer, Executor, TaskEvent, TaskRun, WorkerCmd};
use crate::exec::testkit::set;
use crate::sched::{Origin, SchedCmd, SchedEvent, Scheduler, TaskKind, TaskSpec, TaskState};
use crate::screen::quick::{quick_manifests, quick_skills};
use crate::screen::{ScreenSend, ScreenStep, Screens, send_manifest};
use crate::skills::SkillRegistry;

pub const WINDOW: WindowId = WindowId(77);
pub const OTHER_WINDOW: WindowId = WindowId(78);
pub const ID: TaskId = TaskId(1);

pub const K_HEADER: u64 = 1;
pub const K_COMPOSE: u64 = 2;
pub const K_SEND: u64 = 3;
pub const K_DOC: u64 = 4;
/// Extra elements a test adds take keys from here.
pub const K_EXTRA: u64 = 10;
const K_MESSAGE: u64 = 1000;

type OnInvoke = Box<dyn FnMut(&mut App, u64) + Send>;
type OnBatch = Box<dyn FnMut(&mut App) + Send>;
/// Answers each card shown, and may change the app first.
type OnCard = Box<dyn FnMut(&Card, &Stage) -> CardAnswer + Send>;
type OnGrant = Box<dyn FnMut(&Stage) + Send>;

/// Everything the pretend app shows and does.
pub struct App {
    pub header: String,
    pub compose: String,
    pub compose_name: String,
    /// The box has no name once something is in it.
    pub name_is_hint: bool,
    pub compose_rect: (i32, i32, i32, i32),
    /// The box has left the screen, as a compose window does when it sends.
    pub compose_gone: bool,
    /// Each read gives new keys and the old ones stop working, as the real reader's do.
    pub rekeys: bool,
    pub read_gen: u64,
    /// The text inside each element that has any, which its name need not mention.
    pub inner: Vec<(u64, String)>,
    /// What else happens when Enter goes in.
    pub after_enter: Option<OnBatch>,
    /// Every read now fails, as a hung app's does.
    pub hung_reads: bool,
    /// Something the user copies just after a paste goes in.
    pub copied_during_paste: Option<String>,
    pub integrity_fails: bool,
    pub messages: Vec<String>,
    pub focused: bool,
    /// The box reports no value, only text inside it.
    pub value_hidden: bool,
    /// What is typed never lands in the box.
    pub typing_lost: bool,
    /// A click in the box does not give it focus.
    pub refuses_focus: bool,
    pub extra: Vec<Element>,
    /// What a test added moves on each time it is looked at.
    pub drifts: bool,
    /// Where something else in the window lies over what is there.
    pub covered: Vec<Rect>,
    /// Elements whose `invoke` works; the rest are `Unsupported`.
    pub invokable: Vec<u64>,
    pub invoked: Vec<u64>,
    /// What each invoke does to the app, beyond the Send button's own.
    pub on_invoke: Option<OnInvoke>,
    pub typed_batches: u32,
    pub enters: Vec<Mods>,
    pub clicks: Vec<Point>,
    pub scrolls: Vec<(Point, i32)>,
    pub pointer: Option<Point>,
    /// Every key pressed, Enter and paste too.
    pub keys: Vec<(Key, Mods)>,
    pub pastes: u32,
    /// A paste goes nowhere, as in an app that refuses it.
    pub paste_lost: bool,
    /// Calls that find a modifier down before it lets go.
    pub modifier_polls: u32,
    /// `Input` sends left to refuse with `Busy`.
    pub busy_sends: u32,
    /// Refuse with `Busy` once a text is this many batches in.
    pub busy_at_batch: Option<u32>,
    /// Enter does nothing, so the text stays in the box.
    pub enter_swallowed: bool,
    /// Enter empties the box but no message shows.
    pub message_hidden: bool,
    /// What happens after the first batch of a text.
    pub on_batch: Option<OnBatch>,
    /// Each `refresh` takes this long.
    pub refresh_delay: Duration,
    pub integrity: Integrity,
    pub trees: u32,
    /// The window shows nothing at all that can be read.
    pub empty: bool,
    /// Another window, which shows nothing either.
    pub blank: Option<WindowId>,
    /// Reads left that show no document: Chromium before its tree is on.
    pub asleep_reads: u32,
    pub released: u32,
    /// Set when an `Input` call found the scheduler not holding `input` for the task.
    pub unheld_press: bool,
    pub clipboard: Option<FakeClipboard>,
    pub windows: Option<FakeWindows>,
    /// What a page still loading shows next, one more with each read.
    pub coming: Vec<Element>,
    /// All the text of the page, for an app that gives it.
    pub page_text: Option<String>,
    /// Ctrl+F turns the box into a find bar with the cursor in it.
    pub find_opens: bool,
    /// Ctrl+A came last, so what goes in next replaces what the box holds.
    pub selected: bool,
}

impl Default for App {
    fn default() -> App {
        App {
            header: "Manan".into(),
            compose: String::new(),
            compose_name: "Type a message".into(),
            name_is_hint: false,
            compose_rect: (260, 650, 500, 40),
            compose_gone: false,
            rekeys: false,
            read_gen: 0,
            inner: Vec::new(),
            after_enter: None,
            hung_reads: false,
            copied_during_paste: None,
            integrity_fails: false,
            messages: Vec::new(),
            focused: false,
            value_hidden: false,
            typing_lost: false,
            refuses_focus: false,
            extra: Vec::new(),
            drifts: false,
            covered: Vec::new(),
            invokable: vec![K_SEND],
            invoked: Vec::new(),
            on_invoke: None,
            typed_batches: 0,
            enters: Vec::new(),
            clicks: Vec::new(),
            scrolls: Vec::new(),
            pointer: None,
            keys: Vec::new(),
            pastes: 0,
            paste_lost: false,
            modifier_polls: 0,
            busy_sends: 0,
            busy_at_batch: None,
            enter_swallowed: false,
            message_hidden: false,
            on_batch: None,
            refresh_delay: Duration::ZERO,
            integrity: Integrity::Medium,
            trees: 0,
            empty: false,
            blank: None,
            asleep_reads: 0,
            released: 0,
            unheld_press: false,
            clipboard: None,
            windows: None,
            coming: Vec::new(),
            page_text: None,
            find_opens: false,
            selected: false,
        }
    }
}

pub fn element(key: u64, role: &str, name: &str, rect: (i32, i32, i32, i32)) -> Element {
    Element {
        key,
        role: role.into(),
        name: name.into(),
        rect: Rect {
            x: rect.0,
            y: rect.1,
            w: rect.2,
            h: rect.3,
        },
        enabled: true,
        ..Element::default()
    }
}

/// Keys of one read differ from another's by this much.
const REKEY: u64 = 1_000_000;

impl App {
    fn elements(&self) -> Vec<Element> {
        let mut out = vec![
            element(K_DOC, "document", "Chat", (0, 0, 900, 700)),
            element(K_HEADER, "text", &self.header, (260, 20, 400, 24)),
        ];
        let mut y = 100;
        for (i, m) in self.messages.iter().enumerate() {
            out.push(element(K_MESSAGE + i as u64, "text", m, (260, y, 400, 20)));
            y += 24;
        }
        if !self.compose_gone {
            let mut c = element(K_COMPOSE, "textbox", &self.compose_name, self.compose_rect);
            c.value = (!self.value_hidden).then(|| self.compose.clone());
            if self.name_is_hint && !self.compose.is_empty() {
                c.name.clear();
            }
            c.focused = self.focused;
            out.push(c);
        }
        if self.value_hidden && !self.compose.is_empty() {
            out.push(element(98, "text", &self.compose, (270, 655, 300, 20)));
        }
        out.push(element(K_SEND, "button", "Send", (770, 650, 60, 40)));
        out.extend(self.extra.iter().cloned());
        out
    }

    fn enter(&mut self, mods: Mods) {
        self.enters.push(mods);
        if !self.enter_swallowed {
            let text = std::mem::take(&mut self.compose);
            if !text.is_empty() && !self.message_hidden {
                self.messages.push(text);
            }
        }
        if let Some(mut f) = self.after_enter.take() {
            f(self);
        }
    }

    /// The key this read's element has underneath, if that read is still the latest.
    fn live_key(&self, key: u64) -> Option<u64> {
        if !self.rekeys {
            return Some(key);
        }
        (key / REKEY == self.read_gen).then_some(key % REKEY)
    }
}

/// The app, shared by its two faces and the test.
#[derive(Clone)]
pub struct Stage {
    pub app: Arc<Mutex<App>>,
    pub holding: Arc<AtomicBool>,
    pub preview: Arc<AtomicBool>,
}

impl Stage {
    pub fn new(app: App) -> Stage {
        Stage {
            app: Arc::new(Mutex::new(app)),
            holding: Arc::default(),
            preview: Arc::default(),
        }
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut App) -> T) -> T {
        f(&mut self.app.lock().unwrap())
    }

    fn pressing(&self, locks: &HeldLocks) -> Result<()> {
        if !locks.holds(&Lock::Input) {
            return Err(PlatformError::NoLock);
        }
        let mut a = self.app.lock().unwrap();
        if !self.holding.load(Ordering::SeqCst) {
            a.unheld_press = true;
        }
        if a.busy_sends > 0 {
            a.busy_sends -= 1;
            return Err(PlatformError::Busy);
        }
        Ok(())
    }
}

impl A11y for Stage {
    fn focused(&self) -> Result<Element> {
        self.with(|a| a.elements().into_iter().find(|e| e.focused))
            .ok_or(PlatformError::NotFound)
    }

    fn tree(&self, root: WindowId, _depth: u8, _budget: Duration) -> Result<Vec<Element>> {
        let mut a = self.app.lock().unwrap();
        if root != WINDOW {
            let blank = a.blank == Some(root);
            return blank.then(Vec::new).ok_or(PlatformError::NotFound);
        }
        a.trees += 1;
        if a.hung_reads {
            return Err(PlatformError::Busy);
        }
        if a.empty {
            return Ok(Vec::new());
        }
        if a.asleep_reads > 0 {
            a.asleep_reads -= 1;
            return Ok(vec![element(90, "button", "Close", (0, 0, 10, 10))]);
        }
        let mut all = a.elements();
        if let Some(next) = a.coming.pop() {
            a.extra.push(next);
        }
        if a.rekeys {
            a.read_gen += 1;
            for e in &mut all {
                e.key += a.read_gen * REKEY;
            }
        }
        Ok(all)
    }

    fn refresh(&self, e: &Element) -> Result<Element> {
        let delay = self.with(|a| a.refresh_delay);
        std::thread::sleep(delay);
        self.with(|a| {
            let key = a.live_key(e.key)?;
            if a.drifts {
                a.extra.iter_mut().for_each(|e| e.rect.x += 3);
            }
            let mut found = a.elements().into_iter().find(|x| x.key == key)?;
            found.key = e.key;
            Some(found)
        })
        .ok_or(PlatformError::NotFound)
    }

    fn inner_text(&self, e: &Element) -> Result<String> {
        self.with(|a| {
            let key = a.live_key(e.key).ok_or(PlatformError::NotFound)?;
            let found = a.inner.iter().find(|(k, _)| *k == key);
            Ok(found.map_or(String::new(), |(_, t)| t.clone()))
        })
    }

    fn reaches(&self, _: &Element, p: Point) -> Result<bool> {
        let over = |r: &Rect| (r.x..r.x + r.w).contains(&p.x) && (r.y..r.y + r.h).contains(&p.y);
        Ok(!self.with(|a| a.covered.iter().any(over)))
    }

    fn document_text(&self, e: &Element) -> Result<String> {
        self.with(|a| {
            let page = a.live_key(e.key) == Some(K_DOC);
            a.page_text.clone().filter(|_| page)
        })
        .ok_or(PlatformError::Unsupported)
    }

    fn invoke(&self, e: &Element) -> Result<()> {
        let mut a = self.app.lock().unwrap();
        let key = a.live_key(e.key).ok_or(PlatformError::NotFound)?;
        if !a.invokable.contains(&key) {
            return Err(PlatformError::Unsupported);
        }
        a.invoked.push(key);
        if key == K_SEND {
            a.enter(Mods::default());
            a.enters.clear();
        }
        if let Some(mut f) = a.on_invoke.take() {
            f(&mut a, key);
            a.on_invoke = Some(f);
        }
        Ok(())
    }

    fn set_value(&self, _: &Element, _: &str) -> Result<()> {
        Err(PlatformError::Unsupported)
    }

    fn integrity(&self, _: WindowId) -> Result<Integrity> {
        if self.with(|a| a.integrity_fails) {
            return Err(PlatformError::Os(5));
        }
        Ok(self.with(|a| a.integrity))
    }

    fn release(&self) {
        self.with(|a| a.released += 1);
    }
}

impl Input for Stage {
    fn type_text(
        &self,
        locks: &HeldLocks,
        s: &str,
        between: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.pressing(locks)?;
        // Two batches, so a test can act between them.
        let mid = s
            .char_indices()
            .nth(s.chars().count() / 2)
            .map_or(0, |x| x.0);
        for (n, part) in [&s[..mid], &s[mid..]].into_iter().enumerate() {
            {
                let mut a = self.app.lock().unwrap();
                if a.busy_at_batch == Some(n as u32) {
                    return Err(PlatformError::Busy);
                }
                if !self.holding.load(Ordering::SeqCst) {
                    a.unheld_press = true;
                }
                if a.focused && !a.typing_lost {
                    if std::mem::take(&mut a.selected) {
                        a.compose.clear();
                    }
                    a.compose.push_str(part);
                }
                a.typed_batches += 1;
                if let Some(mut f) = a.on_batch.take() {
                    f(&mut a);
                }
            }
            between()?;
        }
        Ok(())
    }

    fn key(&self, locks: &HeldLocks, k: Key, mods: Mods) -> Result<()> {
        self.pressing(locks)?;
        let mut a = self.app.lock().unwrap();
        a.keys.push((k, mods));
        match k {
            Key::Enter => a.enter(mods),
            Key::Char('a') if mods.ctrl => a.selected = true,
            Key::Char('f') if mods.ctrl && a.find_opens => {
                a.compose_name = "Find".into();
                a.focused = true;
            }
            Key::Char('v') if mods.ctrl => {
                a.pastes += 1;
                if std::mem::take(&mut a.selected) && !a.paste_lost {
                    a.compose.clear();
                }
                let text = a.clipboard.as_ref().and_then(|c| c.state().text.clone());
                if !a.paste_lost {
                    a.compose.push_str(&text.unwrap_or_default());
                }
                if let Some(copied) = a.copied_during_paste.take()
                    && let Some(c) = &a.clipboard
                {
                    c.state().text = Some(copied);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn pointer(&self) -> Option<Point> {
        self.with(|a| a.pointer)
    }

    fn scroll(&self, locks: &HeldLocks, p: Point, notches: i32) -> Result<()> {
        self.pressing(locks)?;
        self.with(|a| a.scrolls.push((p, notches)));
        Ok(())
    }

    fn click(&self, locks: &HeldLocks, p: Point, _: Button) -> Result<()> {
        self.pressing(locks)?;
        let mut a = self.app.lock().unwrap();
        a.clicks.push(p);
        let (x, y, w, h) = a.compose_rect;
        a.focused = !a.refuses_focus && p.x >= x && p.x < x + w && p.y >= y && p.y < y + h;
        Ok(())
    }

    fn release_all(&self) {}

    fn last_input_age(&self) -> Duration {
        Duration::from_secs(60)
    }

    fn modifier_held(&self) -> bool {
        let mut a = self.app.lock().unwrap();
        let held = a.modifier_polls > 0;
        a.modifier_polls = a.modifier_polls.saturating_sub(1);
        held
    }
}

struct NoMemory;
impl MemoryView for NoMemory {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, _: &str) -> Vec<(cay_skill_api::ids::AliasId, String, String, bool)> {
        Vec::new()
    }
    fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
        None
    }
}

/// What a test sees of a run.
#[derive(Debug, Default)]
pub struct Ran {
    pub state: Option<TaskState>,
    pub titles: Vec<String>,
    pub bodies: Vec<String>,
    pub replies: Vec<Reply>,
    pub failed: Vec<String>,
    pub changed: Vec<String>,
    pub asked: Vec<String>,
    /// What the goal taught.
    pub way: Option<cay_skill_api::memory::Way>,
    pub did: Vec<String>,
    /// What a goal said at its end.
    pub told: Vec<String>,
    pub verified: Vec<String>,
    pub grants: u32,
    pub revoked: u32,
    /// What a preview said: title, whether it would ask, where.
    pub would: Vec<(String, bool, Option<Rect>)>,
}

pub struct Setup {
    pub stage: Stage,
    pub notes: Vec<AppNote>,
    pub vision: Option<Box<dyn crate::screen::VisionSeam>>,
    pub ext: Option<Box<dyn ExtensionApi>>,
    pub on_card: OnCard,
    pub foreground: WindowId,
    /// What is in front covers the screen.
    pub full: bool,
    /// The window the command was given in.
    pub target: Option<WindowId>,
    /// Runs before each grant of `input` reaches the worker, which then has waited this long.
    pub on_input_grant: Option<OnGrant>,
    pub title: String,
    /// A window that is not the foreground one but sits over the whole screen.
    pub over_all: Option<WindowId>,
    pub on_top: Option<(Rect, WindowId)>,
    /// The program the window belongs to, and whether it is a terminal.
    pub program: &'static str,
    pub terminal: bool,
    /// What the user says to each question, in order; with none left they cancel it.
    pub says: Vec<&'static str>,
    /// What the user adds to the goal in place of an answer to each other card, before `on_card` answers.
    pub adds: Vec<&'static str>,
    /// Once it runs: how anything else speaks to the worker.
    pub to_worker: Arc<OnceLock<Sender<WorkerCmd>>>,
}

impl Setup {
    pub fn new(app: App) -> Setup {
        Setup {
            stage: Stage::new(app),
            notes: Vec::new(),
            vision: None,
            ext: None,
            on_card: Box::new(|_, _| CardAnswer::Declined),
            foreground: WINDOW,
            full: false,
            target: Some(WINDOW),
            on_input_grant: None,
            title: "Chat app".into(),
            over_all: None,
            on_top: None,
            program: "chat",
            terminal: false,
            says: Vec::new(),
            adds: Vec::new(),
            to_worker: Arc::default(),
        }
    }

    pub fn saying(mut self, a: CardAnswer) -> Setup {
        self.on_card = Box::new(move |_, _| a);
        self
    }
}

fn platform(stage: &Stage, foreground: WindowId, title: &str) -> (Platform, Fakes) {
    let (mut p, f) = cay_platform::fakes::platform();
    p.a11y = Box::new(stage.clone());
    p.input = Box::new(stage.clone());
    f.windows.state().foreground = Some(foreground);
    f.windows.state().titles.insert(WINDOW, title.into());
    stage.with(|a| {
        a.clipboard = Some(f.clipboard.clone());
        a.windows = Some(f.windows.clone());
    });
    (p, f)
}

/// Runs `body` as the worker while a coordinator drives the real scheduler by the clock.
pub fn drive(
    plan: &Plan,
    mut setup: Setup,
    kind: TaskKind,
    body: impl FnOnce(&Executor, &TaskRun, &mut TaskProvenance, &Screens),
) -> (Ran, Stage, Fakes) {
    let stage = setup.stage.clone();
    let (platform, fakes) = platform(&stage, setup.foreground, &setup.title);
    fakes.windows.state().over_all = setup.over_all;
    if setup.full {
        fakes.windows.state().full.push(setup.foreground);
    }
    fakes.windows.state().on_top = setup.on_top;
    fakes.windows.state().list = vec![WindowInfo {
        window: WINDOW,
        app: AppInstance { pid: 7, started: 1 },
        program: setup.program.into(),
        rect: Rect {
            x: 0,
            y: 0,
            w: 1000,
            h: 800,
        },
        on_screen: true,
        terminal: setup.terminal,
    }];
    let screens = Screens::new(std::mem::take(&mut setup.notes), setup.vision.take());
    let load =
        || ManifestSet::load_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills").as_ref());
    let mut skills: Vec<Arc<dyn Skill>> = vec![
        Arc::new(ScreenStep::new(screens.clone())),
        Arc::new(ScreenSend::new(screens.clone())),
    ];
    skills.extend(quick_skills(&screens));
    let mut manifests = load().unwrap().with(send_manifest()).unwrap();
    for m in quick_manifests() {
        manifests = manifests.with(m).unwrap();
    }
    let reg = SkillRegistry::new(skills, manifests).unwrap();
    let (to_coord, events) = channel();
    let (commands, from_coord) = channel();
    let _ = setup.to_worker.set(commands.clone());
    let ext = setup.ext.take();
    let preview = stage.preview.clone();
    let exec = Executor {
        reg: &reg,
        platform: &platform,
        memory: &NoMemory,
        ext: ext.as_deref(),
        to_coord,
        from_coord,
        waited: Default::default(),
        added: Default::default(),
        preview: &preview,
    };
    let target = setup.target;
    let holding = stage.holding.clone();
    let coord_stage = stage.clone();
    let grant_stage = stage.clone();
    let mut on_card = setup.on_card;
    let mut says = setup.says.into_iter();
    let mut adds = setup.adds.into_iter();
    let mut on_input_grant = setup.on_input_grant;
    let coord = std::thread::spawn(move || {
        let mut sched = Scheduler::new();
        let mut ran = Ran::default();
        let spec = TaskSpec {
            origin: Origin::Command,
            kind,
            after: None,
        };
        let mut wake: Option<Instant> = None;
        let mut deliver = |evs: Vec<SchedEvent>, ran: &mut Ran, wake: &mut Option<Instant>| {
            *wake = None;
            for ev in evs {
                match ev {
                    SchedEvent::Granted {
                        locks, reverify, ..
                    } => {
                        ran.grants += 1;
                        if locks.holds(&Lock::Input)
                            && let Some(f) = &mut on_input_grant
                        {
                            f(&grant_stage);
                        }
                        holding.store(locks.holds(&Lock::Input), Ordering::SeqCst);
                        let _ = commands.send(WorkerCmd::Granted { locks, reverify });
                    }
                    SchedEvent::Revoked { locks, .. } => {
                        ran.revoked += 1;
                        if locks.contains(&Lock::Input) {
                            holding.store(false, Ordering::SeqCst);
                        }
                        let _ = commands.send(WorkerCmd::Revoked(locks));
                    }
                    SchedEvent::Cancel(_) => {
                        let _ = commands.send(WorkerCmd::Cancel);
                    }
                    SchedEvent::State(_, st) => ran.state = Some(st),
                    SchedEvent::WakeAt(t) => *wake = Some(t),
                    _ => {}
                }
            }
        };
        let mut out = Vec::new();
        sched
            .handle(
                SchedCmd::Submit { task: ID, spec },
                Instant::now(),
                &mut out,
            )
            .unwrap();
        deliver(out, &mut ran, &mut wake);
        loop {
            let timeout = wake.map_or(Duration::from_secs(30), |t| {
                t.saturating_duration_since(Instant::now())
            });
            match events.recv_timeout(timeout) {
                Ok(TaskEvent::Sched(cmd)) => {
                    if let SchedCmd::Release { locks, .. } = &cmd
                        && locks.contains(&Lock::Input)
                    {
                        holding.store(false, Ordering::SeqCst);
                    }
                    let mut out = Vec::new();
                    sched
                        .handle(cmd, Instant::now(), &mut out)
                        .expect("a command the scheduler takes");
                    deliver(out, &mut ran, &mut wake);
                }
                Ok(TaskEvent::Card(c)) if matches!(c.accepts, Reply::Words(_)) => {
                    ran.asked.push(c.title.0.clone());
                    let shown = c.armed_at;
                    let _ = commands.send(match says.next() {
                        Some(text) => WorkerCmd::Said {
                            shown,
                            text: cay_skill_api::text::UserText(text.into()),
                        },
                        None => WorkerCmd::Card {
                            shown,
                            answer: CardAnswer::Declined,
                        },
                    });
                }
                Ok(TaskEvent::Card(c)) => {
                    ran.titles.push(c.title.0.clone());
                    ran.replies.push(c.accepts.clone());
                    ran.bodies.push(match &c.body {
                        CardBody::FullText(t) => t.0.clone(),
                        CardBody::Preview(lines) => format!("{lines:?}"),
                        _ => String::new(),
                    });
                    if let Some(text) = adds.next() {
                        let text = cay_skill_api::text::UserText(text.into());
                        let _ = commands.send(WorkerCmd::Added(text));
                        continue;
                    }
                    let answer = on_card(&c, &coord_stage);
                    let _ = commands.send(WorkerCmd::Card {
                        shown: c.armed_at,
                        answer,
                    });
                }
                Ok(TaskEvent::Failed { why, .. }) => ran.failed.push(why.0),
                Ok(TaskEvent::Changed { why, .. }) => ran.changed.push(why.0),
                Ok(TaskEvent::Asked { why, did, .. }) => {
                    ran.asked.push(why.0);
                    ran.did = did.into_iter().map(|d| d.0).collect();
                }
                Ok(TaskEvent::Verified { verified, .. }) => {
                    ran.verified.push(format!("{verified:?}"));
                }
                Ok(TaskEvent::Would {
                    title, asks, at, ..
                }) => ran.would.push((title.0, asks, at)),
                Ok(TaskEvent::Told { line, .. }) => ran.told.push(line.0),
                Ok(TaskEvent::Commands { commands, .. }) => {
                    ran.told.extend(commands.into_iter().map(|c| c.0));
                }
                Ok(TaskEvent::NotMine(_)) => ran.told.push("not mine".into()),
                Ok(
                    TaskEvent::Doing { .. }
                    | TaskEvent::Undo { .. }
                    | TaskEvent::Timed { .. }
                    | TaskEvent::Withdrawn(_),
                ) => {}
                Ok(TaskEvent::Went { did, way, .. }) => {
                    ran.did = did.into_iter().map(|d| d.0).collect();
                    ran.way = way.map(|w| *w);
                }
                Err(RecvTimeoutError::Timeout) => {
                    let mut out = Vec::new();
                    sched
                        .handle(SchedCmd::Tick, Instant::now(), &mut out)
                        .unwrap();
                    deliver(out, &mut ran, &mut wake);
                }
                Err(RecvTimeoutError::Disconnected) => return ran,
            }
        }
    });
    let run = TaskRun {
        id: ID,
        plan,
        profile: Some(cay_skill_api::ids::ProfileId("Default".into())),
        target,
        cancel: CancelToken::new(),
        start: 0,
    };
    let mut prov = TaskProvenance::new(plan, set());
    body(&exec, &run, &mut prov, &screens);
    drop(exec);
    (coord.join().unwrap(), stage, fakes)
}

/// Runs a plan through the plain executor, as a coordinator would a `screen.send`.
pub fn run_plan(plan: &Plan, setup: Setup) -> (Ran, Stage, Fakes) {
    drive(plan, setup, TaskKind::Plain, |e, r, p, _| e.run_task(r, p))
}

/// Runs the screen loop.
pub fn run_loop(plan: &Plan, setup: Setup, chooser: &mut dyn StepChooser) -> (Ran, Stage, Fakes) {
    drive(plan, setup, TaskKind::Loop, |e, r, p, s| {
        e.run_screen_task(r, p, s, chooser);
    })
}
