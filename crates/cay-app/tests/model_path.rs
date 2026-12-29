//! Commands the rules miss, from the text box through the coordinator, the model thread and a stand-in
//! `llama-server` on loopback to the skills' real code, against the platform fakes. The fakes launch
//! nothing, so each test brings up the stand-in on the port the launch line names.

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use cay_app::args::{DEFAULT_HOTKEY, DEFAULT_STOP};
use cay_app::cloud::Cloud;
use cay_app::coord::models::ModelSetup;
use cay_app::coord::{Coord, UiLink, Wiring};
use cay_app::donate::{Donations, Ticked, Wish};
use cay_app::install::{Build, Layout, Manifest, Pinned, SpeechPins, mark_build};
use cay_app::island::{UiCommand, UiEvent};
use cay_app::keys::{self, Provider};
use cay_app::settings::Donation;
use cay_app::skills::{Places, builtin};
use cay_app::strings::{self, s};
use cay_core::model::ModelCfg;
use cay_platform::fakes::{self, Fakes};
use cay_platform::{Adapter, HotkeyEvent, InstalledApp, LaunchSpec, ProcInfo, VramInfo};
use crossbeam_channel::{Receiver, Sender, unbounded};

const WAIT: Duration = Duration::from_secs(20);

/// How the stand-in answers one chat request.
#[derive(Clone)]
enum Answer {
    Line(&'static str),
    /// Closes the connection with no response.
    Drop,
    /// Sends nothing until the client goes away.
    Hang,
}

/// A stand-in for one `llama-server`.
#[derive(Clone)]
struct Llama {
    script: Arc<Mutex<VecDeque<Answer>>>,
    /// Each chat request's body, in order.
    bodies: Arc<Mutex<Vec<String>>>,
    health_checks: Arc<AtomicUsize>,
    /// While true `/health` answers 503, as a child still loading does.
    loading: Arc<AtomicBool>,
    hung_up: Arc<AtomicUsize>,
    /// Prefix reads, which the script doesn't see.
    prefix_reads: Arc<AtomicUsize>,
    /// While true a prefix read loses its connection.
    drop_prefix_read: Arc<AtomicBool>,
    /// While true a prefix read sends nothing until the client goes away.
    hang_prefix_read: Arc<AtomicBool>,
    /// The folder named on the launch line, where a save writes its file.
    slots: Arc<Mutex<Option<PathBuf>>>,
    /// Saved prefixes put back.
    restores: Arc<AtomicUsize>,
}

impl Llama {
    fn new(script: &[Answer]) -> Llama {
        Llama {
            script: Arc::new(Mutex::new(script.iter().cloned().collect())),
            bodies: Arc::default(),
            health_checks: Arc::default(),
            loading: Arc::default(),
            hung_up: Arc::default(),
            prefix_reads: Arc::default(),
            drop_prefix_read: Arc::default(),
            hang_prefix_read: Arc::default(),
            slots: Arc::default(),
            restores: Arc::default(),
        }
    }

