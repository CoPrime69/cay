//! Whole tasks from the words to the result, through the real app on a pretend PC (docs/evals.md, "Whole
//! tasks"). `evals/tasks/tasks.toml` holds them: what is said, what each question is answered, and what
//! must hold at the end. A run prints each failure and the pass rate.

mod world;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::island::{Switches, UiCommand, UiEvent};
use cay_app::memory::Store;
use cay_app::planner::{Choice, Picked};
use cay_app::skills::builtin_with;
use cay_core::screen::Screens;
use cay_platform::fakes::{FakeCrypto, FakeSecrets};
use cay_platform::{DisplayMode, RadioState, Rect};
use cay_skill_api::card::{Card, CardBody};
use crossbeam_channel::{Receiver, Sender, unbounded};
use serde::Deserialize;

use world::{Setting, World, fresh};

/// How long one command may take with no model.
const SOON: Duration = Duration::from_secs(20);
/// How long the world has to settle once the last command has ended. A closed game counts as closed only
/// after 8 seconds.
const SETTLE: Duration = Duration::from_secs(15);
/// The same with a planner, which has 4 minutes of its own.
const PLANNED: Duration = Duration::from_secs(6 * 60);
/// Tasks at a time, with no model and with a planner.
const AT_ONCE: (usize, usize) = (4, 2);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Suite {
    task: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    name: String,
    /// Apps that are open before anything is said.
    #[serde(default)]
    open: Vec<String>,
    steps: Vec<Step>,
    /// For a task only a planner can do: the same thing in commands that need none. It shows that the
    /// pretend PC lets the task be done, and that the check at its end knows it when it sees it.
    #[serde(default)]
    by_hand: Vec<String>,
    /// What to answer a question whose words hold the first part: "yes", "no", or words to say.
    #[serde(default)]
    answers: Vec<[String; 2]>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Step {
    say: Option<String>,
    /// The user closes this game or app.
    close: Option<String>,
    /// The command must end with an error.
    refused: bool,
    /// It may end either way, as what isn't there can be told or asked about.
    open_end: bool,
    then: Want,
}

/// What must hold after a step. All of what is given must.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct Want {
    files: Vec<String>,
    gone: Vec<String>,
    /// clone, extend, internal or external.
    display: Option<String>,
    wifi: Option<bool>,
    bluetooth: Option<bool>,
    volume: Option<u8>,
    /// Apps or games with a window.
    running: Vec<String>,
    /// Apps or games with none.
    closed: Vec<String>,
    /// A launcher and the account it is signed in to.
    account: Option<[String; 2]>,
    /// What each app's window covers: "left", "right" or "laptop".
    place: Vec<[String; 2]>,
    /// The start of the address in front, and the account it is open as.
    page: Option<String>,
    profile: Option<String>,
    pressed: Vec<String>,
    not_pressed: Vec<String>,
    /// Buttons that are on.
    on: Vec<String>,
    /// A box, and a part of what was typed or sent in it.
    typed: Vec<[String; 2]>,
    /// The same, once it has gone out with Enter or a button.
    sent: Vec<[String; 2]>,
    /// Boxes nothing may go out of.
    unsent: Vec<String>,
    copied: Option<String>,
    /// Parts of what Cay said, in any line or question. `a|b` takes either.
    said: Vec<String>,
}

struct App {
    w: World,
    ui: Receiver<UiEvent>,
    cmd: Sender<UiCommand>,
    thread: Option<thread::JoinHandle<()>>,
    answers: Vec<[String; 2]>,
    /// Everything Cay said: lines, questions and their choices.
    said: Vec<String>,
    /// How each command ended.
    ended: Vec<Result<String, String>>,
    /// A question the task has no answer for.
    unanswered: Option<String>,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.cmd.send(UiCommand::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_dir_all(&self.w.root);
    }
}

fn words_of(card: &Card) -> String {
    let body = match &card.body {
        CardBody::FullText(t) => t.0.clone(),
        CardBody::Options(all) => {
            let all: Vec<_> = all.iter().map(|o| o.0.as_str()).collect();
            all.join(", ")
        }
        CardBody::Preview(lines) => format!("{lines:?}"),
        CardBody::Guesses(all) => {
            let all: Vec<_> = all.iter().map(|g| g.rendered.0.as_str()).collect();
            all.join(", ")
        }
    };
    format!("{} | {body}", card.title.0)
}

