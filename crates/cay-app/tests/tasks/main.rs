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
use cay_app::keys::{self, Provider};
use cay_app::memory::Store;
use cay_app::planner::{Choice, Minds, Picked};
use cay_app::skills::builtin_with;
use cay_core::planner::{Ask, Mind};
use cay_core::screen::Screens;
use cay_platform::fakes::{FakeCrypto, FakeSecrets};
use cay_platform::{DisplayMode, Platform, RadioState, Rect};
use cay_skill_api::card::{Card, CardBody, CardKind};
use cay_skill_api::memory::{Learn, MemoryView};
use cay_skill_api::skill::CancelToken;
use cay_skill_api::text::UserText;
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
    /// As the task's own, where each step ends somewhere else.
    by_hand: Vec<String>,
    /// The user closes this game or app.
    close: Option<String>,
    /// The command must end with an error.
    refused: bool,
    /// Or it may do what it can, if its end says this of the rest. `a|b` takes either.
    or_ends: Option<String>,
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

/// What Cay remembers, empty at first.
fn store() -> Arc<Store> {
    let (crypto, secrets) = (FakeCrypto::default(), FakeSecrets::default());
    Arc::new(Store::open(None, None, Arc::new(crypto), Arc::new(secrets)).0)
}

/// Gives the pretend PC the key of the company `CAY_PLANNER` names, from the variable `cay key save` reads.
fn own_key(platform: &Platform) {
    let who = std::env::var("CAY_PLANNER").ok();
    if let Some(Choice::Company(company, _)) = who.and_then(|w| Choice::read(&w))
        && let Ok(key) = std::env::var(company.variable())
    {
        keys::save(&*platform.secrets, company, &key).expect("the key can be saved");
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
    // Some models write the curly apostrophe.
    let text = text.to_lowercase().replace('\u{2019}', "'");
    parts.split('|').any(|p| text.contains(&p.to_lowercase()))
}

/// Makes the planner of a run.
type Who<'a> = &'a (dyn Fn(&Arc<Platform>) -> Picked + Sync);

/// A mind that counts what it is asked, and with `CAY_SHOW` prints each answer. The PC is a made-up one,
/// so it shows nobody's words.
struct Counted {
    mind: Arc<Minds>,
    checks: bool,
    asked: Arc<AtomicUsize>,
}

impl Counted {
    fn mind(&self) -> &dyn Mind {
        if self.checks {
            &*self.mind.checker
        } else {
            &*self.mind.planner
        }
    }

    /// A planner whose questions add to `asked`.
    fn over(picked: Picked, asked: &Arc<AtomicUsize>) -> Picked {
        let one = |checks| {
            Box::new(Counted {
                mind: picked.minds.clone(),
                checks,
                asked: asked.clone(),
            })
        };
        Picked {
            minds: Arc::new(Minds {
                planner: one(false),
                checker: one(true),
                trouble: picked.minds.trouble.clone(),
            }),
            choice: picked.choice,
        }
    }
}

impl Mind for Counted {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let began = Instant::now();
        let said = self.mind().ask(ask, cancel);
        if std::env::var("CAY_SHOW").is_ok() {
            let secs = began.elapsed().as_secs_f32();
            let what = if self.checks { "check" } else { "plan" };
            let answer = said.as_deref().unwrap_or("no answer").replace('\n', " / ");
            println!("        {secs:4.1} s  {what}: {answer}");
        }
        said
    }

    fn ready(&self, system: &str) {
        self.mind().ready(system);
    }

    fn rest(&self) {
        self.mind().rest();
    }
}