    fn listen(&self, port: u16) {
        // The port was free when Cay picked it, but another test's connection may hold it for a moment.
        let start = Instant::now();
        let listener = loop {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(l) => break l,
                Err(e) => assert!(start.elapsed() < Duration::from_secs(5), "{e}"),
            }
            thread::sleep(Duration::from_millis(5));
        };
        let this = self.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let this = this.clone();
                thread::spawn(move || this.answer(stream));
            }
        });
    }

    fn answer(&self, stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        // A request cancelled before it was sent leaves an empty connection, which asks for nothing.
        if !matches!(reader.read_line(&mut first), Ok(n) if n > 0) {
            return;
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                return;
            }
            let l = line.trim().to_lowercase();
            if l.is_empty() {
                break;
            }
            if let Some(v) = l.strip_prefix("content-length: ") {
                length = v.parse().unwrap_or(0);
            }
        }
        let mut body = vec![0u8; length];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let mut s = stream;
        let close = "Connection: close\r\nContent-Length: 2\r\n\r\n{}";
        if first.contains("/health") {
            self.health_checks.fetch_add(1, Ordering::SeqCst);
            let status = if self.loading.load(Ordering::SeqCst) {
                "503 Loading"
            } else {
                "200 OK"
            };
            let _ = write!(s, "HTTP/1.1 {status}\r\n{close}");
            return;
        }
        let body = String::from_utf8(body).unwrap();
        if first.contains("/slots/0") {
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            let dir = self.slots.lock().unwrap().clone().unwrap();
            let file = dir.join(body["filename"].as_str().unwrap());
            let status = if first.contains("action=save") {
                fs::write(file, "saved").unwrap();
                "200 OK"
            } else if fs::read_to_string(file).is_ok_and(|s| s == "saved") {
                self.restores.fetch_add(1, Ordering::SeqCst);
                "200 OK"
            } else {
                "400 Bad Request"
            };
            let _ = write!(s, "HTTP/1.1 {status}\r\n{close}");
            return;
        }
        if body.contains("\"n_predict\":0") {
            self.prefix_reads.fetch_add(1, Ordering::SeqCst);
            if self.hang_prefix_read.load(Ordering::SeqCst) {
                let mut sink = [0u8; 16];
                while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
                return;
            }
            if !self.drop_prefix_read.load(Ordering::SeqCst) {
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                     data: {{\"choices\":[{{\"finish_reason\":\"length\",\"index\":0,\"delta\":{{}}}}]}}\n\ndata: [DONE]\n\n"
                );
            }
            return;
        }
        self.bodies.lock().unwrap().push(body);
        let answer = self.script.lock().unwrap().pop_front();
        match answer {
            Some(Answer::Line(line)) => {
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                );
                let text = line.replace('\n', "\\n");
                let _ = write!(
                    s,
                    "data: {{\"choices\":[{{\"finish_reason\":null,\"index\":0,\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n"
                );
                let _ = write!(
                    s,
                    "data: {{\"choices\":[{{\"finish_reason\":\"stop\",\"index\":0,\"delta\":{{}}}}]}}\n\ndata: [DONE]\n\n"
                );
            }
            Some(Answer::Hang) => {
                let mut sink = [0u8; 16];
                while matches!(reader.read(&mut sink), Ok(n) if n > 0) {}
                self.hung_up.fetch_add(1, Ordering::SeqCst);
            }
            Some(Answer::Drop) | None => {}
        }
    }

    fn requests(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

struct App {
    data: PathBuf,
    f: Arc<Fakes>,
    ui: Receiver<UiEvent>,
    cmd: Sender<UiCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

fn temp(name: &str) -> PathBuf {
    let d = env::temp_dir().join(format!("cay-model-path-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// The hash the fakes' crypto gives these bytes.
fn hash_of(bytes: &[u8]) -> String {
    use cay_platform::Crypto;
    let hash = fakes::platform().1.crypto.sha256(&mut &*bytes).unwrap();
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

fn mark(layout: &Layout, m: &Manifest, b: Build) {
    let crypto = fakes::platform().1.crypto;
    mark_build(&layout.build_dir(b), m, b, &crypto).unwrap();
}

fn manifest() -> Manifest {
    let p = |file: &str, size: usize| Pinned {
        file: file.into(),
        url: String::new(),
        sha256: hash_of(&vec![0u8; size]),
        size: size as u64,
    };
    Manifest {
        router: p("router.gguf", 3),
        small_router: p("small.gguf", 2),
        merged_router: None,
        speech: None,
        cpu: vec![p("cpu.zip", 1)],
        cuda: vec![p("cuda.zip", 1)],
        vulkan: vec![],
    }
}

/// A data folder with every model and build the manifest names.
fn installed(name: &str) -> Layout {
    let layout = Layout { root: temp(name) };
    let m = manifest();
    fs::create_dir_all(layout.root.join("models")).unwrap();
    fs::write(layout.model("router.gguf"), [0u8; 3]).unwrap();
    fs::write(layout.model("small.gguf"), [0u8; 2]).unwrap();
    for b in [Build::Cpu, Build::Cuda] {
        fs::create_dir_all(layout.build_dir(b)).unwrap();
        fs::write(layout.build_dir(b).join("llama-server.exe"), "x").unwrap();
        mark(&layout, &m, b);
    }
    layout
}

fn app_with(layout: Layout, cfg: ModelCfg, prepare: impl FnOnce(&Fakes)) -> App {
    app_on(layout, manifest(), cfg, prepare)
}

fn app_on(layout: Layout, manifest: Manifest, cfg: ModelCfg, prepare: impl FnOnce(&Fakes)) -> App {
    // Nothing listens on port 1.
    app_at(Cloud::stand_in(1), layout, manifest, cfg, prepare)
}

fn app_at(
    cloud: Cloud,
    layout: Layout,
    manifest: Manifest,
    cfg: ModelCfg,
    prepare: impl FnOnce(&Fakes),
) -> App {
    let (platform, f) = fakes::platform();
    f.shell.state().apps = vec![InstalledApp {
        name: "Notepad".into(),
        id: "notepad-id".into(),
        exe: None,
    }];
    f.processes.state().procs.push(ProcInfo {
        pid: 9,
        exe: "C:/x/Notepad.exe".into(),
    });
    // The user's last input was long ago, however long a route takes: a recent one would hold the step.
    f.input.state().last_input_age = Duration::from_secs(60);
    prepare(&f);
    let data = layout.root.clone();
    let (registry, rules, aliases) = builtin();
    let (ui_tx, ui) = unbounded();
    let (cmd, commands) = unbounded();
    let c = Coord::new(Wiring {
        planner: None,
        screens: cay_core::screen::Screens::new(Vec::new(), None),
        apps: Default::default(),
        switches: cay_app::island::Switches {
            one_command: true,
            ..Default::default()
        },
        data: Some(data.clone()),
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
            layout,
            manifest,
            cfg,
            own_pid: 1,
            stt_exe: "cay-stt.exe".into(),
            cloud,
        }),
    });
    App {
        data,
        f: Arc::new(f),
        ui,
        cmd,
        thread: Some(thread::spawn(move || c.run())),
    }
}

fn app(name: &str) -> App {
    app_with(installed(name), ModelCfg::default(), |_| {})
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
            match self.ui.recv_timeout(WAIT).unwrap() {
                UiEvent::Done { line, .. } => return Ok(line),
                UiEvent::Error { line } => return Err(line),
                _ => {}
            }
        }
    }

    fn launched(&self) -> Vec<LaunchSpec> {
        self.f.processes.state().launched.clone()
    }

    /// Waits for launch number `n` (from 0) and returns its line.
    fn wait_launch(&self, n: usize) -> LaunchSpec {
        let start = Instant::now();
        loop {
            if let Some(l) = self.launched().get(n) {
                return l.clone();
            }
            assert!(start.elapsed() < WAIT, "no launch {n}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Brings up the stand-in for launch number `n`.
    fn serve(&self, n: usize, llama: &Llama) -> LaunchSpec {
        let line = self.wait_launch(n);
        let at = line.args.iter().position(|a| a == "--port").unwrap();
        let port = line.args[at + 1].to_str().unwrap().parse().unwrap();
        let slots = line.args.iter().position(|a| a == "--slot-save-path");
        *llama.slots.lock().unwrap() = slots.map(|at| PathBuf::from(&line.args[at + 1]));
        llama.listen(port);
        line
    }

    fn apps_opened(&self) -> Vec<String> {
        self.f.shell.log.calls()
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

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < WAIT, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

const OPENED: &str = "launch_app(\"notepad-id\")";

#[test]
fn with_no_models_a_miss_says_so_and_rule_commands_still_work() {
    let a = app_with(
        Layout {
            root: temp("empty"),
        },
        ModelCfg::default(),
        |_| {},
    );
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    assert_eq!(
        s(strings::ERROR_MODELS_UNAVAILABLE, &[]),
        "Models aren't available; rule commands still work"
    );
    a.typed("open notepad");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert!(a.launched().is_empty(), "nothing to start");
}

#[test]
fn a_rule_command_never_reaches_the_router() {
    let a = app("rules");
    a.typed("open notepad");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert!(a.launched().is_empty());
}

#[test]
fn a_miss_is_routed_with_no_grammar_and_the_line_runs_the_skill() {
    let a = app("free");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    let reqs = llama.requests();
    assert_eq!(reqs.len(), 1);
    assert!(!reqs[0].contains("\"grammar\""), "{}", reqs[0]);
    assert!(reqs[0].contains("transcript: 1:could 2:you 3:get 4:notepad 5:going"));
    assert!(
        reqs[0].contains("Open an app"),
        "the prefix lists the skills"
    );
}

#[test]
fn a_reply_that_is_not_a_line_is_decoded_once_more_under_the_grammar() {
    let a = app("retry");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("Sure, opening it."), Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    let reqs = llama.requests();
    assert_eq!(reqs.len(), 2);
    assert!(!reqs[0].contains("\"grammar\""));
    assert!(reqs[1].contains("\"grammar\""));
}

#[test]
fn two_replies_that_do_not_parse_run_nothing_and_never_loop() {
    let a = app("giveup");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[
        Answer::Line("nope"),
        Answer::Line("o|99"),
        Answer::Line("o|4"),
    ]);
    a.serve(0, &llama);
    assert_eq!(a.result(), Err(s(strings::MISHEARD, &[])));
    assert!(a.apps_opened().is_empty());
    assert_eq!(llama.requests().len(), 2);
}

#[test]
fn no_skill_fits_is_said_without_a_retry() {
    let a = app("noskill");
    a.typed("what is the meaning of life");
    let llama = Llama::new(&[Answer::Line("-")]);
    a.serve(0, &llama);
    assert_eq!(a.result(), Err(s(strings::ERROR_NO_SKILL, &[])));
    assert_eq!(llama.requests().len(), 1);
}

#[test]
fn the_second_command_reuses_the_child() {
    let a = app("reuse");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("-"), Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert!(a.result().is_err());
    a.typed("could you get notepad going");
    assert!(a.result().is_ok());
    assert_eq!(a.launched().len(), 1);
}

#[test]
fn a_router_reads_the_prefix_once_before_its_first_route() {
    let a = app("prefix");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("-"), Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert!(a.result().is_err());
    assert_eq!(llama.prefix_reads.load(Ordering::SeqCst), 1);
    a.typed("could you get notepad going");
    assert!(a.result().is_ok());
    assert_eq!(llama.prefix_reads.load(Ordering::SeqCst), 1);
}

/// The files in the folder of saved prefixes.
fn saved(data: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(data.join("slots")).unwrap();
    files.map(|f| f.unwrap().path()).collect()
}

#[test]
fn the_cpu_reads_the_prefix_once_and_later_loads_put_it_back() {
    let layout = installed("saved-prefix");
    let run = || {
        let a = app_with(layout.clone(), ModelCfg::default(), |_| {});
        a.typed("could you get notepad going");
        let llama = Llama::new(&[Answer::Line("o|4")]);
        a.serve(0, &llama);
        assert!(a.result().is_ok());
        let count = |n: &AtomicUsize| n.load(Ordering::SeqCst);
        (count(&llama.prefix_reads), count(&llama.restores))
    };
    fs::create_dir_all(layout.slots()).unwrap();
    fs::write(layout.slots().join("of-another-model"), "saved").unwrap();
    assert_eq!(run(), (1, 0));
    let files = saved(&layout.root);
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(run(), (0, 1));
    // One the server refuses is read, and saved, again.
    fs::write(&files[0], "damaged").unwrap();
    assert_eq!(run(), (1, 0));
    assert_eq!(run(), (0, 1));
}

#[test]
fn a_gpu_reads_the_prefix_fast_enough_to_save_nothing() {
    let a = app_with(installed("gpu-prefix"), ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert!(a.result().is_ok());
    assert!(saved(&a.data).is_empty());
}

#[test]
fn a_command_stopped_while_the_prefix_is_read_leaves_it_to_finish_for_the_next() {
    let a = app("prefix-stopped");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    llama.hang_prefix_read.store(true, Ordering::SeqCst);
    let reads = || llama.prefix_reads.load(Ordering::SeqCst);
    a.typed("could you get notepad going");
    a.serve(0, &llama);
    wait_until("the prefix read", || reads() == 1);
    llama.hang_prefix_read.store(false, Ordering::SeqCst);
    a.cmd.send(UiCommand::Stop).unwrap();
    wait_until("the read after the stop", || reads() == 2);
    while a.ui.try_recv().is_ok() {}
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(reads(), 2);
}

#[test]
fn a_prefix_read_that_fails_does_not_lose_the_command_or_the_child() {
    let a = app("prefix-gone");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    llama.drop_prefix_read.store(true, Ordering::SeqCst);
    a.typed("could you get notepad going");
    a.serve(0, &llama);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.launched().len(), 1);
}

#[test]
fn a_child_still_loading_is_waited_for() {
    let a = app("loading");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    llama.loading.store(true, Ordering::SeqCst);
    a.serve(0, &llama);
    wait_until("health checks", || {
        llama.health_checks.load(Ordering::SeqCst) >= 2
    });
    assert!(llama.requests().is_empty(), "no request while it loads");
    llama.loading.store(false, Ordering::SeqCst);
    assert!(a.result().is_ok());
}

#[test]
fn a_lost_connection_probes_health_and_the_child_comes_back_without_a_respawn() {
    let a = app("gone");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Drop, Answer::Line("o|4")]);
    a.serve(0, &llama);
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    // Past the load check, a later health check is the driver's probe.
    let seen = llama.health_checks.load(Ordering::SeqCst);
    wait_until("the probe", || {
        llama.health_checks.load(Ordering::SeqCst) >= seen.max(2)
    });
    thread::sleep(Duration::from_millis(100));
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.launched().len(), 1, "the same child");
    assert_eq!(a.apps_opened(), [OPENED]);
}

#[test]
fn a_child_that_exits_is_started_again_for_the_next_command() {
    let a = app("exit");
    a.typed("could you get notepad going");
    let first = Llama::new(&[Answer::Line("-")]);
    a.serve(0, &first);
    assert!(a.result().is_err());
    // The fake numbers its children from 1.
    a.f.processes.exit(1);
    // The exit reaches the model thread, and a child gone with nothing left means Dormant.
    thread::sleep(Duration::from_millis(100));
    a.typed("could you get notepad going");
    let second = Llama::new(&[Answer::Line("o|4")]);
    a.serve(1, &second);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(second.requests().len(), 1);
}

#[test]
fn taking_a_command_back_ends_its_request_and_nothing_runs() {
    let a = app("cancel");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Hang]);
    a.serve(0, &llama);
    wait_until("the request", || !llama.requests().is_empty());
    a.cmd.send(UiCommand::CancelThinking).unwrap();
    wait_until("the hang-up", || llama.hung_up.load(Ordering::SeqCst) == 1);
    thread::sleep(Duration::from_millis(100));
    assert!(a.apps_opened().is_empty());
    // The queue is free for the next one.
    llama.script.lock().unwrap().push_back(Answer::Line("o|4"));
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
}

#[test]
fn the_emergency_stop_ends_a_route_and_a_late_line_runs_nothing() {
    let a = app("stop");
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Hang]);
    a.serve(0, &llama);
    wait_until("the request", || !llama.requests().is_empty());
    a.cmd.send(UiCommand::Stop).unwrap();
    wait_until("the hang-up", || llama.hung_up.load(Ordering::SeqCst) == 1);
    thread::sleep(Duration::from_millis(100));
    assert!(a.apps_opened().is_empty());
}

