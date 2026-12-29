//! Typed requests about files and about what Cay remembers, on real files and a real store in a folder of
//! the test's own. The requests are samples of what the general abilities cover, not a list of them.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::island::{Switches, UiCommand, UiEvent};
use cay_app::memory::Store;
use cay_app::skills::builtin;
use cay_platform::disk::DiskFiles;
use cay_platform::fakes::{self, FakeCrypto, FakeSecrets};
use cay_platform::{InstalledApp, KnownFolder};
use cay_skill_api::card::{Card, CardBody};
use cay_skill_api::skill::PreviewLine;
use crossbeam_channel::{Receiver, Sender, unbounded};

/// A home folder and Cay's data, which outlive one run of the app.
struct Home {
    root: PathBuf,
    secrets: Arc<FakeSecrets>,
    files: Arc<DiskFiles>,
    /// Use Windows' own Recycle Bin.
    real_bin: bool,
}

impl Home {
    fn new(name: &str) -> Home {
        let root = std::env::temp_dir().join(format!("cay-app-{}-{name}", std::process::id()));
        for d in ["Desktop/Projects", "Documents", "Downloads"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        Home {
            files: DiskFiles::new(&root),
            real_bin: false,
            secrets: Arc::default(),
            root,
        }
    }

    fn file(&self, path: &str) {
        let at = self.root.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(at, path).unwrap();
    }

    fn has(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    fn start(&self) -> App {
        let (mut platform, f) = fakes::platform();
        platform.files = Box::new(self.files.clone());
        #[cfg(windows)]
        if self.real_bin {
            platform.files = Box::new(cay_platform_windows::files::WinFiles);
        }
        for (k, name) in [
            (KnownFolder::Desktop, "Desktop"),
            (KnownFolder::Documents, "Documents"),
            (KnownFolder::Downloads, "Downloads"),
        ] {
            f.shell.state().folders.insert(k, self.root.join(name));
        }
        f.shell.state().apps = vec![InstalledApp {
            name: "Visual Studio Code".into(),
            id: "code".into(),
            exe: None,
        }];
        let data = self.root.join("data");
        let crypto = Arc::new(FakeCrypto::default());
        let (store, line) = Store::open(Some(&data), None, crypto, self.secrets.clone());
        assert_eq!(line, None);
        let (registry, rules, aliases) = builtin();
        let (ui_tx, ui) = unbounded();
        let (cmd, commands) = unbounded();
        let c = Coord::new(Wiring {
            planner: None,
            screens: cay_core::screen::Screens::new(Vec::new(), None),
            apps: Default::default(),
            switches: Switches::default(),
            data: None,
            platform: Arc::new(platform),
            registry: Arc::new(registry),
            rules,
            aliases,
            memory: Arc::new(store),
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
            not_games: Vec::new(),
            models: None,
        });
        App {
            f,
            ui,
            cmd,
            thread: Some(thread::spawn(move || c.run())),
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct App {
    f: fakes::Fakes,
    ui: Receiver<UiEvent>,
    cmd: Sender<UiCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

impl App {
    fn next(&self) -> UiEvent {
        self.ui.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    fn typed(&self, text: &str) {
        let now = Instant::now();
        let line = UiCommand::Line {
            text: text.into(),
            started: now,
            at: now,
            to_cards: false,
        };
        self.cmd.send(line).unwrap();
    }

    fn result(&self) -> Result<String, String> {
        loop {
            match self.next() {
                UiEvent::Done { line, .. } => return Ok(line),
                UiEvent::Error { line } => return Err(line),
                UiEvent::Card(c) => panic!("a card: {}", c.title.0),
                _ => {}
            }
        }
    }

    fn says(&self, text: &str) -> Result<String, String> {
        self.typed(text);
        self.result()
    }

    /// Types it and returns the card it asks with.
    fn card(&self, text: &str) -> Card {
        self.typed(text);
        loop {
            match self.next() {
                UiEvent::Card(c) => return *c,
                UiEvent::Done { line, .. } | UiEvent::Error { line } => panic!("no card: {line}"),
                _ => {}
            }
        }
    }

    fn answer(&self, card: &Card, yes: bool) -> Result<String, String> {
        // The button arms after a moment, as it does for a person.
        thread::sleep(Duration::from_millis(1200));
        let at = Instant::now();
        let press = UiCommand::Press {
            card: card.id,
            at,
            held_when_shown: false,
            full_text_shown: true,
        };
        let no = UiCommand::Dismiss { card: card.id, at };
        self.cmd.send(if yes { press } else { no }).unwrap();
        self.result()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.cmd.send(UiCommand::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn shown(card: &Card) -> String {
    let CardBody::Preview(lines) = &card.body else {
        panic!("not a preview");
    };
    let line = |l: &PreviewLine| match l {
        PreviewLine::Path(p, _) => p.file_name().unwrap().to_string_lossy().into_owned(),
        PreviewLine::Kv(k, v) => format!("{k} {v}"),
        _ => String::new(),
    };
    lines.iter().map(line).collect::<Vec<_>>().join(" | ")
}

#[test]
fn several_steps_ask_once_with_the_whole_plan_and_undo_after_a_restart() {
    let h = Home::new("steps");
    h.file("Desktop/Projects/alpha/main.py");
    h.file("Desktop/Projects/alpha/venv/pyvenv.cfg");
    h.file("Desktop/Projects/beta/venv/pyvenv.cfg");
    let a = h.start();
    let card = a.card("Go to project alpha, delete its venv, zip it");
    assert_eq!(card.title.0, "Move venv to the Recycle Bin");
    let plan = shown(&card);
    assert!(
        plan.starts_with("venv | Then Zip") && plan.ends_with(": project alpha,"),
        "{plan}"
    );
    assert!(h.has("Desktop/Projects/alpha/venv"));
    assert_eq!(
        a.answer(&card, true),
        Ok("Moved venv to the Recycle Bin. Zipped alpha to alpha.zip".into())
    );
    assert!(!h.has("Desktop/Projects/alpha/venv") && h.has("Desktop/Projects/alpha.zip"));
    assert!(h.has("Desktop/Projects/beta/venv"));
    drop(a);

    let a = h.start();
    a.says("undo your last change").unwrap();
    assert!(h.has("Desktop/Projects/alpha/venv/pyvenv.cfg"));
    assert!(!h.has("Desktop/Projects/alpha.zip"));
    let nothing = a.says("undo your last change").unwrap_err();
    assert!(nothing.contains("nothing left"), "{nothing}");
}

#[test]
fn a_no_to_the_card_leaves_everything() {
    let h = Home::new("no");
    h.file("Downloads/a.txt");
    let a = h.start();
    let card = a.card("get rid of a.txt in downloads and then zip the downloads folder");
    assert_eq!(a.answer(&card, false), Ok("not done".into()));
    assert!(h.has("Downloads/a.txt") && !h.has("Downloads.zip"));
}

#[test]
fn files_go_where_they_are_told_in_any_words() {
    let h = Home::new("words");
    h.file("Downloads/resume.pdf");
    h.file("Downloads/a.png");
    h.file("Downloads/b.png");
    let a = h.start();
    for (text, want) in [
        (
            "make a folder called pics in documents and move all the pngs in downloads there",
            "Documents/pics/b.png",
        ),
        (
            "copy resume.pdf to documents and rename it to cv",
            "Documents/cv.pdf",
        ),
        ("resume.pdf ko desktop pe daalo", "Desktop/resume.pdf"),
        (
            "zip the pics folder and move it to the desktop",
            "Desktop/pics.zip",
        ),
    ] {
        a.says(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert!(h.has(want), "{text}");
    }
    assert!(!h.has("Downloads/a.png") && !h.has("Downloads/resume.pdf"));
    a.says("undo").unwrap();
    assert!(!h.has("Desktop/pics.zip") && !h.has("Documents/pics.zip"));
    let halfway = a
        .says("make a folder called x and move nothing.txt to it")
        .unwrap_err();
    assert!(
        halfway.starts_with("Created x. Then I stopped: "),
        "{halfway}"
    );
}

#[test]
fn memories_written_in_settings_are_kept_changed_and_deleted() {
    let h = Home::new("by-hand");
    let a = h.start();
    let all = || {
        a.cmd.send(UiCommand::OpenSettings).unwrap();
        loop {
            if let UiEvent::OpenSettings(state) = a.next() {
                return state.memories;
            }
        }
    };
    let lines = || -> Vec<String> { all().iter().map(|m| m.what.shown()).collect() };
    let write = |text: &str, instead| {
        let keep = UiCommand::Remember(text.into(), instead);
        a.cmd.send(keep).unwrap();
        a.result().unwrap()
    };
    write("I like window seats", None);
    write("when I say mummy I mean Mata Z on WhatsApp", None);
    let was = [
        "mummy is Mata Z on WhatsApp".to_owned(),
        "I like window seats".to_owned(),
    ];
    assert_eq!(lines(), was);
    let name = all()[0].id.clone();
    write("when I say mum I mean Mata Z on WhatsApp", Some(name));
    assert_eq!(lines()[0], "mum is Mata Z on WhatsApp");
    assert_eq!(lines().len(), 2);
    a.says("undo").unwrap();
    assert_eq!(lines(), was);
    let note = all()[1].id.clone();
    a.cmd.send(UiCommand::Forget(note)).unwrap();
    assert_eq!(lines(), was[..1]);
}

#[test]
fn what_is_told_is_used_kept_shown_and_forgotten() {
    let h = Home::new("told");
    h.file("Documents/uni/final/notes.txt");
    h.file("Downloads/work/x.txt");
    let a = h.start();
    a.says("my thesis folder is documents/uni/final").unwrap();
    a.says("remember that I like window seats").unwrap();
    a.says("remember that my class starts at 9 am").unwrap();
    a.says("when I say editor I mean visual studio code")
        .unwrap();
    a.says("when I say mummy I mean Mata Z on WhatsApp")
        .unwrap();
    a.says("my projects folder is downloads/work").unwrap();
    a.says("create a project called bot").unwrap();
    assert!(h.has("Downloads/work/bot"));
    drop(a);

    let a = h.start();
    a.says("launch editor").unwrap();
    a.says("open editor").unwrap();
    assert_eq!(
        a.f.shell.log.calls().last().unwrap(),
        "launch_app(\"code\")"
    );
    a.says("zip my thesis folder").unwrap();
    assert!(h.has("Documents/uni/final.zip"));
    let all = a.says("what do you know about me?").unwrap();
    for part in [
        "thesis folder",
        "window seats",
        "class starts at 9 am",
        "Visual Studio Code",
        "projects folder",
        "mummy is Mata Z on WhatsApp",
    ] {
        assert!(all.contains(part), "{all}");
    }
    assert_eq!(
        a.says("what do you know about seats"),
        Ok("I like window seats".into())
    );
    a.says("forget my thesis folder").unwrap();
    assert!(
        !a.says("what do you know about me")
            .unwrap()
            .contains("thesis")
    );
    let card = a.card("forget everything");
    a.answer(&card, true).unwrap();
    assert!(
        a.says("what do you know about me")
            .unwrap()
            .contains("don't know anything")
    );
}

#[test]
fn the_first_place_a_project_is_put_becomes_the_place_for_projects() {
    let h = Home::new("learns");
    h.file("Documents/code/x.txt");
    let a = h.start();
    let line = a
        .says("create a project called one in the code folder")
        .unwrap();
    assert!(
        line.starts_with("Created one. I'll put new projects in "),
        "{line}"
    );
    a.says("create a project called two").unwrap();
    assert!(h.has("Documents/code/one") && h.has("Documents/code/two"));
    a.says("make a folder called three in downloads").unwrap();
    a.says("create a project called four").unwrap();
    assert!(h.has("Documents/code/four"));
}

#[cfg(windows)]
#[test]
#[ignore = "leaves a small zip in the user's Recycle Bin"]
fn the_same_holds_with_the_real_recycle_bin() {
    let mut h = Home::new("real");
    h.real_bin = true;
    h.file("Desktop/Projects/alpha/main.py");
    h.file("Desktop/Projects/alpha/build/x.o");
    let a = h.start();
    let card =
        a.card("in project alpha delete the build folder, then zip it and move it to documents");
    a.answer(&card, true).unwrap();
    assert!(!h.has("Desktop/Projects/alpha/build") && h.has("Documents/alpha.zip"));
    drop(a);
    h.start().says("restore what you deleted").unwrap();
    assert!(h.has("Desktop/Projects/alpha/build/x.o") && !h.has("Documents/alpha.zip"));
}