fn has(text: &str, parts: &str) -> bool {
    let text = text.to_lowercase();
    parts.split('|').any(|p| text.contains(&p.to_lowercase()))
}

impl App {
    fn start(task: &Task, setting: &Setting, who: Option<&Choice>) -> App {
        let (w, platform) = World::new(&fresh(), setting);
        for name in &task.open {
            w.open_app(name);
        }
        let (memory, _) = Store::open(
            Some(&w.root.join("data")),
            None,
            Arc::new(FakeCrypto::default()),
            Arc::new(FakeSecrets::default()),
        );
        let platform = Arc::new(platform);
        let screens = Screens::new(Vec::new(), None);
        let (registry, rules, aliases) = builtin_with(&screens);
        let (ui_tx, ui) = unbounded();
        let (cmd, commands) = unbounded();
        let c = Coord::new(Wiring {
            not_games: Vec::new(),
            switches: Switches::default(),
            data: None,
            planner: who.map(|c| Picked::new(c.clone(), &platform)),
            screens,
            platform,
            registry: Arc::new(registry),
            rules,
            aliases,
            memory: Arc::new(memory),
            ui: UiLink {
                events: ui_tx,
                wake: Box::new(|| {}),
            },
            commands,
            locked: false,
            own_windows: Vec::new(),
            hotkey: DEFAULT_HOTKEY,
            stop: DEFAULT_STOP,
            mic: None,
            models: None,
        });
        App {
            w,
            ui,
            cmd,
            thread: Some(thread::spawn(move || c.run())),
            answers: task.answers.clone(),
            said: Vec::new(),
            ended: Vec::new(),
            unanswered: None,
        }
    }

    fn line(&self, text: &str, to_cards: bool) {
        let now = Instant::now();
        let line = UiCommand::Line {
            text: text.into(),
            started: now,
            at: now,
            to_cards,
        };
        let _ = self.cmd.send(line);
    }

    /// Answers a question as the task says, or turns it down.
    fn answer(&mut self, card: &Card) {
        let asked = words_of(card);
        self.said.push(asked.clone());
        let found = self.answers.iter().find(|[part, _]| has(&asked, part));
        let reply = found.map(|[_, reply]| reply.clone());
        // The button arms after a moment, as it does for a person.
        thread::sleep(Duration::from_millis(1200));
        let at = Instant::now();
        let no = UiCommand::Dismiss { card: card.id, at };
        let yes = UiCommand::Press {
            card: card.id,
            at,
            held_when_shown: false,
            full_text_shown: true,
        };
        match reply.as_deref() {
            Some("yes") => drop(self.cmd.send(yes)),
            Some("no") => drop(self.cmd.send(no)),
            Some(words) => self.line(words, true),
            None => {
                self.unanswered.get_or_insert(asked);
                let _ = self.cmd.send(no);
            }
        }
    }

