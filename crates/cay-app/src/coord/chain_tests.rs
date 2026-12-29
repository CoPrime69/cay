//! Whole lines through the real skills, over fake devices.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use cay_platform::fakes::{self, Fakes};
use cay_platform::{
    AppInstance, InstalledApp, LauncherAccount, Monitor, ProcInfo, Rect, Title, WindowEvent,
    WindowId, WindowInfo,
};
use crossbeam_channel::{Receiver, Sender, unbounded};

use super::chains::Signal;
use super::*;
use crate::island::{UiCommand, UiEvent};
use crate::skills::{Places, builtin_with};

const WAIT: Duration = Duration::from_secs(15);
const GAME: u32 = 70;

struct H {
    c: Coord,
    f: Fakes,
    ui: Receiver<UiEvent>,
    _cmd: Sender<UiCommand>,
    events: Vec<UiEvent>,
    now: Instant,
}

fn start() -> H {
    let (platform, f) = fakes::platform();
    let screens = cay_core::screen::Screens::new(Vec::new(), None);
    let apps = Arc::default();
    let (registry, rules, aliases) = builtin_with(&screens, &apps);
    let (events, ui) = unbounded();
    let (_cmd, commands) = unbounded();
    let key = cay_platform::Key::Space;
    let mods = cay_platform::Mods {
        ctrl: true,
        alt: true,
        shift: false,
        win: false,
    };
    let c = Coord::new(Wiring {
        planner: None,
        screens,
        apps,
        switches: Default::default(),
        data: None,
        platform: Arc::new(platform),
        registry: Arc::new(registry),
        rules,
        aliases,
        memory: Arc::new(Places { projects: None }),
        ui: UiLink {
            events,
            wake: Box::new(|| {}),
        },
        commands,
        locked: false,
        own_windows: vec![WindowId(99)],
        hotkey: cay_platform::Chord { mods, key },
        stop: cay_platform::Chord {
            mods: cay_platform::Mods {
                shift: true,
                ..mods
            },
            key,
        },
        mic: None,
        not_games: Vec::new(),
        models: None,
    });
    f.launchers.state().titles.push(Title {
        name: "Star Farm".into(),
        id: "7".into(),
        launcher: "Arcade".into(),
        folder: PathBuf::from(r"C:\Games\Star Farm"),
    });
    let account = |id: &str, name: &str, current| LauncherAccount {
        id: id.into(),
        names: vec![name.into()],
        current,
    };
    f.launchers.state().accounts.insert(
        "Arcade".into(),
        vec![account("1", "owl", true), account("2", "heron", false)],
    );
    for name in ["Painter", "Mailer"] {
        f.shell.state().apps.push(InstalledApp {
            name: name.into(),
            id: name.into(),
            exe: Some(format!(r"C:\Apps\{name}.exe").into()),
        });
    }
    H {
        c,
        f,
        ui,
        _cmd,
        events: Vec::new(),
        now: Instant::now(),
    }
}

impl H {
    fn say(&mut self, text: &str, to_cards: bool) {
        let at = self.now;
        let cmd = UiCommand::Line {
            text: text.into(),
            started: at,
            at,
            to_cards,
        };
        self.c.on_ui(cmd, at);
    }

