//! The voice path on the real models, with no microphone: a known clip goes into the fake microphone, and
//! from the press on everything is real but the platform's input and shell, so no key reaches a window.
//! Starts `llama-server` and `cay-stt` as children. Ignored by default; the variables below name the files:
//! a build folder (`CAY_VOICE_LLAMA`), Srota and its encoder (`CAY_VOICE_SROTA`, `CAY_VOICE_MMPROJ`), the
//! router (`CAY_VOICE_ROUTER`), the IndicXlit folder under its shipped names (`CAY_VOICE_XLIT`), the
//! worker (`CAY_VOICE_STT`), clips of 16 kHz mono 16-bit WAV (`CAY_VOICE_CLIPS`, split by `;`), and an
//! empty folder on the same volume as the build and the models (`CAY_VOICE_DATA`), which gets hard links
//! to them. With `CAY_VOICE_CLOUD` set, OpenAI hears the clips instead of Srota, and bills the key in
//! `OPENAI_API_KEY`.
#![cfg(windows)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::cloud::Cloud;
use cay_app::coord::models::ModelSetup;
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::install::{Build, Layout, Manifest, mark_build};
use cay_app::island::{UiCommand, UiEvent};
use cay_app::keys::{self, Provider};
use cay_app::skills::{Places, builtin};
use cay_core::model::ModelCfg;
use cay_core::speech::is_silent;
use cay_platform::fakes;
use cay_platform::{HotkeyEvent, InstalledApp, Processes};
use cay_platform_windows::{WinCrypto, WinGpu, WinProcesses};
use crossbeam_channel::{Receiver, unbounded};

fn var(name: &str) -> PathBuf {
    env::var_os(name)
        .unwrap_or_else(|| panic!("{name} is not set"))
        .into()
}

fn link(from: &Path, to: &Path) {
    if !to.exists() {
        fs::hard_link(from, to)
            .or_else(|_| fs::copy(from, to).map(drop))
            .unwrap();
    }
}

/// A data folder whose models and build are hard links to the real files.
fn data_folder(manifest: &Manifest) -> Layout {
    let layout = Layout {
        root: var("CAY_VOICE_DATA"),
    };
    fs::create_dir_all(layout.root.join("models")).unwrap();
    let speech = manifest.speech.as_ref().unwrap();
    link(&var("CAY_VOICE_SROTA"), &layout.model(&speech.srota.file));
    link(&var("CAY_VOICE_MMPROJ"), &layout.model(&speech.mmproj.file));
    link(
        &var("CAY_VOICE_ROUTER"),
        &layout.model(
            &manifest
                .merged_router
                .as_ref()
                .unwrap_or(&manifest.router)
                .file,
        ),
    );
    for (pin, name) in speech
        .xlit
        .iter()
        .zip(["encoder.onnx", "decoder.onnx", "vocab.json"])
    {
        let from = var("CAY_VOICE_XLIT").join(format!("indicxlit-{name}"));
        link(&from, &layout.model(&pin.file));
    }
    let build = layout.build_dir(Build::Cuda);
    fs::create_dir_all(&build).unwrap();
    for entry in fs::read_dir(var("CAY_VOICE_LLAMA")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            link(&entry.path(), &build.join(entry.file_name()));
        }
    }
    mark_build(&build, manifest, Build::Cuda, &WinCrypto).unwrap();
    layout
}