#[test]
fn a_launch_that_fails_says_models_are_unavailable() {
    let a = app_with(installed("nolaunch"), ModelCfg::default(), |f| {
        f.processes
            .log
            .fail_next("launch", cay_platform::PlatformError::NotFound);
    });
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    assert!(a.apps_opened().is_empty());
}

#[test]
fn models_downloaded_while_cay_runs_count_at_the_next_command() {
    let layout = Layout { root: temp("late") };
    let a = app_with(layout.clone(), ModelCfg::default(), |_| {});
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    let m = manifest();
    fs::create_dir_all(layout.root.join("models")).unwrap();
    fs::write(layout.model("small.gguf"), [0u8; 2]).unwrap();
    fs::create_dir_all(layout.build_dir(Build::Cpu)).unwrap();
    fs::write(layout.build_dir(Build::Cpu).join("llama-server.exe"), "x").unwrap();
    mark(&layout, &m, Build::Cpu);
    a.typed("could you get notepad going");
    a.serve(0, &Llama::new(&[Answer::Line("o|4")]));
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
}

fn rtx(f: &Fakes, free_gib: u64) {
    let mut g = f.gpu.state();
    g.adapters = vec![Adapter {
        luid: 7,
        name: "NVIDIA GeForce RTX 3060".into(),
        vram: 6 << 30,
        discrete: true,
    }];
    g.budgets.insert(
        7,
        VramInfo {
            budget: 6 << 30,
            usage: (6 - free_gib) << 30,
        },
    );
}