    /// Handles what the threads send until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&H) -> bool) {
        let limit = Instant::now() + WAIT;
        loop {
            self.events.extend(self.ui.try_iter());
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < limit,
                "no {what}: {:?}, {:?}, {:?}",
                self.calls(),
                self.events,
                self.lines()
            );
            let (tasks, signals) = (self.c.task_events().clone(), self.c.chains.signals.clone());
            self.now = self.now.max(Instant::now());
            let now = self.now;
            if self.c.sched_wake.is_some_and(|at| at <= now) {
                self.c.on_timer(now);
            }
            crossbeam_channel::select! {
                recv(tasks) -> e => self.c.on_task(e.unwrap(), now),
                recv(signals) -> e => self.c.on_signal(e.unwrap(), now),
                default(Duration::from_millis(10)) => {}
            }
        }
    }

    fn question(&self, part: &str) -> bool {
        let asks = |e: &UiEvent| matches!(e, UiEvent::Card(c) if c.title.0.contains(part));
        self.events.iter().any(asks)
    }

    fn lines(&self) -> Vec<&str> {
        let all = self.events.iter();
        all.filter_map(|e| match e {
            UiEvent::Done { line, .. } | UiEvent::Error { line } | UiEvent::Note(line) => {
                Some(line.as_str())
            }
            _ => None,
        })
        .collect()
    }

    fn told(&self, part: &str) -> bool {
        self.lines().iter().any(|l| l.contains(part))
    }

    fn calls(&self) -> Vec<String> {
        let f = &self.f;
        [
            f.launchers.log.calls(),
            f.shell.log.calls(),
            f.radios.log.calls(),
            f.windows.log.calls(),
        ]
        .concat()
    }

    fn did(&self, call: &str) -> bool {
        self.calls().iter().any(|c| c.contains(call))
    }

    /// Puts a program's window on the screen.
    fn opens(&mut self, pid: u32, exe: &str, window: u64) {
        let p = ProcInfo {
            pid,
            exe: exe.into(),
        };
        let window = WindowId(window as _);
        self.f.processes.state().procs.push(p.clone());
        let mut w = self.f.windows.state();
        w.processes.insert(window, p);
        w.titles.insert(window, String::new());
        w.list.push(WindowInfo {
            window,
            app: AppInstance { pid, started: 1 },
            program: exe
                .rsplit('\\')
                .next()
                .unwrap()
                .trim_end_matches(".exe")
                .to_lowercase(),
            rect: rect(0, 0, 800, 600),
            on_screen: true,
            terminal: false,
        });
    }

    fn closes(&mut self, pid: u32) {
        self.f.processes.state().procs.retain(|p| p.pid != pid);
        self.f.windows.state().list.retain(|w| w.app.pid != pid);
        self.f.processes.exit(pid);
    }
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

#[test]
fn a_launch_asks_which_account_then_the_rest_follows_the_game() {
    let mut h = start();
    h.say(
        "Launch star farm, turn Wi-Fi off after the game launches, back on when it closes",
        false,
    );
    h.until("question", |h| h.question("account"));
    assert!(!h.did("start("), "{:?}", h.calls());
    h.say("not the owl one", true);
    h.until("launch", |h| h.did("start("));
    assert!(h.did("use_account(Arcade, 2)"), "{:?}", h.calls());
    h.until("wait", |h| h.told("turn Wi-Fi off"));
    assert!(!h.did("set_wifi"), "{:?}", h.calls());

    h.opens(GAME, r"C:\Games\Star Farm\farm.exe", 5);
    h.until("wifi off", |h| {
        h.f.radios.state().wifi == cay_platform::RadioState::Off
    });
    h.until("second wait", |h| h.told("turn Wi-Fi on"));
    h.closes(GAME);
    h.until("wifi on", |h| {
        h.f.radios.state().wifi == cay_platform::RadioState::On
    });
}

#[test]
fn a_game_opens_on_the_account_said_however_it_is_asked_for() {
    for line in [
        "launch star farm from heron account",
        "start up star farm from heron account",
        "Hi, could you please start up Star Farm on my heron account?",
    ] {
        let mut h = start();
        h.say(line, false);
        h.until("launch", |h| h.did("start("));
        assert!(h.did("use_account(Arcade, 2)"), "{line}: {:?}", h.calls());
        assert!(!h.question("account"), "{line}");
    }
}

#[test]
fn later_is_asked_about_and_a_timer_runs_it() {
    let mut h = start();
    h.say("turn bluetooth off and back on later", false);
    h.until("question", |h| h.question("turn bluetooth on"));
    assert_eq!(
        h.f.radios.state().bluetooth,
        cay_platform::RadioState::On,
        "nothing runs before the answer"
    );
    h.say("2", true);
    h.until("off", |h| {
        h.f.radios.state().bluetooth == cay_platform::RadioState::Off
    });
    h.until("wait", |h| h.told("turn bluetooth on"));
    let wake = h.c.chains.next_wake().expect("a timer");
    assert!(wake > h.now + Duration::from_secs(50 * 60));
    h.now = wake;
    h.c.on_timer(wake);
    h.until("on", |h| {
        h.f.radios.state().bluetooth == cay_platform::RadioState::On
    });
}

#[test]
fn stop_ends_what_was_still_waiting_and_says_so() {
    let mut h = start();
    h.say("turn wifi off in 10 minutes", false);
    h.until("wait", |h| h.told("turn wifi off"));
    let now = h.now;
    h.c.on_ui(UiCommand::Stop, now);
    h.until("dropped", |h| h.told("I won't do this now: turn wifi off"));
    assert!(h.c.chains.next_wake().is_none());
    assert!(!h.did("set_wifi"));
}