/// The samples of a canonical 44-byte-header WAV, padded to whole 20 ms frames.
fn frames(path: &Path) -> Vec<[i16; 320]> {
    let bytes = fs::read(path).unwrap();
    let at = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
    let samples: Vec<i16> = bytes[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    samples
        .chunks(320)
        .map(|c| {
            let mut f = [0i16; 320];
            f[..c.len()].copy_from_slice(c);
            f
        })
        .collect()
}

/// What the island showed after one command, with the time from `since` to its first outcome.
fn wait_outcome(ui: &Receiver<UiEvent>, since: Instant) -> (String, String, Duration) {
    let mut words = String::new();
    loop {
        let e = ui.recv_timeout(Duration::from_secs(180)).unwrap();
        let outcome = match &e {
            UiEvent::Thinking { transcript } => {
                words.clone_from(transcript);
                continue;
            }
            UiEvent::Progress { title, .. } => format!("plan: {title}"),
            UiEvent::Error { line } => format!("said: {line}"),
            UiEvent::Note(line) => format!("note: {line}"),
            _ => continue,
        };
        return (words, outcome, since.elapsed());
    }
}

#[test]
#[ignore = "needs the models, a GPU and the variables above"]
fn a_clip_runs_as_a_command_on_the_real_models() {
    let manifest = Manifest::shipped();
    let layout = data_folder(&manifest);
    let (mut platform, f) = fakes::platform();
    platform.processes = Box::new(WinProcesses);
    platform.gpu = Box::new(WinGpu::default());
    platform.crypto = Box::new(WinCrypto);
    f.shell.state().apps = vec![InstalledApp {
        name: "Notepad".into(),
        id: "notepad-id".into(),
        exe: None,
    }];
    let (registry, rules, aliases) = builtin();
    let (ui_tx, ui) = unbounded();
    let (cmd, commands) = unbounded();
    let coord = Coord::new(Wiring {
        not_games: Vec::new(),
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
        models: Some(ModelSetup {
            layout,
            manifest,
            cfg: ModelCfg::default(),
            own_pid: std::process::id(),
            stt_exe: var("CAY_VOICE_STT"),
            cloud: Cloud::openai(),
        }),
    });
    let main = {
        let reg = f.hotkeys.state().registered.clone();
        reg.iter().find(|(_, c)| *c == DEFAULT_HOTKEY).unwrap().0
    };
    let run = thread::spawn(move || coord.run());

    // Sends the clips to OpenAI, on the key in the usual variable, and is billed for them.
    if env::var_os("CAY_VOICE_CLOUD").is_some() {
        let key = env::var(Provider::OpenAi.variable()).expect("a key");
        keys::save(&f.secrets, Provider::OpenAi, &key).unwrap();
        cmd.send(UiCommand::ToggleCloud).unwrap();
    }

    let clips = var("CAY_VOICE_CLIPS");
    // The first also waits for the children to load; the rest are what a user feels. A second of quiet
    // after each clip ends the capture, as it does for a speaker.
    for (round, path) in clips.to_str().unwrap().split(';').enumerate() {
        let clip = frames(Path::new(path));
        f.hotkeys.state().events.send(HotkeyEvent::Down(main));
        f.hotkeys.state().events.send(HotkeyEvent::Up(main));
        let spoken = clip
            .iter()
            .rposition(|frame| !is_silent(frame))
            .map_or(0, |last| last + 1);
        // At the pace a microphone gives them, so work begun in a pause overlaps it as it would live.
        let play = |frames: &[[i16; 320]]| {
            let start = Instant::now();
            for (n, frame) in (1..).zip(frames) {
                let due = start + n * Duration::from_millis(20);
                thread::sleep(due.saturating_duration_since(Instant::now()));
                f.audio.state().mic.send(*frame);
            }
        };
        play(&clip[..spoken]);
        let last_word = Instant::now();
        let (words, outcome, took) = thread::scope(|scope| {
            scope.spawn(|| play(&[[0; 320]; 60]));
            wait_outcome(&ui, last_word)
        });
        println!(
            "#{round}: heard {words:?}; {outcome}; {} ms after the last word",
            took.as_millis()
        );
        assert!(!words.is_empty(), "no transcript");
        // The skill's work is against fakes; only its first step matters here, and a card it leaves open
        // would take the next command's words.
        thread::sleep(Duration::from_secs(1));
        cmd.send(UiCommand::Stop).unwrap();
        thread::sleep(Duration::from_millis(300));
        while ui.try_recv().is_ok() {}
    }
    let pids: Vec<u32> = WinProcesses
        .enumerate()
        .unwrap()
        .into_iter()
        .filter(|p| {
            let name = p.exe.to_string_lossy().to_lowercase();
            name.ends_with("cay-stt.exe")
        })
        .map(|p| p.pid)
        .collect();
    for pid in pids {
        let m = WinProcesses.memory(pid).unwrap();
        println!(
            "cay-stt {pid}: private commit {} MB",
            m.private_commit / 1_000_000
        );
    }
    let _ = cmd.send(UiCommand::Quit);
    let _ = run.join();
}
