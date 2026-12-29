//! The model path against a real `llama-server` and a real model, with only the skills' side of the
//! platform faked, so a wrong route opens nothing and changes no setting. Ignored by default: it needs
//! a data folder laid out as `cay doctor --fetch-models` leaves it, named by CAY_DATA_DIR, and holds
//! the GPU for a few seconds.
//!
//! ```text
//! CAY_DATA_DIR=<folder> cargo test -p cay-app --test model_real -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::cloud::Cloud;
use cay_app::coord::models::ModelSetup;
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::install::{Installed, Layout, Manifest};
use cay_app::island::{UiCommand, UiEvent};
use cay_app::skills::{Places, builtin};
use cay_core::grammar::{LocalNow, Mode, Request, build};
use cay_core::llm::{ApiKey, CancelToken, ChatRequest, ChildClient};
use cay_core::model::{Child, ChildSpec, Placement};
use cay_core::prompt;
use cay_core::router::l2;
use cay_platform::fakes;
use cay_platform::{InstalledApp, ProcPriority};
use cay_platform_windows::{WinCrypto, WinGpu, WinMemory, WinProcesses};
use cay_skill_api::text::{Transcript, Word};
use crossbeam_channel::unbounded;

fn layout() -> Layout {
    let dir = std::env::var_os("CAY_DATA_DIR").expect("CAY_DATA_DIR");
    Layout {
        root: PathBuf::from(dir),
    }
}

/// Commands the rules miss, with what each should do.
const COMMANDS: &[&str] = &[
    "could you get notepad going",
    "i need notepad up please",
    "start up the calculator for me",
    "set up a new project folder named weather bot",
    "notepad chala do yaar",
    "what is the meaning of life",
    "launch notepad for me",
    "fire up notepad",
    "launch notepad",
    "notepad kholo na",
    "put the display on extend",
    "switch the sound over to my speakers",
    "what time is it in tokyo",
    "send an email to my boss",
];

fn transcript(text: &str) -> Transcript {
    Transcript {
        words: text
            .split_whitespace()
            .map(|w| Word {
                w: w.into(),
                t0: None,
                t1: None,
            })
            .collect(),
        script_share: 1.0,
        utt_id: 0,
    }
}

#[test]
#[ignore = "needs CAY_DATA_DIR and holds the GPU for a few seconds"]
fn a_miss_is_routed_by_the_real_model_and_opens_the_app() {
    let (mut platform, f) = fakes::platform();
    platform.processes = Box::new(WinProcesses);
    platform.gpu = Box::new(WinGpu::default());
    platform.memory = Box::new(WinMemory);
    platform.crypto = Box::new(WinCrypto);
    f.shell.state().apps = vec![InstalledApp {
        name: "Notepad".into(),
        id: "notepad-id".into(),
        exe: None,
    }];
    f.input.state().last_input_age = Duration::from_secs(60);
    let (registry, rules, aliases) = builtin();
    let (ui_tx, ui) = unbounded();
    let (cmd, commands) = unbounded();
    let c = Coord::new(Wiring {
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches: Default::default(),
        data: None,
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
        not_games: Vec::new(),
        models: Some(ModelSetup {
            layout: layout(),
            manifest: Manifest::shipped(),
            cfg: Default::default(),
            own_pid: std::process::id(),
            stt_exe: PathBuf::new(),
            cloud: Cloud::openai(),
        }),
    });
    let thread = std::thread::spawn(move || c.run());
    for round in ["cold", "warm"] {
        let start = Instant::now();
        let now = Instant::now();
        cmd.send(UiCommand::Line {
            text: "launch notepad".into(),
            started: now,
            at: now,
            to_cards: false,
        })
        .unwrap();
        let line = loop {
            match ui.recv_timeout(Duration::from_secs(180)).unwrap() {
                UiEvent::Done { line, .. } | UiEvent::Error { line } => break line,
                UiEvent::Note(n) => eprintln!("note: {n}"),
                _ => {}
            }
        };
        eprintln!("{round}: {:?} in {:?}", line, start.elapsed());
    }
    let calls = f.shell.log.calls();
    eprintln!("shell calls: {calls:?}");
    cmd.send(UiCommand::Quit).unwrap();
    thread.join().unwrap();
    assert!(calls.iter().any(|c| c == "launch_app(\"notepad-id\")"));
}

/// What the model says to each command, with no grammar and under it, for reading by eye and for
/// checking a new router build against the format.
#[test]
#[ignore = "needs CAY_DATA_DIR and holds the GPU for a few seconds"]
fn what_the_router_says_with_and_without_the_grammar() {
    let installed = Installed::scan(&layout(), &Manifest::shipped());
    let on_gpu = installed.gpu_exe.is_some() && installed.router.is_some();
    let spec = ChildSpec {
        kind: if on_gpu {
            Child::Router
        } else {
            Child::SmallRouter
        },
        on: if on_gpu {
            Placement::Gpu
        } else {
            Placement::Cpu
        },
        english_only: false,
        priority: ProcPriority::Normal,
    };
    let line = installed.line(&spec).expect("a router is installed");
    let port = {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        l.local_addr().unwrap().port()
    };
    let mut server = Command::new(&line.exe)
        .args(&line.args)
        .args(["--port", &port.to_string()])
        .envs(line.env.iter().map(|(k, v)| (k, v)))
        .env("LLAMA_API_KEY", "real-test-key")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let client = ChildClient::new(
        &format!("http://127.0.0.1:{port}"),
        ApiKey::new("real-test-key".into()),
    )
    .unwrap();
    let start = Instant::now();
    while client.health(Duration::from_millis(500)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(120), "no load");
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("loaded {:?} in {:?}", spec.kind, start.elapsed());
    let (registry, _, _) = builtin();
    let set = registry.manifests();
    // The trained prefix on request, for trying a fine-tuned router or comparing an unmodified one.
    let prefix = if std::env::var_os("CAY_TRAINED_PREFIX").is_some() {
        include_str!("../../../evals/router/prefix.txt").to_string()
    } else {
        prompt::plain::prefix(set)
    };
    let ask = |req: &ChatRequest| {
        let t = Instant::now();
        let mut text = String::new();
        let mut margin = None;
        let done = client.stream(req, Duration::from_secs(60), &CancelToken::new(), |c| {
            if margin.is_none() && !c.probs.is_empty() {
                margin = Some(l2::margin(c.probs.first()));
            }
            text.push_str(&c.text.0)
        });
        let predicted = done.ok().and_then(|d| d.timings).map(|t| t.predicted_n);
        (text, t.elapsed(), margin, predicted)
    };
    let read = ask(&ChatRequest::slot_build(&prefix));
    eprintln!("prefix read: {:?}", read.1);
    for command in COMMANDS {
        let t = transcript(command);
        let suffix = prompt::suffix(&t, None);
        let req = Request {
            transcript: &t,
            list: None,
            mode: Mode::Route {
                chain: true,
                triggers: false,
            },
            bridge: false,
            now: LocalNow {
                utc: UNIX_EPOCH,
                offset_s: 0,
            },
        };
        let grammar = build(set, &req);
        let free = ask(&ChatRequest::route_free(&prefix, &suffix));
        let under = ask(&ChatRequest::route(&prefix, &suffix, &grammar));
        eprintln!(
            "{command:?}
  free {free:?}
  grammar {under:?}"
        );
    }
    let _ = server.kill();
    let _ = server.wait();
}