#[test]
fn after_a_wait_even_a_plain_next_step_needs_a_skill_that_may_run_alone() {
    let mut h = start();
    h.say(
        "turn wifi off in 10 minutes and then make a folder called demo",
        false,
    );
    h.until("wait", |h| h.told("turn wifi off"));
    let wake = h.c.chains.next_wake().expect("a timer");
    h.now = wake;
    h.c.on_timer(wake);
    h.until("refusal", |h| h.told("while you are here"));
    assert!(h.did("set_wifi"));
}

#[test]
fn a_step_that_fails_takes_the_rest_with_it() {
    let mut h = start();
    h.say("launch nosuchthing and turn wifi off when it opens", false);
    h.until("dropped", |h| h.told("I won't do this now: turn wifi off"));
}

#[test]
fn windows_go_side_by_side_on_one_screen_and_another_on_the_laptop() {
    let mut h = start();
    let screens = [
        (rect(0, 0, 1920, 1040), true, false),
        (rect(-1536, 0, 1536, 824), false, true),
    ];
    h.f.windows.state().monitors = screens
        .map(|(work, primary, built_in)| Monitor {
            work,
            primary,
            built_in,
        })
        .to_vec();
    h.opens(1, r"C:\Apps\Painter.exe", 11);
    h.opens(2, r"C:\Apps\Mailer.exe", 12);
    h.opens(3, r"C:\Games\Star Farm\farm.exe", 13);
    h.say(
        "split screen between painter and mailer and keep star farm on my laptop's screen",
        false,
    );
    h.until("done", |h| h.told("") && h.calls().len() >= 3);
    let list = h.f.windows.state().list.clone();
    let at = |w| list.iter().find(|i| i.window == WindowId(w)).unwrap().rect;
    assert_eq!(at(11), rect(0, 0, 960, 1040));
    assert_eq!(at(12), rect(960, 0, 960, 1040));
    assert!(at(13).x < 0, "{:?}", at(13));
}

#[test]
fn a_question_about_an_app_gets_its_icon_after_the_card() {
    let mut h = start();
    h.f.shell.state().apps.push(InstalledApp {
        name: "Star Farm".into(),
        id: "shortcut".into(),
        exe: None,
    });
    let icon = cay_platform::Icon::Letter('*');
    let from = cay_platform::IconOf::App("shortcut".into());
    h.f.shell.state().icons.push((from, icon));
    h.say("launch star farm", false);
    h.until("question", |h| h.question("account"));
    let icon = |e: &UiEvent| matches!(e, UiEvent::Icon(..));
    h.until("icon", |h| h.events.iter().any(icon));
    let card = |e: &UiEvent| matches!(e, UiEvent::Card(_));
    let at = |f: &dyn Fn(&UiEvent) -> bool| h.events.iter().position(f);
    assert!(at(&card) < at(&icon), "the card did not wait for it");
}

#[test]
fn an_icon_read_after_its_card_has_gone_goes_nowhere() {
    let mut h = start();
    h.say("launch star farm", false);
    let tasks = h.c.task_events();
    let card = loop {
        h.events.extend(h.ui.try_iter());
        let shown = h.events.iter().find_map(|e| match e {
            UiEvent::Card(c) => Some(c.id),
            _ => None,
        });
        if let Some(id) = shown {
            break id;
        }
        let e = tasks.recv_timeout(WAIT).unwrap();
        h.c.on_task(e, h.now);
    };
    let now = h.now;
    h.c.answer_card(card, CardAnswer::Declined, now);
    let late = h.c.chains.signals.recv_timeout(WAIT).unwrap();
    let Signal::Icon(about, _) = late else {
        panic!("not an icon");
    };
    h.c.icon_read(about, Some(cay_platform::Icon::Letter('*')));
    assert!(!h.ui.try_iter().any(|e| matches!(e, UiEvent::Icon(..))));
}