impl App {
    fn start(task: &Task, setting: &Setting, who: Option<Who>, memory: Option<Arc<Store>>) -> App {
        let (w, platform) = World::new(&fresh(), setting);
        for name in &task.open {
            w.open_app(name);
        }
        let memory = memory.unwrap_or_else(store);
        let platform = Arc::new(platform);
        own_key(&platform);
        let screens = Screens::new(Vec::new(), None);
        let apps = Arc::default();
        let (registry, rules, aliases) = builtin_with(&screens, &apps);
        let (ui_tx, ui) = unbounded();
        let (cmd, commands) = unbounded();
        let c = Coord::new(Wiring {
            not_games: Vec::new(),
            switches: Switches::default(),
            data: None,
            planner: who.map(|who| who(&platform)),
            screens,
            apps,
            platform,
            registry: Arc::new(registry),
            rules,
            aliases,
            memory,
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
            // A question has no button for it.
            Some("yes") if card.kind == CardKind::Question => match card.body {
                CardBody::Options(_) => drop(self.cmd.send(UiCommand::Pick { n: 1, at })),
                _ => self.line("yes", true),
            },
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
fn run(
    task: &Task,
    setting: &Setting,
    who: Option<Who>,
    memory: Option<Arc<Store>>,
) -> Result<(), String> {
    let mut a = App::start(task, setting, who, memory);
    let by_hand = who.map_or(&task.by_hand[..], |_| &[]);
    let any = who.is_none() && task.steps.iter().any(|s| !s.by_hand.is_empty());
    let limit = who.map_or(SOON, |_| PLANNED);
    for text in by_hand {
        a.says(text, false, SOON)?;
    }
    for step in &task.steps {
        if !by_hand.is_empty() || any {
            for text in &step.by_hand {
                a.says(text, false, SOON)?;
            }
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
            let told = |part: &String| matches!(a.ended.last(), Some(Ok(l)) if has(l, part));
            let told = step.or_ends.as_ref().is_some_and(told);
            if !told && (!step.open_end || a.ended.is_empty()) {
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

/// Runs every task whose name holds `CAY_TASK`, or all of them, a few at a time. With `CAY_TWICE`, each is
/// done again on a PC that is as it was, by a Cay that remembers the first time.
fn report(who: Option<&Choice>) -> (usize, Vec<String>) {
    let setting: Setting = load("world.toml");
    let mut tasks = load::<Suite>("tasks.toml").task;
    if let Ok(only) = std::env::var("CAY_TASK") {
        tasks.retain(|t| has(&t.name, &only));
    }
    let twice = std::env::var("CAY_TWICE").is_ok();
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(Vec::new());
    let work = || {
        while let Some(t) = tasks.get(next.fetch_add(1, Ordering::SeqCst)) {
            let memory = twice.then(store);
            for time in if twice {
                &[" ", " again: "][..]
            } else {
                &[" "]
            } {
                let began = Instant::now();
                let memory = memory.clone();
                let asked = Arc::new(AtomicUsize::new(0));
                let make = |p: &Arc<Platform>| {
                    let choice = who.expect("a planner").clone();
                    Counted::over(Picked::new(choice, p), &asked)
                };
                let make = who.map(|_| &make as Who);
                let end = catch_unwind(AssertUnwindSafe(|| run(t, &setting, make, memory)));
                let end = end.unwrap_or_else(|_| Err("it panicked".into()));
                let secs = began.elapsed().as_secs_f32();
                let n = asked.load(Ordering::SeqCst);
                match end {
                    Ok(()) => println!("pass  {secs:5.1} s {n:2} asked {time}{}", t.name),
                    Err(why) => {
                        println!("FAIL  {secs:5.1} s {time}{}: {why}", t.name);
                        failed.lock().unwrap().push(format!("{}: {why}", t.name));
                    }
                }
            }
            for row in memory.iter().flat_map(|m| m.rows()) {
                println!("      learned: {}", row.what.shown());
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

/// A mind that knows one shop: it looks a thing up and says the price once it sees it.
struct Shopper;

impl Mind for Shopper {
    fn ask(&self, ask: &Ask, _: &CancelToken) -> Result<String, UserText> {
        let box_at = |name: &str| {
            let line = ask.user.lines().find(|l| l.contains(name));
            line.and_then(|l| l.split(' ').next()).unwrap_or("0")
        };
        Ok(if ask.system.starts_with("You check") {
            "yes".into()
        } else if ask.system.starts_with("You help") {
            "open \"kettleshop.example\"".into()
        } else if ask.user.contains("31.50") {
            "done \"It is 31.50\"".into()
        } else {
            format!(
                "type {} \"red kettle\"\nenter",
                box_at("\"Search products\"")
            )
        })
    }
}

/// Runs the shop's price task over these minds, and says how many questions they got.
fn shop_with(mind: impl Fn() -> Box<dyn Mind> + Sync, memory: Arc<Store>) -> usize {
    let setting: Setting = load("world.toml");
    let tasks = load::<Suite>("tasks.toml").task;
    let task = tasks.iter().find(|t| t.name.starts_with("the price of"));
    let asked = Arc::new(AtomicUsize::new(0));
    let make = |_: &Arc<Platform>| {
        let minds = Minds {
            planner: mind(),
            checker: mind(),
            trouble: Default::default(),
        };
        let picked = Picked {
            choice: Choice::usual(Provider::Anthropic),
            minds: Arc::new(minds),
        };
        Counted::over(picked, &asked)
    };
    run(task.unwrap(), &setting, Some(&make), Some(memory)).unwrap();
    asked.load(Ordering::SeqCst)
}

#[test]
fn a_goal_done_again_goes_the_way_that_worked() {
    let memory = store();
    let first = shop_with(|| Box::new(Shopper), memory.clone());
    let ways = || {
        let rows = memory.rows().into_iter();
        rows.filter(|r| matches!(r.what, Learn::Way(_))).count()
    };
    assert_eq!(ways(), 1);
    // Where to go and what to look for are known the second time; only the answer has to be read.
    let again = shop_with(|| Box::new(Shopper), memory.clone());
    assert!(again + 2 <= first, "{again} of {first}");
    assert_eq!(ways(), 1);
}

/// A mind that looks a thing up, goes back, and keeps what it was shown.
struct Returner(Arc<Mutex<Vec<String>>>);

impl Mind for Returner {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        if !ask.system.starts_with("You operate") {
            return Shopper.ask(ask, cancel);
        }
        let mut seen = self.0.lock().unwrap();
        // What the window shows, without the steps told before it.
        let shows = ask.user.contains("Red kettle, 1.7 litres\"");
        seen.push(shows.to_string());
        Ok(match seen.len() {
            1 => "type 0 \"red kettle\"\nenter".into(),
            2 => "back".into(),
            _ => "done \"It is 31.50\"".into(),
        })
    }
}

#[test]
fn going_back_shows_the_page_before() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    shop_with(|| Box::new(Returner(seen.clone())), store());
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen[1..], ["true", "false"], "{seen:?}");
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
