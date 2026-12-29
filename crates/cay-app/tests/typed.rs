//! Typed commands from the text box to the skills' real code, against the platform fakes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cay_app::agents::mcp;
use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::install::own_folder;
use cay_app::island::{Switches, UiCommand, UiEvent};
use cay_app::skills::{Places, builtin};
use cay_app::timings;
use cay_platform::fakes::{self, Fakes};
use cay_platform::{
    AppInstance, AudioDevice, DeviceId, DisplayMode, InstalledApp, KnownFolder, ProcInfo, Rect,
    Roles, WindowId, WindowInfo,
};
use crossbeam_channel::{Receiver, Sender, unbounded};

struct App {
    f: Fakes,
    ui: Receiver<UiEvent>,
    cmd: Sender<UiCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

fn app(prepare: impl FnOnce(&Fakes)) -> App {
    app_in(None, prepare)
}

fn app_in(data: Option<PathBuf>, prepare: impl FnOnce(&Fakes)) -> App {
    app_with(data, Switches::default(), prepare)
}

fn app_with(data: Option<PathBuf>, switches: Switches, prepare: impl FnOnce(&Fakes)) -> App {
    let (platform, f) = fakes::platform();
    prepare(&f);
    let (registry, rules, aliases) = builtin();
    let (ui_tx, ui) = unbounded();
    let (cmd, commands) = unbounded();
    let c = Coord::new(Wiring {
        not_games: Vec::new(),
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches,
        data,
        platform: Arc::new(platform),
        registry: Arc::new(registry),
        rules,
        aliases,
        memory: Arc::new(Places { projects: None }),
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
        f,
        ui,
        cmd,
        thread: Some(thread::spawn(move || c.run())),
    }
}

impl App {
    fn typed(&self, text: &str) {
        let now = Instant::now();
        self.cmd
            .send(UiCommand::Line {
                text: text.into(),
                started: now,
                at: now,
                to_cards: false,
            })
            .unwrap();
    }

    /// The line the command ended with.
    fn result(&self) -> Result<String, String> {
        loop {
            match self.ui.recv_timeout(Duration::from_secs(20)).unwrap() {
                UiEvent::Done { line, .. } => return Ok(line),
                UiEvent::Error { line } => return Err(line),
                _ => {}
            }
        }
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

#[test]
fn open_notepad_starts_it_and_sees_it_running() {
    let a = app(|f| {
        f.shell.state().apps = vec![InstalledApp {
            name: "Notepad".into(),
            id: "notepad-id".into(),
            exe: None,
        }];
        f.processes.state().procs.push(ProcInfo {
            pid: 9,
            exe: "C:/x/Notepad.exe".into(),
        });
    });
    a.typed("open notepad");
    assert_eq!(a.result(), Ok("Done".to_string()));
    assert_eq!(a.f.shell.log.calls(), ["launch_app(\"notepad-id\")"]);
}

#[test]
fn an_app_that_is_not_installed_says_so_and_opens_nothing() {
    let a = app(|_| {});
    a.typed("open nothing here");
    assert!(a.result().unwrap_err().contains("can't find"));
    assert!(a.f.shell.log.calls().is_empty());
}

#[test]
fn make_a_folder_creates_it_where_projects_go() {
    let root = if cfg!(windows) { "C:/D" } else { "/D" };
    let a = app(|f| {
        f.files.state().dirs.insert(root.into());
        f.shell
            .state()
            .folders
            .insert(KnownFolder::Desktop, root.into());
    });
    a.typed("make a folder called weather bot");
    assert_eq!(a.result(), Ok("Created weather bot".to_string()));
    assert!(
        a.f.files
            .state()
            .dirs
            .contains(&Path::new(root).join("weather bot"))
    );
}

#[test]
fn switching_the_display_runs_the_real_skill_on_the_fake_display() {
    let a = app(|f| f.display.state().mode = DisplayMode::Internal);
    a.typed("extend my display");
    assert_eq!(a.result(), Ok("Done".to_string()));
    assert_eq!(a.f.display.state().mode, DisplayMode::Extend);
}

#[test]
fn switching_audio_runs_the_real_skill_on_the_fake_devices() {
    let a = app(|f| {
        f.audio.state().devices = vec![AudioDevice {
            id: DeviceId("h".into()),
            name: "Headphones".into(),
            output: true,
            default_for: Roles::default(),
            loopback: false,
        }];
    });
    a.typed("switch audio to headphones");
    assert_eq!(a.result(), Ok("Done".to_string()));
    assert!(a.f.audio.state().devices[0].default_for.console);
}

#[test]
fn volume_steps_repeat_halve_and_undo_by_words() {
    let a = app(|_| {});
    for (text, want) in [
        ("volume 40 karo", 40),
        ("volume up", 50),
        ("again", 60),
        ("thoda aur", 65),
        ("a little more", 70),
        ("ek baar aur", 80),
        ("undo that", 70),
    ] {
        a.typed(text);
        assert_eq!(a.result(), Ok("Done".to_string()), "{text}");
        assert_eq!(a.f.audio.state().volume, want, "{text}");
    }
    // Nothing recent is left to repeat.
    a.typed("again");
    assert!(a.result().unwrap_err().contains("Models aren't available"));
}

#[test]
fn another_command_in_between_ends_the_repeat() {
    let a = app(|_| {});
    a.typed("volume up");
    a.result().unwrap();
    a.typed("open nothing here");
    a.result().unwrap_err();
    a.typed("again");
    assert!(a.result().is_err());
    assert_eq!(a.f.audio.state().volume, 60);
}

#[test]
fn undo_by_words_takes_back_what_cay_did() {
    let a = app(|f| f.display.state().mode = DisplayMode::Internal);
    a.typed("extend my display");
    a.result().unwrap();
    a.typed("undo");
    assert_eq!(a.result(), Ok("Done".to_string()));
    assert_eq!(a.f.display.state().mode, DisplayMode::Internal);
}

#[test]
fn preview_only_says_what_it_would_do_and_does_nothing() {
    let a = app(|f| f.display.state().mode = DisplayMode::Internal);
    a.cmd.send(UiCommand::TogglePreview).unwrap();
    a.typed("volume up");
    assert_eq!(
        a.result(),
        Ok("Preview only: Turn the volume up".to_string())
    );
    assert_eq!(a.f.audio.state().volume, 50);
    a.typed("extend my display");
    assert!(a.result().unwrap().starts_with("Preview only: "));
    assert_eq!(a.f.display.state().mode, DisplayMode::Internal);

    a.cmd.send(UiCommand::TogglePreview).unwrap();
    a.typed("volume up");
    assert_eq!(a.result(), Ok("Done".to_string()));
    assert_eq!(a.f.audio.state().volume, 60);
}

#[test]
fn preview_only_undoes_nothing() {
    let a = app(|f| f.display.state().mode = DisplayMode::Internal);
    a.typed("volume up");
    a.result().unwrap();
    a.cmd.send(UiCommand::TogglePreview).unwrap();
    a.typed("undo");
    assert!(a.result().unwrap_err().contains("undid nothing"));
    assert_eq!(a.f.audio.state().volume, 60);
}

/// What `cay.exe mcp` would get back for one tool call.
fn agent(a: &App, tool: &str, args: serde_json::Value) -> (bool, String) {
    let folder = own_folder();
    a.f.ipc.state().client_image = folder.join("cay.exe");
    let call = serde_json::json!({"name": tool, "arguments": args});
    mcp::relay(&a.f.ipc, &folder, &call)
}

fn with_agents(prepare: impl FnOnce(&Fakes)) -> App {
    let a = app(prepare);
    a.cmd.send(UiCommand::ToggleAgents).unwrap();
    let on = Instant::now() + Duration::from_secs(10);
    while agent(&a, "observe", serde_json::json!({})).0 {
        assert!(Instant::now() < on, "the pipe never opened");
        thread::sleep(Duration::from_millis(10));
    }
    a
}

fn run(text: &str) -> serde_json::Value {
    serde_json::json!({"command": text})
}

#[test]
fn agents_are_off_until_the_user_turns_them_on() {
    let a = app(|_| {});
    let (error, text) = agent(&a, "run_task", run("volume up"));
    assert!(error && text.contains("tray menu"));
    assert_eq!(a.f.audio.state().volume, 50);
}

#[test]
fn an_agents_command_runs_and_its_end_comes_back() {
    let a = with_agents(|_| {});
    assert_eq!(
        agent(&a, "run_task", run("volume up")),
        (false, "Task 1 is done: Done".to_string())
    );
    assert_eq!(a.f.audio.state().volume, 60);
    let (error, text) = agent(&a, "run_task", run("open nothing here"));
    assert!(error && text.contains("can't find"), "{text}");
    // "Again" after an agent's step is not the user's to repeat.
    a.typed("again");
    assert_eq!(a.f.audio.state().volume, 60);
}

#[test]
fn an_agent_never_answers_a_card_or_turns_preview_off() {
    let a = with_agents(|_| {});
    for text in ["yes", "send it", "keep it", "cancel"] {
        assert!(agent(&a, "run_task", run(text)).0, "{text}");
    }
    assert!(!agent(&a, "preview_only", serde_json::json!({})).0);
    assert!(!agent(&a, "preview_only", serde_json::json!({})).0);
    let (_, text) = agent(&a, "run_task", run("volume up"));
    assert!(text.contains("Preview only: Turn the volume up"), "{text}");
    assert_eq!(a.f.audio.state().volume, 50);
}

#[test]
fn a_card_an_agent_causes_says_so_and_waits_for_the_user() {
    let a = with_agents(|f| f.windows.state().foreground = Some(WindowId(5)));
    let (error, text) = agent(&a, "run_task", run("press delete"));
    assert!(!error && text.contains("waits for the user"), "{text}");
    let card = loop {
        if let UiEvent::Card(c) = a.ui.recv_timeout(Duration::from_secs(5)).unwrap() {
            break c;
        }
    };
    assert!(card.title.0.starts_with("A coding agent asks"));
    let (_, text) = agent(&a, "stop", serde_json::json!({}));
    assert!(text.contains("Stopped 1"), "{text}");
    assert!(a.f.input.log.calls().is_empty());
    assert!(agent(&a, "task_status", serde_json::json!({"task": 1})).0);
}

#[test]
fn an_agent_sees_program_names_only() {
    let a = with_agents(|f| {
        f.windows.state().list = vec![WindowInfo {
            window: WindowId(5),
            app: AppInstance { pid: 1, started: 1 },
            program: "chrome".into(),
            rect: Rect::default(),
            on_screen: true,
            terminal: false,
        }];
    });
    let (_, text) = agent(&a, "observe", serde_json::json!({}));
    let seen: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(seen["open_programs"], serde_json::json!(["chrome"]));
    assert_eq!(seen.as_object().unwrap().len(), 4);
}

#[test]
fn another_program_on_the_pipe_is_not_answered() {
    let a = with_agents(|_| {});
    a.f.ipc.state().client_image = "C:/elsewhere/cay.exe".into();
    let call = serde_json::json!({"name": "observe"});
    assert!(mcp::relay(&a.f.ipc, &own_folder(), &call).0);
}

#[test]
fn anything_else_says_models_are_unavailable() {
    let a = app(|_| {});
    a.typed("git status");
    assert!(a.result().unwrap_err().contains("Models aren't available"));
}

/// A data folder of its own, gone with the test.
struct Data(PathBuf);

impl Data {
    fn new(name: &str) -> Data {
        let dir = std::env::temp_dir().join(format!("cay-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Data(dir)
    }
}

impl Drop for Data {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_saved_routine_runs_its_commands_in_order() {
    let d = Data::new("routine");
    let a = app_in(Some(d.0.clone()), |_| {});
    a.typed("save that as my evening routine");
    assert!(a.result().is_err(), "nothing to save yet");
    for text in ["volume up", "open nothing here", "set volume to 30"] {
        a.typed(text);
        let _ = a.result();
    }
    a.typed("save the last two commands as my evening routine");
    let saved = a.result().unwrap();
    assert!(saved.contains("volume up; set volume to 30"), "{saved}");
    a.typed("save that as my evening routine");
    assert!(a.result().unwrap_err().contains("already"));

    a.f.audio.state().volume = 80;
    a.typed("run my evening routine");
    assert_eq!(a.result(), Ok("Done".into()));
    assert_eq!(a.result(), Ok("Done".into()));
    assert_eq!(a.f.audio.state().volume, 30);

    a.typed("forget my evening routine");
    assert!(a.result().is_ok());
    a.typed("run my evening routine");
    assert!(a.result().unwrap_err().contains("don't know"));
}

#[test]
fn a_routine_stops_at_the_first_step_that_fails_or_answers_cay() {
    let d = Data::new("routine-stops");
    std::fs::create_dir_all(&d.0).unwrap();
    std::fs::write(
        d.0.join("routines.toml"),
        "a = [\"open nothing here\", \"volume up\"]\nb = [\"yes\", \"volume up\"]\n",
    )
    .unwrap();
    let a = app_in(Some(d.0.clone()), |_| {});
    for name in ["a", "b"] {
        a.typed(&format!("run my {name} routine"));
        assert!(a.result().is_err());
    }
    // The next command shows nothing else was waiting to run.
    a.typed("volume down");
    assert!(a.result().is_ok());
    assert_eq!(a.f.audio.state().volume, 40);
}

#[test]
fn an_agent_cannot_save_or_run_a_routine() {
    let d = Data::new("routine-agent");
    let a = app_in(Some(d.0.clone()), |_| {});
    a.cmd.send(UiCommand::ToggleAgents).unwrap();
    a.typed("volume up");
    assert!(a.result().is_ok());
    let (error, _) = agent(&a, "run_task", run("save that as my x routine"));
    assert!(error);
    assert!(!d.0.join("routines.toml").exists());
}

#[test]
fn the_timing_log_is_written_only_when_on_and_holds_no_words() {
    let d = Data::new("timings-on");
    let log = timings::file(&d.0);
    for on in [false, true] {
        let switches = Switches {
            timings: on,
            ..Switches::default()
        };
        let a = app_with(Some(d.0.clone()), switches, |_| {});
        a.typed("set volume to 30");
        assert!(a.result().is_ok());
        a.typed("open nothing here");
        assert!(a.result().is_err());
        drop(a);
        assert_eq!(log.exists(), on);
    }
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("\"audio.volume\""), "{text}");
    assert!(!text.contains("nothing"), "{text}");
}