#[test]
fn any_launchers_game_in_front_frees_the_models_until_it_ends() {
    let mut h = start();
    let (tx, asked) = unbounded();
    let (_keep, rx) = unbounded();
    h.c.models = Some(Link {
        tx,
        rx,
        thread: std::thread::spawn(|| {}),
    });
    h.opens(4, r"C:\Apps\Painter.exe", 14);
    h.opens(GAME, r"C:\Games\Star Farm\bin\farm.exe", 15);
    let front = |h: &mut H, w| {
        let now = h.now;
        h.c.on_window(WindowEvent::FocusChanged(WindowId(w)), now);
    };
    let games = |asked: &Receiver<ToModels>| -> Vec<(u32, bool)> {
        let all = asked.try_iter();
        all.filter_map(|m| match m {
            ToModels::Game { pid, on } => Some((pid, on)),
            _ => None,
        })
        .collect()
    };
    front(&mut h, 14);
    assert_eq!(games(&asked), []);
    front(&mut h, 15);
    front(&mut h, 14);
    front(&mut h, 15);
    assert_eq!(games(&asked), [(GAME, true)]);
    h.closes(GAME);
    h.until("end", |h| !h.c.chains.playing());
    assert_eq!(games(&asked), [(GAME, false)]);
}

impl H {
    /// The words of press 1 so far, all but the last `open` of them settled.
    fn hears(&mut self, text: &str, open: usize) {
        // They speak, so they don't type.
        self.f.input.state().last_input_age = TYPING_QUIET * 2;
        let settled = text.split_whitespace().count() - open;
        self.c.begin_early(1, text, settled, self.now);
    }

    /// The words press 1 ends with, as an utterance's turn takes them.
    fn ends(&mut self, text: &str) {
        let press = Held {
            session: false,
            utt: 1,
            at: self.now,
            target: None,
        };
        self.c.finals.insert(1, (text.into(), press));
        let u = cay_core::input::Utterance {
            utt: 1,
            clarification: false,
        };
        self.c.route_utterance(u, self.now);
    }

    fn launches(&self, name: &str) -> usize {
        let call = format!("launch_app({name:?}");
        self.calls().iter().filter(|c| c.starts_with(&call)).count()
    }
}

#[test]
fn an_app_opens_once_the_next_command_begins_and_never_twice() {
    let mut h = start();
    h.hears("open painter", 0);
    h.hears("open painter and", 0);
    h.hears("open painter and set", 1);
    assert_eq!(h.launches("Painter"), 0, "it could still be one name");
    h.hears("open painter and set the volume", 0);
    h.until("launch", |h| h.launches("Painter") == 1);
    h.opens(4, r"C:\Apps\Painter.exe", 14);
    assert_eq!(h.f.audio.state().volume, 50, "only opening starts early");
    h.ends("Open Painter, and set the volume to 30");
    h.until("volume", |h| h.f.audio.state().volume == 30);
    h.until("end", |h| h.c.tasks.is_empty());
    assert_eq!(h.launches("Painter"), 1);
    assert!(h.c.chains.next_wake().is_none());
}

#[test]
fn what_could_ask_or_wait_does_not_start_early() {
    for text in [
        // Two accounts.
        "open star farm and mute it",
        "open painter in 10 minutes and open mailer",
        "open nowhere and open painter",
        "mute and open painter",
        "delete the notes file and open painter",
    ] {
        let mut h = start();
        h.hears(text, 0);
        assert!(h.c.tasks.is_empty(), "{text}");
    }
    let mut h = start();
    h.c.preview.store(true, Ordering::SeqCst);
    h.hears("open painter and open mailer", 0);
    assert!(h.c.tasks.is_empty(), "preview only");
}

#[test]
fn words_that_end_differently_run_as_if_nothing_had_begun() {
    let mut h = start();
    h.hears("open painter and set", 0);
    h.until("launch", |h| h.launches("Painter") == 1);
    h.opens(4, r"C:\Apps\Painter.exe", 14);
    h.ends("open mailer and set the volume to 30");
    h.until("volume", |h| h.f.audio.state().volume == 30);
    assert_eq!((h.launches("Painter"), h.launches("Mailer")), (1, 1));
}

#[test]
fn a_press_taken_back_runs_no_more() {
    let mut h = start();
    h.hears("open painter and open mailer and", 0);
    h.c.drop_begun();
    h.until("launch", |h| h.launches("Painter") == 1);
    h.opens(4, r"C:\Apps\Painter.exe", 14);
    h.until("end", |h| h.c.tasks.is_empty());
    assert_eq!((h.launches("Painter"), h.launches("Mailer")), (1, 0));
}