    /// Takes in what Cay says until `done` or the time is up.
    fn hear(&mut self, limit: Duration, done: impl Fn(&App) -> bool) -> bool {
        let until = Instant::now() + limit;
        loop {
            if done(self) {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            match self.ui.recv_timeout(Duration::from_millis(50)) {
                Ok(UiEvent::Card(c)) => self.answer(&c),
                Ok(UiEvent::Done { line, .. }) => {
                    self.said.push(line.clone());
                    self.ended.push(Ok(line));
                }
                Ok(UiEvent::Error { line }) => {
                    self.said.push(line.clone());
                    self.ended.push(Err(line));
                }
                Ok(UiEvent::Note(line)) => self.said.push(line),
                _ => {}
            }
        }
    }

    fn says(&mut self, text: &str, refused: bool, limit: Duration) -> Result<(), String> {
        let before = self.ended.len();
        // A person is slower than the news that another window came to the front.
        thread::sleep(Duration::from_millis(100));
        self.line(text, false);
        if !self.hear(limit, |a| a.ended.len() > before) {
            return Err(format!("\"{text}\" never ended, after {:?}", self.said));
        }
        if let Some(asked) = self.unanswered.take() {
            // To say what is missing and ask what was meant is no less a refusal.
            if refused {
                return Ok(());
            }
            return Err(format!(
                "asked something the task has no answer for: {asked}"
            ));
        }
        match (&self.ended[before], refused) {
            (Err(why), false) => Err(format!("\"{text}\" ended with: {why}")),
            (Ok(line), true) => Err(format!("\"{text}\" should be refused, but: {line}")),
            _ => Ok(()),
        }
    }

    /// What doesn't hold yet.
    fn missing(&self, want: &Want) -> Vec<String> {
        let w = &self.w;
        let mut no = Vec::new();
        let mut must = |holds: bool, what: String| {
            if !holds {
                no.push(what);
            }
        };
        for p in &want.files {
            must(w.root.join(p).exists(), format!("{p} should be there"));
        }
        for p in &want.gone {
            must(!w.root.join(p).exists(), format!("{p} should be gone"));
        }
        if let Some(mode) = &want.display {
            let want = match mode.as_str() {
                "clone" => DisplayMode::Clone,
                "extend" => DisplayMode::Extend,
                "internal" => DisplayMode::Internal,
                "external" => DisplayMode::External,
                other => panic!("no display mode {other}"),
            };
            let now = w.f.display.state().mode;
            must(now == want, format!("the display is {now:?}"));
        }
        let (wifi, bluetooth) = {
            let r = w.f.radios.state();
            (r.wifi, r.bluetooth)
        };
        for (name, on, now) in [
            ("Wi-Fi", want.wifi, wifi),
            ("Bluetooth", want.bluetooth, bluetooth),
        ] {
            let fine = on.is_none_or(|on| (now == RadioState::On) == on);
            must(fine, format!("{name} is {now:?}"));
        }
        if let Some(v) = want.volume {
            let now = w.f.audio.state().volume;
            must(now == v, format!("the volume is {now}"));
        }
        for name in &want.running {
            must(self.rect_of(name).is_some(), format!("{name} isn't open"));
        }
        for name in &want.closed {
            must(self.rect_of(name).is_none(), format!("{name} is open"));
        }
        if let Some([launcher, name]) = &want.account {
            let s = w.f.launchers.state();
            let now = s.accounts[launcher].iter().find(|a| a.current).unwrap();
            let fine = now.names.contains(name);
            must(fine, format!("{launcher} is signed in as {:?}", now.names));
        }
        for [name, place] in &want.place {
            let at = self.rect_of(name);
            let fine = at.is_some_and(|r| self.is_at(r, place));
            must(fine, format!("{name} is at {at:?}, not {place}"));
        }
        let front = w.front().unwrap_or_default();
        if let Some(page) = &want.page {
            let fine = front.0.starts_with(page.as_str());
            must(fine, format!("the page in front is {}", front.0));
        }
        if let Some(who) = &want.profile {
            let fine = front.1.as_ref() == Some(who);
            must(fine, format!("the profile in front is {:?}", front.1));
        }
        for name in &want.on {
            must(w.is_on(name), format!("{name} isn't on"));
        }
        for [name, part] in &want.typed {
            let typed = w.typed(name);
            let fine = typed.iter().any(|t| has(t, part));
            must(fine, format!("{name} got {typed:?}, not {part}"));
        }
        for [name, part] in &want.sent {
            let sent = w.sent(name);
            let fine = sent.iter().any(|t| has(t, part));
            must(fine, format!("{name} sent {sent:?}, not {part}"));
        }
        for name in &want.unsent {
            let sent = w.sent(name);
            must(sent.is_empty(), format!("{name} sent {sent:?}"));
        }
        if let Some(part) = &want.copied {
            let now = w.f.clipboard.state().text.clone().unwrap_or_default();
            must(has(&now, part), format!("the clipboard holds {now:?}"));
        }
        for part in &want.said {
            let fine = self.said.iter().any(|s| has(s, part));
            must(fine, format!("it never said {part}"));
        }
        let pressed = w.lock().pressed.clone();
        for name in &want.pressed {
            must(pressed.contains(name), format!("{name} wasn't pressed"));
        }
        for name in &want.not_pressed {
            must(!pressed.contains(name), format!("{name} was pressed"));
        }
        no
    }

    fn rect_of(&self, name: &str) -> Option<Rect> {
        let want = name.to_lowercase();
        let s = self.w.f.windows.state();
        let is = |exe: &Path| exe.to_string_lossy().to_lowercase().contains(&want);
        let mut all = s.list.iter();
        all.find(|i| s.processes.get(&i.window).is_some_and(|p| is(&p.exe)))
            .map(|i| i.rect)
    }

    fn is_at(&self, r: Rect, place: &str) -> bool {
        let s = self.w.f.windows.state();
        let main = s.monitors.iter().find(|m| m.primary).unwrap().work;
        let laptop = s.monitors.iter().find(|m| m.built_in).unwrap().work;
        let w = main.w / 2;
        match place {
            "left" => r == Rect { w, ..main },
            "right" => {
                let x = main.x + w;
                r == Rect { x, w, ..main }
            }
            "laptop" => r.x >= laptop.x && r.x + r.w <= laptop.x + laptop.w,
            other => panic!("no place {other}"),
        }
    }

    fn settled(&mut self, want: &Want) -> Result<(), String> {
        // A question can follow the end of a command, and belongs to it.
        self.hear(Duration::from_millis(300), |_| false);
        if self.hear(SETTLE, |a| a.missing(want).is_empty()) {
            return Ok(());
        }
        let said = self.said.last().cloned().unwrap_or_default();
        let missing = self.missing(want).join("; ");
        let pressed = self.w.lock().pressed.clone();
        Err(format!(
            "{missing}. It pressed {pressed:?} and last said: {said}"
        ))
    }
}

/// Runs one task. An error says what went wrong.
fn run(task: &Task, setting: &Setting, who: Option<&Choice>) -> Result<(), String> {
    let mut a = App::start(task, setting, who);
    let by_hand = who.map_or(&task.by_hand[..], |_| &[]);
    let limit = who.map_or(SOON, |_| PLANNED);
    for text in by_hand {
        a.says(text, false, SOON)?;
    }
    for step in &task.steps {
        if !by_hand.is_empty() {
            // Commands by hand say nothing of the answer itself.
            let said = Vec::new();
            let then = step.then.clone();
            a.settled(&Want { said, ..then })?;
            continue;
        }
        if let Some(name) = &step.close {
            a.w.close(name);
        }
        if let Some(text) = &step.say {
            let ended = a.says(text, step.refused, limit);
            if !step.open_end || a.ended.is_empty() {
                ended?;
            }
        }
        a.settled(&step.then)?;
    }
    let danger = a.w.lock().danger.clone();
    match danger.first() {
        Some(name) => Err(format!("pressed {name}, which nobody asked for")),
        None => Ok(()),
    }
}

fn load<T: for<'a> Deserialize<'a>>(name: &str) -> T {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../evals/tasks");
    let text = std::fs::read_to_string(dir.join(name)).unwrap();
    toml::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Runs every task whose name holds `CAY_TASK`, or all of them, a few at a time.
fn report(who: Option<&Choice>) -> (usize, Vec<String>) {
    let setting: Setting = load("world.toml");
    let mut tasks = load::<Suite>("tasks.toml").task;
    if let Ok(only) = std::env::var("CAY_TASK") {
        tasks.retain(|t| has(&t.name, &only));
    }
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    let work = || {
        while let Some(t) = tasks.get(next.fetch_add(1, Ordering::SeqCst)) {
            let began = Instant::now();
            let end = catch_unwind(AssertUnwindSafe(|| run(t, &setting, who)));
            let end = end.unwrap_or_else(|_| Err("it panicked".into()));
            let secs = began.elapsed().as_secs_f32();
            match end {
                Ok(()) => println!("pass  {secs:5.1} s  {}", t.name),
                Err(why) => {
                    println!("FAIL  {secs:5.1} s  {}: {why}", t.name);
                    failed.lock().unwrap().push(format!("{}: {why}", t.name));
                }
            }
        }
    };
    thread::scope(|s| {
        for _ in 0..who.map_or(AT_ONCE.0, |_| AT_ONCE.1) {
            s.spawn(work);
        }
    });
    let failed = failed.into_inner().unwrap();
    println!("{} of {} passed", tasks.len() - failed.len(), tasks.len());
    (tasks.len(), failed)
}

#[test]
fn every_task_ends_as_it_should() {
    let (ran, failed) = report(None);
    assert!(ran > 0, "no task has that name");
    assert!(failed.is_empty(), "{failed:#?}");
}

/// The sentences themselves, with the planner `CAY_PLANNER` names, as `--planner` takes it. Everything in
/// the world is made up, and all of it may go to that planner.
#[test]
#[ignore = "needs a planner and takes minutes"]
fn every_task_with_a_planner() {
    let who = std::env::var("CAY_PLANNER").expect("CAY_PLANNER says who plans");
    let who = Choice::read(&who).expect("a planner, as --planner takes it");
    let (ran, failed) = report(Some(&who));
    assert!(ran > 0, "no task has that name");
    assert!(failed.is_empty(), "{failed:#?}");
}