#[test]
fn a_free_gpu_runs_the_big_router_on_cuda_and_a_busy_one_the_small_router_on_the_cpu() {
    let a = app_with(installed("gpu"), ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    let line = a.serve(0, &Llama::new(&[Answer::Line("o|4")]));
    assert!(a.result().is_ok());
    let args: Vec<String> = line
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.iter().any(|a| a == "CUDA0"), "{args:?}");
    assert!(args.iter().any(|a| a.ends_with("router.gguf")), "{args:?}");
    assert!(
        line.exe.ends_with("cuda/llama-server.exe") || line.exe.ends_with("cuda\\llama-server.exe")
    );

    let a = app_with(installed("busy"), ModelCfg::default(), |f| rtx(f, 0));
    a.typed("could you get notepad going");
    let line = a.serve(0, &Llama::new(&[Answer::Line("o|4")]));
    assert!(a.result().is_ok());
    let args: Vec<String> = line
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args.iter().any(|a| a.ends_with("small.gguf")), "{args:?}");
    assert!(!args.iter().any(|a| a == "CUDA0"), "{args:?}");
}

#[test]
fn a_merged_router_reads_the_prefix_it_trained_on_and_a_plain_one_the_prefix_that_teaches_the_format()
 {
    let plain = app_with(installed("plain"), ModelCfg::default(), |f| rtx(f, 6));
    plain.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    plain.serve(0, &llama);
    assert!(plain.result().is_ok());
    let reqs = llama.requests();
    assert!(reqs[0].contains("gives o|2"), "{}", reqs[0]);
    assert!(!reqs[0].contains("net.wifi"), "only skills that can run");

    let layout = installed("trained");
    fs::write(layout.model("merged.gguf"), [0u8; 4]).unwrap();
    let mut m = manifest();
    m.merged_router = Some(Pinned {
        file: "merged.gguf".into(),
        url: String::new(),
        sha256: hash_of(&[0u8; 4]),
        size: 4,
    });
    let a = app_on(layout, m, ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4")]);
    let line = a.serve(0, &llama);
    assert!(a.result().is_ok());
    assert!(
        line.args
            .iter()
            .any(|x| x.to_string_lossy().ends_with("merged.gguf"))
    );
    let reqs = llama.requests();
    assert!(
        reqs[0].contains("w | net.wifi | Turn Wi-Fi on or off"),
        "{}",
        reqs[0]
    );
    assert!(reqs[0].contains("context: app=- window=- list=0 | transcript: 1:could"));
}

#[test]
fn a_router_reads_the_prefix_of_the_file_it_started_on_even_if_a_better_one_arrives_while_it_loads()
{
    let layout = installed("arrives");
    let mut m = manifest();
    m.merged_router = Some(Pinned {
        file: "merged.gguf".into(),
        url: String::new(),
        sha256: hash_of(&[0u8; 4]),
        size: 4,
    });
    let a = app_on(layout.clone(), m, ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    let llama = Llama::new(&[Answer::Line("o|4"), Answer::Line("o|4")]);
    llama.loading.store(true, Ordering::SeqCst);
    let line = a.serve(0, &llama);
    assert!(
        line.args
            .iter()
            .any(|x| x.to_string_lossy().ends_with("router.gguf"))
    );
    // The next command's scan finds the merged file while this child still loads the old one.
    fs::write(layout.model("merged.gguf"), [0u8; 4]).unwrap();
    a.typed("could you get notepad going");
    wait_until("health checks", || {
        llama.health_checks.load(Ordering::SeqCst) >= 4
    });
    llama.loading.store(false, Ordering::SeqCst);
    assert!(a.result().is_ok());
    let reqs = llama.requests();
    assert!(reqs[0].contains("gives o|2"), "{}", reqs[0]);
}

#[test]
fn a_model_that_fails_its_hash_is_never_started() {
    let layout = installed("badmodel");
    fs::write(layout.model("router.gguf"), [9u8; 3]).unwrap();
    fs::write(layout.model("small.gguf"), [9u8; 2]).unwrap();
    let a = app_with(layout, ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    assert!(a.launched().is_empty(), "{:?}", a.launched());
    assert!(a.apps_opened().is_empty());
}

#[test]
fn a_swapped_server_is_never_started() {
    let layout = installed("badexe");
    for b in [Build::Cpu, Build::Cuda] {
        fs::write(layout.build_dir(b).join("llama-server.exe"), "y").unwrap();
    }
    let a = app_with(layout, ModelCfg::default(), |f| rtx(f, 6));
    a.typed("could you get notepad going");
    assert_eq!(a.result(), Err(s(strings::ERROR_MODELS_UNAVAILABLE, &[])));
    assert!(a.launched().is_empty(), "{:?}", a.launched());
}

#[test]
fn the_hotkey_warms_the_router_before_any_command() {
    let a = app("press");
    let reg = a.f.hotkeys.state().registered.clone();
    let main = reg.iter().find(|(_, c)| *c == DEFAULT_HOTKEY).unwrap().0;
    a.f.hotkeys.state().events.send(HotkeyEvent::Down(main));
    a.wait_launch(0);
}

#[test]
fn with_no_models_the_hotkey_starts_nothing() {
    let a = app_with(
        Layout {
            root: temp("press-empty"),
        },
        ModelCfg::default(),
        |_| {},
    );
    let reg = a.f.hotkeys.state().registered.clone();
    let main = reg.iter().find(|(_, c)| *c == DEFAULT_HOTKEY).unwrap().0;
    a.f.hotkeys.state().events.send(HotkeyEvent::Down(main));
    a.typed("open notepad");
    assert!(a.result().is_ok());
    assert!(a.launched().is_empty());
}

#[test]
fn idle_children_go_after_the_dormant_time_and_come_back_on_use() {
    let cfg = ModelCfg {
        dormant_after: Duration::from_secs(1),
        ..ModelCfg::default()
    };
    let a = app_with(installed("dormant"), cfg, |_| {});
    a.typed("could you get notepad going");
    a.serve(0, &Llama::new(&[Answer::Line("-")]));
    assert!(a.result().is_err());
    wait_until("the child to be killed", || {
        !a.f.processes.state().killed.is_empty()
    });
    a.typed("could you get notepad going");
    a.serve(1, &Llama::new(&[Answer::Line("o|4")]));
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.launched().len(), 2);
}

#[test]
fn quitting_ends_the_children() {
    let mut a = app("quit");
    a.typed("could you get notepad going");
    a.serve(0, &Llama::new(&[Answer::Line("-")]));
    assert!(a.result().is_err());
    a.cmd.send(UiCommand::Quit).unwrap();
    a.thread.take().unwrap().join().unwrap();
    assert_eq!(a.f.processes.state().killed.len(), 1);
}

fn pin(file: &str, bytes: &[u8]) -> Pinned {
    Pinned {
        file: file.into(),
        url: String::new(),
        sha256: hash_of(bytes),
        size: bytes.len() as u64,
    }
}

const XLIT_FILES: [&str; 3] = [
    "indicxlit-encoder.onnx",
    "indicxlit-decoder.onnx",
    "indicxlit-vocab.json",
];

fn speech_manifest() -> Manifest {
    Manifest {
        speech: Some(SpeechPins {
            srota: pin("srota.gguf", &[0; 4]),
            mmproj: pin("mmproj.gguf", &[0; 5]),
            xlit: XLIT_FILES.map(|f| pin(f, &[0])),
            voice: ["v1", "v2", "v3", "v4"].map(|f| pin(f, &[0])),
        }),
        ..manifest()
    }
}

/// A data folder with the routers, Srota and IndicXlit.
fn speech_app(name: &str, prepare: impl FnOnce(&Fakes)) -> App {
    speech_app_at(Cloud::stand_in(1), name, prepare)
}

fn speech_app_at(cloud: Cloud, name: &str, prepare: impl FnOnce(&Fakes)) -> App {
    let layout = installed(name);
    fs::write(layout.model("srota.gguf"), [0u8; 4]).unwrap();
    fs::write(layout.model("mmproj.gguf"), [0u8; 5]).unwrap();
    for f in XLIT_FILES {
        fs::write(layout.model(f), [0u8]).unwrap();
    }
    app_at(
        cloud,
        layout,
        speech_manifest(),
        ModelCfg::default(),
        prepare,
    )
}

impl App {
    /// One press and its release.
    fn press(&self) {
        let reg = self.f.hotkeys.state().registered.clone();
        let main = reg.iter().find(|(_, c)| *c == DEFAULT_HOTKEY).unwrap().0;
        self.f.hotkeys.state().events.send(HotkeyEvent::Down(main));
        self.f.hotkeys.state().events.send(HotkeyEvent::Up(main));
    }

    /// The mic hears this level for half a second, and a second press sends it.
    fn press_and_say(&self, level: i16) {
        let opened = || {
            let calls = self.f.audio.log.calls();
            calls.iter().filter(|c| c.starts_with("open_mic")).count()
        };
        let before = opened();
        self.press();
        // On a busy PC the app may see the press late, and the guard below counts from then.
        wait_until("the microphone", || opened() > before);
        for _ in 0..25 {
            self.f.audio.state().mic.send([level; 320]);
        }
        thread::sleep(cay_core::input::REPRESS_GUARD + Duration::from_millis(50));
        self.press();
    }

    /// Every transcript the island shows, on the way to the line the command ends with.
    fn shown_and_result(&self) -> (Vec<String>, Result<String, String>) {
        let mut shown = Vec::new();
        loop {
            match self.ui.recv_timeout(WAIT).unwrap() {
                UiEvent::Thinking { transcript } => shown.push(transcript),
                UiEvent::Done { line, .. } => return (shown, Ok(line)),
                UiEvent::Error { line } => return (shown, Err(line)),
                _ => {}
            }
        }
    }

    /// Brings up the router and Srota, which starts after it.
    fn serve_router_and_srota(&self, router: &Llama, srota: &Llama) {
        self.serve(0, router);
        let line = self.serve(1, srota);
        assert!(line.args.iter().any(|a| a == "--mmproj"), "{line:?}");
    }
}

#[test]
fn a_press_is_decoded_and_its_words_run_like_a_typed_command() {
    let a = speech_app("said", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line("open notepad")]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    let (shown, result) = a.shown_and_result();
    assert_eq!(shown, ["", "open notepad"]);
    assert_eq!(result, Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert!(router.requests().is_empty(), "the rules took it");
    let reqs = srota.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].contains("\"input_audio\""), "{}", reqs[0]);
    assert!(reqs[0].contains("language None<asr_text>"), "{}", reqs[0]);
    assert!(reqs[0].contains("\"temperature\":0"), "{}", reqs[0]);
}

#[test]
fn quiet_after_speech_sends_it_with_no_second_press() {
    let a = speech_app("said-quiet", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line("open notepad")]));
    a.press();
    for level in [3000, 0] {
        for _ in 0..60 {
            a.f.audio.state().mic.send([level; 320]);
        }
    }
    a.serve_router_and_srota(&router, &srota);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}