/// Answers from a script and keeps what it was asked.
#[derive(Clone, Default)]
struct Told(Arc<std::sync::Mutex<(VecDeque<&'static str>, Vec<String>)>>);

impl cay_core::planner::Mind for Told {
    fn ask(
        &self,
        ask: &cay_core::planner::Ask,
        _: &CancelToken,
    ) -> std::result::Result<String, UserText> {
        let mut s = self.0.lock().unwrap();
        s.1.push(ask.user.to_owned());
        let next = s.0.pop_front();
        next.map(str::to_owned)
            .ok_or_else(|| UserText("The script is over.".into()))
    }
}

#[test]
fn a_planner_says_what_to_open_while_a_goal_is_being_said() {
    let mut h = start();
    let mind = Told::default();
    let says = ["open \"painter\"", "here", "ask \"stuck\""];
    mind.0.lock().unwrap().0.extend(says);
    h.c.planner = Some(crate::planner::Picked {
        choice: crate::planner::Choice::usual(crate::keys::Provider::Anthropic),
        minds: Arc::new(crate::planner::Minds {
            planner: Box::new(mind.clone()),
            checker: Box::new(mind.clone()),
            trouble: Default::default(),
        }),
    });
    // A command Cay knows by itself stays here.
    h.hears("turn the volume up", 0);
    h.hears("turn the volume up now", 0);
    assert!(mind.0.lock().unwrap().1.is_empty());
    h.hears("make my painter", 0);
    h.hears("make my painter drawing", 0);
    h.hears("make my painter drawing look", 0);
    h.until("launch", |h| h.launches("Painter") == 1);
    h.opens(4, r"C:\Apps\Painter.exe", 14);
    let mut a11y = h.f.a11y.state();
    a11y.tree.insert(WindowId(14), Vec::new());
    a11y.integrity
        .insert(WindowId(14), cay_platform::Integrity::Medium);
    drop(a11y);
    h.c.on_window(WindowEvent::FocusChanged(WindowId(14)), h.now);
    h.ends("Make my painter drawing look old");
    h.until("question", |h| h.told("stuck"));
    let asked = mind.0.lock().unwrap().1.clone();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(
        asked[0].starts_with("Goal: make my painter drawing\n"),
        "{asked:?}"
    );
    assert!(asked[1].contains("look old"), "{asked:?}");
    for later in &asked[1..] {
        let done = "already did this much of it: open painter";
        assert!(later.contains(done), "{later}");
    }
    assert_eq!(h.launches("Painter"), 1);
}

/// One whose planner says these lines, and then has no more to say.
fn planning(says: &[&'static str]) -> H {
    let mut h = start();
    let mind = Told::default();
    mind.0.lock().unwrap().0.extend(says);
    h.c.planner = Some(crate::planner::Picked {
        choice: crate::planner::Choice::usual(crate::keys::Provider::Anthropic),
        minds: Arc::new(crate::planner::Minds {
            planner: Box::new(mind.clone()),
            checker: Box::new(mind),
            trouble: Default::default(),
        }),
    });
    h
}

fn wifi_is_on(h: &H) -> bool {
    h.f.radios.state().wifi == cay_platform::RadioState::On
}

#[test]
fn a_part_that_stands_apart_runs_after_one_that_failed() {
    // Painter is not open, so closing it fails.
    for line in [
        "close painter and turn wifi off",
        "close painter, turn wifi off",
        "close painter, close mailer and turn wifi off",
    ] {
        let mut h = start();
        h.say(line, false);
        h.until("wifi off", |h| !wifi_is_on(h));
        h.until("what failed, at the end", |h| {
            h.lines()
                .last()
                .is_some_and(|l| l.starts_with("This part didn't work: close painter"))
        });
        assert!(!h.told("I won't do this now"), "{line}: {:?}", h.lines());
        assert!(!h.c.chains.is_waiting(), "{line}");
    }
}

#[test]
fn a_part_that_may_lean_on_the_one_that_failed_is_dropped_and_named() {
    for line in [
        "close painter, then turn wifi off",
        "close painter and then turn wifi off",
        "close painter but turn wifi off",
        "close painter then open mailer and turn wifi off",
        "close painter and turn wifi off in 10 minutes",
    ] {
        let mut h = start();
        h.say(line, false);
        h.until("dropped", |h| h.told("I won't do this now"));
        h.until("end", |h| h.c.tasks.is_empty());
        assert!(h.told("turn wifi off"), "{line}: {:?}", h.lines());
        assert!(wifi_is_on(&h), "{line}");
        assert!(!h.c.chains.is_waiting(), "{line}");
    }
}

#[test]
fn what_a_planner_made_of_a_line_is_held_to_the_users_own_words() {
    // The planner has nothing to say to the first part, so it fails.
    const TWO: &str = "do \"start a maths video\"\ndo \"turn wifi off\"";
    for (line, says, runs) in [
        ("start a maths video and turn wifi off", TWO, true),
        ("Hi, start a maths video, turn wifi off please", TWO, true),
        ("start a maths video, then turn wifi off", TWO, false),
        (
            "start a maths video and turn wifi off once it plays",
            TWO,
            false,
        ),
        ("start a maths video and turn it off", TWO, false),
        // Nothing says which words the second command came from.
        ("start a maths video with no wifi", TWO, false),
        (
            "start a maths video and move the maths video left",
            TWO,
            false,
        ),
    ] {
        let mut h = planning(&[says]);
        h.say(line, false);
        if runs {
            h.until("wifi off", |h| !wifi_is_on(h));
            h.until("end", |h| h.told("This part didn't work"));
        } else {
            h.until("dropped", |h| h.told("I won't do this now: turn wifi off"));
            h.until("end", |h| h.c.tasks.is_empty());
            assert!(wifi_is_on(&h), "{line}");
        }
    }
    // Whatever joined them: what deletes, asks or needs a planner never runs on.
    for second in [
        "delete the notes file",
        "send hello to asha on whatsapp",
        "find me a good song",
    ] {
        let says: &'static str =
            Box::leak(format!("do \"start a maths video\"\ndo \"{second}\"").into_boxed_str());
        let mut h = planning(&[says]);
        h.say(&format!("start a maths video and {second}"), false);
        h.until("dropped", |h| {
            h.told(&format!("I won't do this now: {second}"))
        });
        h.until("end", |h| h.c.tasks.is_empty());
        assert!(!h.c.chains.is_waiting(), "{second}");
    }
}

#[test]
fn a_question_the_user_waves_away_ends_the_whole_line() {
    let mut h = start();
    h.say("launch star farm and turn wifi off", false);
    h.until("question", |h| h.question("account"));
    let card = h.events.iter().find_map(|e| match e {
        UiEvent::Card(c) => Some(c.id),
        _ => None,
    });
    let (card, now) = (card.unwrap(), h.now);
    h.c.answer_card(card, CardAnswer::Declined, now);
    h.until("dropped", |h| h.told("I won't do this now: turn wifi off"));
    h.until("end", |h| h.c.tasks.is_empty());
    assert!(wifi_is_on(&h));
}

#[test]
fn the_list_of_apps_is_read_once_for_everyone_and_not_for_each_line() {
    let mut h = start();
    h.say("open painter", false);
    h.until("launch", |h| {
        h.calls().iter().any(|c| c.contains("launch_app"))
    });
    for line in ["go on", "why there", "leave it"] {
        h.say(line, false);
    }
    assert_eq!(h.f.shell.state().apps_reads, 1);
}

#[test]
fn an_app_installed_a_moment_ago_is_found_when_the_user_asks_for_it() {
    struct Nobody;
    impl cay_core::planner::Mind for Nobody {
        fn ask(
            &self,
            _: &cay_core::planner::Ask,
            _: &cay_skill_api::skill::CancelToken,
        ) -> Result<String, UserText> {
            Err(UserText("The planner was asked.".into()))
        }
    }
    let mut h = start();
    h.say("go on", false);
    h.c.planner = Some(crate::planner::Picked {
        choice: crate::planner::Choice::usual(crate::keys::Provider::Anthropic),
        minds: Arc::new(crate::planner::Minds {
            planner: Box::new(Nobody),
            checker: Box::new(Nobody),
            trouble: Default::default(),
        }),
    });
    h.f.shell.state().apps.push(InstalledApp {
        name: "Notebook".into(),
        id: "Notebook".into(),
        exe: Some(r"C:\Apps\Notebook.exe".into()),
    });
    h.now = Instant::now();
    h.say("open notebook", false);
    h.until("launch", |h| {
        h.calls().iter().any(|c| c.contains("launch_app"))
    });
    assert_eq!(h.f.shell.state().apps_reads, 2);
}