/// Frames at this level, 20 ms each.
fn mic(a: &App, level: i16, frames: usize) {
    for _ in 0..frames {
        a.f.audio.state().mic.send([level; 320]);
    }
}

/// What the island showed since the last look. Listening is all it may show in a pause.
fn only_listening(a: &App) {
    for e in a.ui.try_iter() {
        assert!(
            matches!(
                e,
                UiEvent::Listening { .. } | UiEvent::Note(_) | UiEvent::Anchor(_)
            ),
            "something showed before the command ended"
        );
    }
}

#[test]
fn a_pause_gets_the_words_and_the_plan_ready_and_shows_nothing_until_the_end() {
    let a = speech_app("early", |f| rtx(f, 6));
    let router = Llama::new(&[Answer::Line("o|4")]);
    let srota = Llama::new(&[Answer::Line("could you get notepad going")]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the plan asked for in the pause", || {
        router.requests().len() == 1
    });
    thread::sleep(Duration::from_millis(200));
    only_listening(&a);
    assert!(a.apps_opened().is_empty());
    mic(&a, 0, 40);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert_eq!((srota.requests().len(), router.requests().len()), (1, 1));
}

#[test]
fn without_a_gpu_a_pause_waits_for_the_end_before_it_is_decoded() {
    let a = speech_app("early-cpu", |_| {});
    let srota = Llama::new(&[Answer::Line("open notepad")]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    thread::sleep(Duration::from_secs(1));
    assert!(srota.requests().is_empty());
    mic(&a, 0, 40);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(srota.requests().len(), 1);
}

#[test]
fn words_after_a_pause_replace_what_was_begun_in_it() {
    let a = speech_app("early-more", |f| rtx(f, 6));
    let router = Llama::new(&[Answer::Line("o|4")]);
    let srota = Llama::new(&[
        Answer::Line("could you get notepad going"),
        Answer::Line("open notepad"),
    ]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the plan asked for in the pause", || {
        router.requests().len() == 1
    });
    mic(&a, 3000, 25);
    mic(&a, 0, 60);
    let (shown, result) = a.shown_and_result();
    assert_eq!(shown, ["", "open notepad"]);
    assert_eq!(result, Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert_eq!((srota.requests().len(), router.requests().len()), (2, 1));
}

/// A press with both models up before the first word.
fn listening_with(a: &App, router: &Llama, srota: &Llama) {
    a.press();
    a.serve_router_and_srota(router, srota);
    wait_until("Srota to load", || {
        srota.health_checks.load(Ordering::SeqCst) > 0
    });
    thread::sleep(Duration::from_millis(300));
    // The quiet room speech is told from.
    mic(a, 0, 15);
}

#[test]
fn words_are_decoded_while_they_are_spoken_and_only_the_last_ones_run() {
    let a = speech_app("so-far", |f| rtx(f, 6));
    let srota = Llama::new(&[
        Answer::Line("open chrome"),
        Answer::Line("open notepad"),
        Answer::Line("open notepad"),
    ]);
    listening_with(&a, &Llama::new(&[]), &srota);
    for n in 1..=2 {
        mic(&a, 3000, 30);
        wait_until("a decode of the words so far", || {
            srota.requests().len() == n
        });
        thread::sleep(Duration::from_millis(100));
    }
    only_listening(&a);
    assert!(a.apps_opened().is_empty());
    mic(&a, 0, 60);
    let (shown, result) = a.shown_and_result();
    assert_eq!(shown, ["", "open notepad"]);
    assert_eq!(result, Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert_eq!(srota.requests().len(), 3);
}

#[test]
fn a_decode_of_the_words_so_far_never_holds_up_the_command() {
    let a = speech_app("so-far-slow", |f| rtx(f, 6));
    let srota = Llama::new(&[Answer::Hang, Answer::Line("open notepad")]);
    listening_with(&a, &Llama::new(&[]), &srota);
    mic(&a, 3000, 30);
    wait_until("a decode of the words so far", || {
        srota.requests().len() == 1
    });
    mic(&a, 3000, 60);
    mic(&a, 0, 60);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert_eq!(srota.requests().len(), 2, "one at a time");
    assert_eq!(srota.hung_up.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_gpu_nothing_is_decoded_while_they_speak() {
    let a = speech_app("so-far-cpu", |_| {});
    let srota = Llama::new(&[Answer::Line("open notepad")]);
    listening_with(&a, &Llama::new(&[]), &srota);
    mic(&a, 3000, 90);
    thread::sleep(Duration::from_millis(300));
    assert!(srota.requests().is_empty());
    mic(&a, 0, 60);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
}

#[test]
fn a_decode_that_fails_in_the_pause_is_tried_again_at_the_end() {
    let a = speech_app("early-fails", |f| rtx(f, 6));
    let router = Llama::new(&[]);
    let srota = Llama::new(&[Answer::Line(" "), Answer::Line("open notepad")]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the decode in the pause", || srota.requests().len() == 1);
    thread::sleep(Duration::from_millis(200));
    mic(&a, 0, 40);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}

#[test]
fn a_plan_that_fails_in_the_pause_is_asked_for_again_at_the_end() {
    let a = speech_app("early-route-fails", |f| rtx(f, 6));
    let router = Llama::new(&[Answer::Drop, Answer::Line("o|4")]);
    let srota = Llama::new(&[Answer::Line("could you get notepad going")]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the plan asked for in the pause", || {
        router.requests().len() == 1
    });
    thread::sleep(Duration::from_millis(200));
    only_listening(&a);
    mic(&a, 0, 40);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert_eq!(router.requests().len(), 2);
}

#[test]
fn a_stop_in_the_pause_runs_nothing() {
    let a = speech_app("early-stop", |f| rtx(f, 6));
    let router = Llama::new(&[Answer::Line("o|4")]);
    let srota = Llama::new(&[Answer::Line("could you get notepad going")]);
    a.press();
    mic(&a, 3000, 50);
    mic(&a, 0, 20);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the plan asked for in the pause", || {
        router.requests().len() == 1
    });
    a.cmd.send(UiCommand::Stop).unwrap();
    wait_until("the stop", || {
        a.ui.try_iter().any(|e| matches!(e, UiEvent::Stopped))
    });
    mic(&a, 0, 60);
    thread::sleep(Duration::from_millis(300));
    assert!(a.apps_opened().is_empty());
    assert!(
        !a.ui
            .try_iter()
            .any(|e| matches!(e, UiEvent::Progress { .. }))
    );
}

#[test]
fn english_only_tells_srota_so_from_the_next_press() {
    let a = speech_app("english", |_| {});
    let srota = Llama::new(&[Answer::Line("open notepad"), Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    assert!(a.result().is_ok());
    a.cmd.send(UiCommand::ToggleEnglish).unwrap();
    thread::sleep(cay_core::input::REPRESS_GUARD);
    a.press_and_say(3000);
    assert!(a.result().is_ok());
    let reqs = srota.requests();
    assert!(reqs[0].contains("language None<asr_text>"));
    assert!(reqs[1].contains("language English<asr_text>"));
}

const SAVED_KEY: &str = "sk-test-not-a-key";

/// Stands in for OpenAI: gives each request the next answer, after `wait`, and keeps what came.
fn openai(
    wait: Duration,
    answers: &'static [(&'static str, &'static str)],
) -> (Cloud, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let cloud = Cloud::stand_in(listener.local_addr().unwrap().port());
    let came: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = came.clone();
    thread::spawn(move || {
        for (mut stream, (status, body)) in listener.incoming().flatten().zip(answers) {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            while !head.ends_with("\r\n\r\n") {
                let from = head.len();
                reader.read_line(&mut head).unwrap();
                if let Some(v) = head[from..].to_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut sent = vec![0; length];
            reader.read_exact(&mut sent).unwrap();
            seen.lock()
                .unwrap()
                .push(head + &String::from_utf8_lossy(&sent));
            thread::sleep(wait);
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (cloud, came)
}

fn with_key(f: &Fakes) {
    keys::save(&f.secrets, Provider::OpenAi, SAVED_KEY).unwrap();
}

#[test]
fn cloud_speech_sends_the_clip_and_runs_the_words_without_srota() {
    let (cloud, came) = openai(Duration::ZERO, &[("200 OK", r#"{"text":"ओपन नोटपैड।"}"#)]);
    let a = speech_app_at(cloud, "cloud", with_key);
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    let (router, srota) = (Llama::new(&[]), Llama::new(&[]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    let (shown, result) = a.shown_and_result();
    assert_eq!(shown, ["", "open Notepad"]);
    assert_eq!(result, Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert!(srota.requests().is_empty());
    let came = came.lock().unwrap();
    assert_eq!(came.len(), 1);
    assert!(came[0].starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
    let head = came[0].to_lowercase();
    assert!(head.contains(&format!("authorization: bearer {SAVED_KEY}")));
    for part in ["gpt-transcribe", "RIFF", "filename=\"clip.wav\""] {
        assert!(came[0].contains(part), "{part}");
    }
}

#[test]
fn openai_failing_on_the_words_so_far_says_nothing_and_is_not_asked_again_until_the_end() {
    let (cloud, came) = openai(
        Duration::ZERO,
        &[("500 Oops", "{}"), ("200 OK", r#"{"text":"open notepad"}"#)],
    );
    let a = speech_app_at(cloud, "cloud-so-far", with_key);
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    let srota = Llama::new(&[]);
    listening_with(&a, &Llama::new(&[]), &srota);
    mic(&a, 3000, 30);
    wait_until("the words so far sent", || came.lock().unwrap().len() == 1);
    thread::sleep(Duration::from_millis(200));
    mic(&a, 3000, 120);
    thread::sleep(Duration::from_millis(200));
    assert_eq!(came.lock().unwrap().len(), 1);
    mic(&a, 0, 60);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    assert!(srota.requests().is_empty());
}

#[test]
fn a_saved_key_sends_nothing_until_cloud_speech_is_on() {
    let (cloud, came) = openai(Duration::ZERO, &[("200 OK", r#"{"text":"open notepad"}"#)]);
    let a = speech_app_at(cloud, "cloud-off", with_key);
    let srota = Llama::new(&[Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    assert!(a.result().is_ok());
    assert_eq!(srota.requests().len(), 1);
    assert!(came.lock().unwrap().is_empty());
}

#[test]
fn a_refused_key_falls_back_to_srota_says_so_and_turns_cloud_speech_off() {
    let no = r#"{"error":{"code":"invalid_api_key","message":"sk-..."}}"#;
    let (cloud, came) = openai(
        Duration::ZERO,
        Box::leak(Box::new([("401 Unauthorized", no), ("200 OK", "{}")])),
    );
    let a = speech_app_at(cloud, "cloud-refused", with_key);
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    let srota = Llama::new(&[Answer::Line("open notepad"), Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    let (done, why) = (
        s(strings::DONE_GENERIC, &[]),
        s(strings::CLOUD_BAD_KEY, &[]),
    );
    assert_eq!(a.result(), Ok(format!("{done} {why}")));
    thread::sleep(cay_core::input::REPRESS_GUARD);
    a.press_and_say(3000);
    assert_eq!(a.result(), Ok(done));
    assert_eq!(srota.requests().len(), 2);
    assert_eq!(came.lock().unwrap().len(), 1);
}

#[test]
fn without_a_key_cloud_speech_stays_off() {
    let (cloud, came) = openai(Duration::ZERO, &[("200 OK", "{}")]);
    let a = speech_app_at(cloud, "cloud-no-key", |_| {});
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    assert_eq!(a.result(), Err(s(strings::CLOUD_NO_KEY, &[])));
    let srota = Llama::new(&[Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert!(came.lock().unwrap().is_empty());
}

#[test]
fn a_stop_while_openai_listens_runs_nothing() {
    let (cloud, came) = openai(
        Duration::from_millis(500),
        &[("200 OK", r#"{"text":"open notepad"}"#)],
    );
    let a = speech_app_at(cloud, "cloud-stop", with_key);
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    a.press_and_say(3000);
    wait_until("the clip sent", || came.lock().unwrap().len() == 1);
    a.cmd.send(UiCommand::Stop).unwrap();
    thread::sleep(Duration::from_secs(1));
    assert!(a.apps_opened().is_empty());
}

/// The app's own donations, and the user's agreement to them.
fn donating(a: &App) -> Donations {
    let d = Donations::new(&a.data, Arc::new(fakes::platform().0));
    let ticked = Ticked {
        adult: true,
        in_india: true,
    };
    d.agree(ticked, SystemTime::now()).unwrap();
    d
}

#[test]
fn a_command_is_kept_only_once_the_user_agreed() {
    let a = speech_app("donate", |_| {});
    let srota = Llama::new(&[Answer::Line("open notepad"), Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    assert!(a.result().is_ok());
    assert!(!a.data.join("donation").exists());
    let d = donating(&a);
    thread::sleep(cay_core::input::REPRESS_GUARD);
    a.press_and_say(3000);
    assert!(a.result().is_ok());
    let clips = d.clips().unwrap();
    assert_eq!(clips.len(), 1);
    // The lock around it counts as a few milliseconds.
    assert_eq!(clips[0].length.as_millis() / 10, 50);
}

#[test]
fn a_command_taken_back_before_its_words_came_is_not_kept() {
    for (name, back) in [
        ("donate-esc", UiCommand::CancelThinking),
        ("donate-stop", UiCommand::Stop),
    ] {
        let a = speech_app(name, |_| {});
        let d = donating(&a);
        let srota = Llama::new(&[Answer::Hang]);
        a.press_and_say(3000);
        a.serve_router_and_srota(&Llama::new(&[]), &srota);
        wait_until("the request", || !srota.requests().is_empty());
        // It is saved after the request goes out.
        wait_until("the recording kept", || d.clips().unwrap().len() == 1);
        a.cmd.send(back).unwrap();
        wait_until("the recording gone", || d.clips().unwrap().is_empty());
    }
}

impl App {
    /// Waits until Settings shows donation as `want` does, and returns it.
    fn donation(&self, want: impl Fn(&Donation) -> bool) -> Donation {
        loop {
            match self.ui.recv_timeout(WAIT).unwrap() {
                UiEvent::OpenSettings(s) | UiEvent::Settings(s) if want(&s.donation) => {
                    return s.donation;
                }
                _ => {}
            }
        }
    }

    fn wish(&self, wish: Wish) {
        self.cmd.send(UiCommand::Donate(wish)).unwrap();
    }
}

#[test]
fn a_sentence_read_aloud_is_kept_with_its_text_and_runs_nothing() {
    let a = speech_app("read-aloud", |_| {});
    a.cmd.send(UiCommand::OpenSettings).unwrap();
    a.wish(Wish::Read);
    a.wish(Wish::Agree(Ticked {
        adult: true,
        in_india: true,
    }));
    let first = a.donation(|d| d.sentence.is_some());
    assert!(!first.reading && first.clips.is_empty());
    a.wish(Wish::Read);
    a.donation(|d| d.reading);
    mic(&a, 3000, 60);
    mic(&a, 0, 60);
    let after = a.donation(|d| !d.reading);
    assert_eq!(after.clips.len(), 1);
    assert_eq!(after.clips[0].read, first.sentence);
    assert_ne!(after.sentence, first.sentence);
    a.wish(Wish::Play(after.clips[0].id.clone()));
    wait_until("the playback", || !a.f.audio.state().played.is_empty());
    a.wish(Wish::Withdraw);
    let off = a.donation(|d| d.sentence.is_none());
    assert!(off.clips.is_empty() && !a.data.join("donation").exists());
    assert!(a.launched().is_empty() && a.apps_opened().is_empty());
}

#[test]
fn a_command_spoken_while_reading_is_never_kept_as_the_sentence() {
    let a = speech_app("read-press", |_| {});
    let d = donating(&a);
    a.cmd.send(UiCommand::OpenSettings).unwrap();
    a.wish(Wish::Read);
    a.donation(|d| d.reading);
    let srota = Llama::new(&[Answer::Line("open notepad")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&Llama::new(&[]), &srota);
    assert!(a.result().is_ok());
    wait_until("the recording kept", || d.clips().unwrap().len() == 1);
    let clips = d.clips().unwrap();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].read, None);
}

#[test]
fn six_seconds_with_no_speech_says_so_and_runs_nothing() {
    let a = speech_app("said-none", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[]));
    a.press();
    for _ in 0..320 {
        a.f.audio.state().mic.send([0; 320]);
    }
    a.serve_router_and_srota(&router, &srota);
    assert_eq!(a.result(), Err(s(strings::HEARD_NOTHING, &[])));
    assert!(srota.requests().is_empty());
    assert!(a.apps_opened().is_empty());
}

#[test]
fn listening_turns_into_thinking_with_nothing_between() {
    let a = speech_app("said-order", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line("open notepad")]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    let mut seen = Vec::new();
    loop {
        match a.ui.recv_timeout(WAIT).unwrap() {
            UiEvent::Listening { .. } => seen.push("listening"),
            UiEvent::Thinking { .. } => seen.push("thinking"),
            UiEvent::ListeningEnded => seen.push("ended"),
            UiEvent::Done { .. } | UiEvent::Error { .. } => break,
            _ => {}
        }
    }
    // Thinking is in place before listening lets go, so the island never empties.
    assert_eq!(seen, ["listening", "thinking", "ended", "thinking"]);
}

#[test]
fn words_the_rules_miss_go_to_the_router() {
    let a = speech_app("said-miss", |_| {});
    let router = Llama::new(&[Answer::Line("o|4")]);
    let srota = Llama::new(&[Answer::Line(" could you get notepad going ")]);
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
    let reqs = router.requests();
    assert!(reqs[0].contains("transcript: 1:could 2:you 3:get 4:notepad 5:going"));
}

#[test]
fn silence_says_so_and_never_reaches_srota() {
    let a = speech_app("silent", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[]));
    a.press_and_say(0);
    a.serve_router_and_srota(&router, &srota);
    assert_eq!(a.result(), Err(s(strings::HEARD_NOTHING, &[])));
    assert!(srota.requests().is_empty());
    assert!(a.apps_opened().is_empty());
}

#[test]
fn a_decode_with_no_words_says_so_and_runs_nothing() {
    let a = speech_app("no-words", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line(" ")]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    assert_eq!(a.result(), Err(s(strings::HEARD_NOTHING, &[])));
    assert!(a.apps_opened().is_empty());
}

#[test]
fn with_no_srota_a_press_says_so_and_typing_keeps_working() {
    let a = app("no-srota");
    a.press_and_say(3000);
    assert_eq!(a.result(), Err(s(strings::SPEECH_NOT_INSTALLED, &[])));
    a.typed("open notepad");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}

#[test]
fn a_microphone_that_will_not_open_says_so() {
    let a = speech_app("no-mic", |f| {
        f.audio
            .log
            .fail_next("open_mic", cay_platform::PlatformError::NotFound);
    });
    a.press();
    assert_eq!(a.result(), Err(s(strings::MIC_UNAVAILABLE, &[])));
}

#[test]
fn the_emergency_stop_ends_a_decode_and_a_late_transcript_runs_nothing() {
    let a = speech_app("stop-said", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Hang]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the request", || !srota.requests().is_empty());
    a.cmd.send(UiCommand::Stop).unwrap();
    wait_until("the hang-up", || srota.hung_up.load(Ordering::SeqCst) == 1);
    thread::sleep(Duration::from_millis(100));
    assert!(a.apps_opened().is_empty());
}

#[test]
fn esc_on_the_thinking_island_takes_a_decode_back() {
    let a = speech_app("esc-said", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Hang]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    wait_until("the request", || !srota.requests().is_empty());
    a.cmd.send(UiCommand::CancelThinking).unwrap();
    wait_until("the hang-up", || srota.hung_up.load(Ordering::SeqCst) == 1);
    a.typed("open notepad");
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}

#[test]
fn devanagari_with_no_worker_runs_nothing() {
    let a = speech_app("no-worker", |_| {});
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line("नोटपैड खोलो")]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    assert!(a.result().is_err());
    assert!(a.apps_opened().is_empty());
}

/// Speaks the worker's side of the pipes in a launch line, as `cay-stt` does.
#[cfg(windows)]
fn stand_in_worker(line: &LaunchSpec, latin: &'static str) {
    use std::os::windows::io::{BorrowedHandle, RawHandle};

    use cay_core::speech::proto::{self, Frame, HelloReply, Text, Xlit};

    let copy = |h: cay_platform::PipeHandle| {
        // SAFETY: the handle is open for the length of this call: the launch line's pipes outlive it.
        let handle = unsafe { BorrowedHandle::borrow_raw(h.0 as usize as RawHandle) };
        fs::File::from(handle.try_clone_to_owned().unwrap())
    };
    let (Some(input), Some(output)) = (line.stdin, line.stdout) else {
        return;
    };
    let (mut input, mut output) = (copy(input), copy(output));
    thread::spawn(move || {
        while let Ok(Some(raw)) = proto::read_raw(&mut input) {
            let reply = match Frame::decode(&raw).unwrap() {
                Frame::Hello(h) => Frame::HelloReply(HelloReply {
                    v: h.v,
                    engine: h.engine,
                    ready: true,
                    rss_kb: 0,
                }),
                Frame::Xlit(x) => {
                    assert!(x.text.as_str().ends_with("खोलो"));
                    Frame::XlitResult(Xlit {
                        id: x.id,
                        text: Text::new(latin),
                    })
                }
                other => panic!("unexpected {}", other.name()),
            };
            proto::write_frame(&mut output, &reply).unwrap();
        }
    });
}

#[test]
#[cfg(windows)]
fn devanagari_comes_back_from_the_worker_in_latin_and_runs() {
    let a = speech_app("romanised", |f| {
        f.processes.state().on_launch =
            Some(Box::new(|line| stand_in_worker(line, "open notepad")));
    });
    let (router, srota) = (Llama::new(&[]), Llama::new(&[Answer::Line("नोटपैड खोलो")]));
    a.press_and_say(3000);
    a.serve_router_and_srota(&router, &srota);
    let (shown, result) = a.shown_and_result();
    assert_eq!(shown, ["", "open notepad"]);
    assert_eq!(result, Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}

#[test]
fn an_app_opens_while_the_next_command_is_still_being_said() {
    let a = speech_app("begun", |f| rtx(f, 6));
    let srota = Llama::new(&[
        Answer::Line("open notepad and set"),
        Answer::Line("open notepad and set the"),
        Answer::Line("Open Notepad and set the volume to 30"),
    ]);
    listening_with(&a, &Llama::new(&[]), &srota);
    for n in 1..=2 {
        assert!(a.apps_opened().is_empty(), "one decode settles nothing");
        mic(&a, 3000, 30);
        wait_until("a decode of the words so far", || {
            srota.requests().len() == n
        });
        thread::sleep(Duration::from_millis(100));
    }
    wait_until("Notepad, with the microphone still open", || {
        a.apps_opened() == [OPENED]
    });
    assert_eq!(a.f.audio.state().volume, 50);
    mic(&a, 0, 60);
    wait_until("the volume", || a.f.audio.state().volume == 30);
    assert_eq!(a.apps_opened(), [OPENED], "and not again");
    assert_eq!(srota.requests().len(), 3);
}

#[test]
#[cfg(windows)]
fn hindi_from_cloud_speech_is_romanised_on_a_pc_without_srota() {
    let (cloud, _) = openai(Duration::ZERO, &[("200 OK", r#"{"text":"नोटपैड खोलो"}"#)]);
    let layout = installed("cloud-romanised");
    for f in XLIT_FILES {
        fs::write(layout.model(f), [0u8]).unwrap();
    }
    let a = app_at(cloud, layout, speech_manifest(), ModelCfg::default(), |f| {
        with_key(f);
        f.processes.state().on_launch =
            Some(Box::new(|line| stand_in_worker(line, "open notepad")));
    });
    a.cmd.send(UiCommand::ToggleCloud).unwrap();
    a.press_and_say(3000);
    a.serve(0, &Llama::new(&[]));
    assert_eq!(a.result(), Ok(s(strings::DONE_GENERIC, &[])));
    assert_eq!(a.apps_opened(), [OPENED]);
}
