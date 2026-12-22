//! Spike S28: how fast the accessibility tree reads against the 0.5 s bar, and sends with read-back.
//!
//! `s28 local` starts its own Chrome on a new temporary profile, on a chat page it serves itself on
//! 127.0.0.1, and closes both afterwards: it never touches another Chrome, profile or account. `s28
//! site` is for a person at the keyboard: it reads the window they click, and sends only when they type
//! "send it" at the console. Nothing a window shows goes anywhere but this console.

use std::fmt::Write as _;
use std::io::{BufRead, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use cay_core::exec::TaskProvenance;
use cay_core::exec::step::{CardAnswer, Executor, TaskEvent, TaskRun, WorkerCmd};
use cay_core::perception::{ScreenRead, read_chat};
use cay_core::sched::{
    LOOP_TIME_LIMIT, Origin, SchedCmd, SchedEvent, Scheduler, TYPING_QUIET, TaskKind, TaskSpec,
    TaskState,
};
use cay_core::screen::{ScreenSend, Screens, send_manifest};
use cay_core::skills::SkillRegistry;
use cay_platform::{A11y, Element, Input, Platform, Shell, Windows};
use cay_platform_windows::{
    WinA11y, WinClipboard, WinCrypto, WinInput, WinWindows, set_dpi_aware, top_windows_of,
};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::card::{Card, CardBody, Reply};
use cay_skill_api::ids::{SkillId, TaskId, WindowId};
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::notes::{SHIPPED_NOTES, parse_notes};
use cay_skill_api::plan::{Plan, PlanLine, PlanSource};
use cay_skill_api::skill::{CancelToken, MemoryView, Skill};
use cay_skill_api::text::{Transcript, Word};

const FIXTURE: &str = include_str!("../../../bench/fixtures/chat.html");
/// The bar this spike measures against.
const READ_BAR: Duration = Duration::from_millis(500);
const READ_DEPTH: u8 = 32;
const READ_BUDGET: Duration = Duration::from_millis(1500);
const TASK: TaskId = TaskId(1);
const SEND_TIMEOUT: Duration = Duration::from_secs(40);
/// How long to wait for the person's input to go quiet before a test takes focus.
const IDLE_WAIT: Duration = Duration::from_secs(30);

pub struct Report {
    pub report: String,
    pub pass: bool,
}

pub fn run(args: &[String]) -> Result<Report, String> {
    set_dpi_aware();
    match args.get(1).map(String::as_str) {
        Some("local") => local(args),
        Some("site") => site(args),
        _ => Err("usage: cay-bench s28 local [--reads N] [--sends N] [--rows N] [--chrome PATH]\n       \
                cay-bench s28 site --label NAME [--reads N] [--to CHAT --text WORDS]"
            .into()),
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let at = args.iter().position(|a| a == name)?;
    args.get(at + 1).map(String::as_str)
}

pub(crate) fn number(args: &[String], name: &str, default: usize) -> Result<usize, String> {
    flag(args, name).map_or(Ok(default), |v| {
        v.parse().map_err(|_| format!("{name} takes a number"))
    })
}

// ---- reading -------------------------------------------------------------------------------------

/// The first read of a window by a new reader, and warm reads after it.
struct Timing {
    cold: Duration,
    warm: Vec<Duration>,
    elements: usize,
}

impl Timing {
    fn p(&self, q: f64) -> Duration {
        let mut v = self.warm.clone();
        v.sort_unstable();
        let at = ((v.len() as f64 * q).ceil() as usize).saturating_sub(1);
        v.get(at).copied().unwrap_or_default()
    }

    fn pass(&self) -> bool {
        !self.warm.is_empty() && self.p(0.95) <= READ_BAR
    }

    fn line(&self) -> String {
        format!(
            "read: cold {} ms, warm p50 {} ms, p95 {} ms over {} reads, {} elements; bar {} ms: {}\n",
            self.cold.as_millis(),
            self.p(0.5).as_millis(),
            self.p(0.95).as_millis(),
            self.warm.len(),
            self.elements,
            READ_BAR.as_millis(),
            if self.pass() { "pass" } else { "FAIL" },
        )
    }
}

fn time_reads(a11y: &dyn A11y, w: WindowId, reads: usize) -> Result<Timing, String> {
    let read = || {
        let t = Instant::now();
        let all = a11y
            .tree(w, READ_DEPTH, READ_BUDGET)
            .map_err(|e| format!("reading the window failed: {e:?}"))?;
        Ok::<_, String>((t.elapsed(), all.len()))
    };
    let (cold, _) = read()?;
    sleep(Duration::from_millis(200));
    let mut warm = Vec::with_capacity(reads);
    let mut elements = 0;
    for _ in 0..reads {
        let (t, n) = read()?;
        warm.push(t);
        elements = n;
    }
    Ok(Timing {
        cold,
        warm,
        elements,
    })
}

// ---- the local run: a Chrome of its own ----------------------------------------------------------

/// A Chrome this run started, on a profile folder this run created. Dropping it ends that process tree
/// and removes that folder, and nothing else.
pub(crate) struct OwnChrome {
    child: Child,
    profile: PathBuf,
}

impl OwnChrome {
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub(crate) fn profile(&self) -> &Path {
        &self.profile
    }
}

impl Drop for OwnChrome {
    fn drop(&mut self) {
        let pid = self.child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .output();
        let _ = self.child.wait();
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profile).is_ok() {
                break;
            }
            sleep(Duration::from_millis(250));
        }
    }
}

pub(crate) fn find_chrome(args: &[String]) -> Result<PathBuf, String> {
    if let Some(p) = flag(args, "--chrome") {
        return Ok(p.into());
    }
    let tail = r"Google\Chrome\Application\chrome.exe";
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join(tail))
        .find(|p| p.exists())
        .ok_or_else(|| "Chrome not found; pass --chrome PATH".to_string())
}

/// A new Chrome at `url`, on a temporary profile of its own.
pub(crate) fn own_chrome(chrome: &Path, url: &str) -> Result<OwnChrome, String> {
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    let profile = std::env::temp_dir().join(format!("cay-bench-{}-{now:x}", std::process::id()));
    std::fs::create_dir(&profile).map_err(|e| format!("temp profile: {e}"))?;
    let child = Command::new(chrome)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
        ])
        .arg("--window-size=1000,760")
        .arg(url)
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("starting Chrome: {e}"))?;
    Ok(OwnChrome { child, profile })
}

pub(crate) fn serve(page: String) -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                page.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(page.as_bytes());
        }
    });
    Ok(port)
}

fn local(args: &[String]) -> Result<Report, String> {
    let reads = number(args, "--reads", 30)?;
    let sends = number(args, "--sends", 3)?;
    let rows = number(args, "--rows", 300)?;
    let chrome = find_chrome(args)?;
    let nonce = format!(
        "{:x}{:x}",
        std::process::id(),
        Instant::now().elapsed().subsec_nanos()
            ^ std::time::UNIX_EPOCH
                .elapsed()
                .map_or(0, |d| d.subsec_nanos())
    );
    let filler: String = (0..rows)
        .map(|i| format!("<p>Fixture line {i}</p>"))
        .collect();
    let page = FIXTURE
        .replace("NONCE", &nonce)
        .replace("<!--ROWS-->", &filler);
    let port = serve(page)?;
    let own = own_chrome(&chrome, &format!("http://127.0.0.1:{port}/"))?;
    let pid = own.pid();

    let windows = WinWindows::new().map_err(|e| format!("{e:?}"))?;
    let window = wait_for_window(&windows, pid, &nonce)?;
    let a11y = WinA11y::new();
    let timing = time_reads(&a11y, window, reads)?;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "S28 local: temporary profile, 127.0.0.1, {rows} rows, no flags"
    );
    out.push_str(&timing.line());
    let all = a11y
        .tree(window, READ_DEPTH, READ_BUDGET)
        .map_err(|e| format!("{e:?}"))?;
    let exposed = all.iter().any(|e| e.name == "Fixture Asha");
    let _ = writeln!(
        out,
        "Chrome exposes its page's tree without a flag: {exposed}"
    );
    a11y.release();
    let mut pass = timing.pass() && exposed;

    if sends > 0 {
        match focus_ours(&windows, window, &WinInput::new()) {
            Ok(()) => {
                let (report, ok) = local_sends(window, &nonce, sends)?;
                out.push_str(&report);
                pass &= ok;
            }
            Err(why) => {
                let _ = writeln!(out, "sends: skipped, nothing sent: {why}");
                pass = false;
            }
        }
    }
    drop(own);
    Ok(Report { report: out, pass })
}

fn wait_for_window(windows: &WinWindows, pid: u32, nonce: &str) -> Result<WindowId, String> {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        for w in top_windows_of(pid) {
            if windows.title(w).is_ok_and(|t| t.contains(nonce)) {
                return Ok(w);
            }
        }
        sleep(Duration::from_millis(50));
    }
    Err("the fixture's window never appeared".into())
}

/// The window this run made is in front, verified, with the person not typing. Waits for quiet first,
/// since taking focus while someone types would take their keys.
pub(crate) fn focus_ours(
    windows: &WinWindows,
    window: WindowId,
    input: &WinInput,
) -> Result<(), String> {
    let until = Instant::now() + IDLE_WAIT;
    while input.last_input_age() < TYPING_QUIET {
        if Instant::now() >= until {
            return Err("someone is using this machine".into());
        }
        sleep(Duration::from_millis(100));
    }
    if windows.foreground() != Some(window) {
        let _ = windows.bring_forward(window);
        sleep(Duration::from_millis(300));
    }
    if windows.foreground() == Some(window) {
        Ok(())
    } else {
        Err("Windows would not give the fixture's window the focus".into())
    }
}

fn local_sends(window: WindowId, nonce: &str, sends: usize) -> Result<(String, bool), String> {
    let mut out = String::new();
    let mut pass = true;
    let mut times = Vec::new();
    let mut sent_texts = Vec::new();
    for i in 0..sends {
        let words = format!("message Fixture Asha cay s28 {nonce} number {i}");
        let (plan, text) = send_plan(&words, 2, 3, 4)?;
        let t = Instant::now();
        let r = run_send(&plan, window, |card| {
            if card.title.0.ends_with("→ Fixture Asha") {
                CardAnswer::Confirmed
            } else {
                CardAnswer::Declined
            }
        })?;
        times.push(t.elapsed());
        let done =
            r.state == Some(TaskState::Done) && r.verified.first().is_some_and(|v| v == "Yes");
        pass &= done;
        let _ = writeln!(
            out,
            "send {i}: {} ms, card {:?}, verified {:?}, failed {:?}",
            t.elapsed().as_millis(),
            r.titles,
            r.verified,
            r.failed
        );
        sent_texts.push(text);
    }

    // Read back by a separate reader: each message exactly once, and the box empty.
    let a11y = WinA11y::new();
    let raw = a11y
        .tree(window, READ_DEPTH, READ_BUDGET)
        .map_err(|e| format!("{e:?}"))?;
    let once = sent_texts.iter().all(|t| {
        raw.iter()
            .filter(|e| e.role != "textbox" && e.name == *t)
            .count()
            == 1
    });
    let empty = read_chat(&raw, None).is_some_and(|c| c.compose_text.trim().is_empty());
    let _ = writeln!(
        out,
        "read-back: each message once {once}, box empty {empty}"
    );
    pass &= once && empty;

    // The send must refuse a chat other than the one named, by reading the screen, with no card.
    press(&a11y, &raw, "Fixture Ravi")?;
    sleep(Duration::from_millis(300));
    let words = format!("message Fixture Asha wrong chat {nonce}");
    let (plan, text) = send_plan(&words, 2, 3, 4)?;
    let r = run_send(&plan, window, |_| CardAnswer::Confirmed)?;
    let raw = a11y
        .tree(window, READ_DEPTH, READ_BUDGET)
        .map_err(|e| format!("{e:?}"))?;
    let refused = r.titles.is_empty() && !raw.iter().any(|e| e.name.contains(&text));
    let _ = writeln!(
        out,
        "wrong chat open: refused with no card and nothing sent: {refused}"
    );
    pass &= refused;
    a11y.release();
    if !times.is_empty() {
        let total: Duration = times.iter().sum();
        let _ = writeln!(
            out,
            "sends: mean {} ms from start to verified",
            (total / times.len() as u32).as_millis()
        );
    }
    Ok((out, pass))
}

fn press(a11y: &dyn A11y, raw: &[Element], name: &str) -> Result<(), String> {
    let e = raw
        .iter()
        .find(|e| e.role == "button" && e.name == name)
        .ok_or_else(|| format!("no button {name}"))?;
    a11y.invoke(e).map_err(|e| format!("{e:?}"))
}

// ---- the real-site run: a person at the keyboard -----------------------------------------------------

fn site(args: &[String]) -> Result<Report, String> {
    let label = flag(args, "--label").ok_or("--label names the site in the report")?;
    let reads = number(args, "--reads", 20)?;
    let windows = WinWindows::new().map_err(|e| format!("{e:?}"))?;
    println!("Click the {label} window now. Reading it in 5 seconds.");
    sleep(Duration::from_secs(5));
    let window = windows.foreground().ok_or("no window in front")?;
    let a11y = WinA11y::new();
    let timing = time_reads(&a11y, window, reads)?;
    let mut out = format!("S28 {label}\n");
    out.push_str(&timing.line());
    let raw = a11y
        .tree(window, READ_DEPTH, READ_BUDGET)
        .map_err(|e| format!("{e:?}"))?;
    let read = ScreenRead::from_uia(
        window,
        cay_core::perception::PageText::new(windows.title(window).unwrap_or_default()),
        raw,
    );
    let _ = writeln!(out, "list: {} elements", read.list.len());
    let chat = read_chat(&read.raw, flag(args, "--to"));
    let _ = writeln!(
        out,
        "chat found: {}, names the recipient: {}",
        chat.is_some(),
        chat.as_ref().is_some_and(|c| c.matched)
    );
    a11y.release();
    let mut pass = timing.pass();

    if let (Some(to), Some(text)) = (flag(args, "--to"), flag(args, "--text")) {
        let words = format!("message {to} {text}");
        let to_words = to.split_whitespace().count();
        let (plan, _) = send_plan(&words, 2, 1 + to_words as u16, 2 + to_words as u16)?;
        let r = run_send(&plan, window, |card| ask_at_console(card, &windows, window))?;
        let _ = writeln!(
            out,
            "send: card {:?}, verified {:?}, failed {:?}, changed {:?}",
            r.titles, r.verified, r.failed, r.changed
        );
        pass &= r.verified.first().is_some_and(|v| v == "Yes");
    }
    Ok(Report { report: out, pass })
}

/// Sends only on the exact words, then only with the chat's window back in front.
fn ask_at_console(card: &Card, windows: &WinWindows, window: WindowId) -> CardAnswer {
    let body = match &card.body {
        CardBody::FullText(t) => t.0.as_str(),
        _ => "",
    };
    println!(
        "\n{}\n{body}\nType \"send it\" to send, anything else to cancel:",
        card.title.0
    );
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() || line.trim() != "send it" {
        return CardAnswer::Declined;
    }
    let _ = windows.bring_forward(window);
    println!("Click the chat window within 15 seconds if it is not in front.");
    let until = Instant::now() + Duration::from_secs(15);
    while windows.foreground() != Some(window) {
        if Instant::now() >= until {
            println!("It did not come to the front, so nothing was sent.");
            return CardAnswer::Declined;
        }
        sleep(Duration::from_millis(100));
    }
    CardAnswer::Confirmed
}

// ---- one send through the real executor and scheduler -----------------------------------------------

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

/// `words` as a typed command, with the recipient at words `from..=to` and the text after `text_from`.
fn send_plan(words: &str, from: u16, to: u16, text_from: u16) -> Result<(Plan, String), String> {
    let list: Vec<&str> = words.split_whitespace().collect();
    let transcript = Transcript {
        words: list
            .iter()
            .map(|w| Word {
                w: (*w).to_owned(),
                t0: None,
                t1: None,
            })
            .collect(),
        script_share: 1.0,
        utt_id: 1,
    };
    let said = |a: u16, b: u16| {
        let span = transcript.span(a, b)?;
        let text = list[usize::from(a) - 1..usize::from(b)].join(" ");
        Arg::new(ArgValue::Text(text), ArgProvenance::Transcript(span))
    };
    let last = list.len() as u16;
    let chat = said(from, to).ok_or("no recipient words")?;
    let text = said(text_from, last).ok_or("no message words")?;
    let shown = list[usize::from(text_from) - 1..].join(" ");
    let args = Args(
        [("chat".into(), chat), ("text".into(), text)]
            .into_iter()
            .collect(),
    );
    let plan = Plan {
        source: PlanSource::L0,
        lines: vec![PlanLine {
            skill: SkillId("screen.send".into()),
            args,
            refs: Vec::new(),
        }],
        transcript,
        list_version: None,
        wants_draft: false,
    };
    Ok((plan, shown))
}

/// Everything the run uses for real; what a send never touches stays a fake.
fn real_platform() -> Result<Platform, String> {
    let (mut p, _fakes) = cay_platform::fakes::platform();
    p.a11y = Box::new(WinA11y::new());
    p.input = Box::new(WinInput::new());
    p.windows = Box::new(WinWindows::new().map_err(|e| format!("{e:?}"))?);
    p.clipboard = Box::new(WinClipboard::new());
    p.crypto = Box::new(WinCrypto);
    Ok(p)
}

#[derive(Debug, Default)]
pub(crate) struct Ran {
    pub state: Option<TaskState>,
    pub titles: Vec<String>,
    pub verified: Vec<String>,
    pub failed: Vec<String>,
    changed: Vec<String>,
    /// What a planned goal did, and what it said at its end.
    pub did: Vec<String>,
    pub told: Vec<String>,
}

/// The worker on this thread, the real scheduler by the clock on another: the coordinator's job, as
/// small as a single task lets it be. `answer` runs for each card shown.
fn run_send(
    plan: &Plan,
    window: WindowId,
    answer: impl FnMut(&Card) -> CardAnswer + Send,
) -> Result<Ran, String> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
    let load = || {
        ManifestSet::load_dir(dir.as_ref())
            .and_then(|set| set.with(send_manifest()))
            .map_err(|e| format!("{e:?}"))
    };
    let notes = parse_notes(SHIPPED_NOTES)?;
    let screens = Screens::new(notes, None);
    let skills: Vec<Arc<dyn Skill>> = vec![Arc::new(ScreenSend::new(screens.clone()))];
    let reg =
        SkillRegistry::new(skills, load()?).map_err(|id| format!("no manifest for {id:?}"))?;
    run_plan(plan, window, &reg, answer)
}

/// One plan on real windows, with the skills of `reg`.
pub(crate) fn run_plan(
    plan: &Plan,
    window: WindowId,
    reg: &SkillRegistry,
    answer: impl FnMut(&Card) -> CardAnswer + Send,
) -> Result<Ran, String> {
    run_with(
        plan,
        window,
        reg,
        TaskKind::Plain,
        None,
        answer,
        |exec, run| {
            let mut prov = TaskProvenance::new(plan, reg.manifests());
            exec.run_task(run, &mut prov);
        },
    )
}

/// The same, with `body` as what the worker does, and `shell` to open pages with.
pub(crate) fn run_with(
    plan: &Plan,
    window: WindowId,
    reg: &SkillRegistry,
    kind: TaskKind,
    shell: Option<Box<dyn Shell>>,
    answer: impl FnMut(&Card) -> CardAnswer + Send,
    body: impl FnOnce(&Executor, &TaskRun),
) -> Result<Ran, String> {
    let mut platform = real_platform()?;
    if let Some(shell) = shell {
        platform.shell = shell;
    }
    let (to_coord, events) = channel();
    let (commands, from_coord) = channel();
    let preview = std::sync::atomic::AtomicBool::new(false);
    let exec = Executor {
        reg,
        platform: &platform,
        memory: &NoMemory,
        ext: None,
        to_coord,
        from_coord,
        waited: Default::default(),
        added: Default::default(),
        preview: &preview,
    };
    let run = TaskRun {
        id: TASK,
        plan,
        profile: None,
        target: Some(window),
        cancel: CancelToken::new(),
        start: 0,
    };
    let cancel = run.cancel.clone();
    let ran = thread::scope(|s| {
        let input = &*platform.input;
        let coord = s.spawn(move || coordinate(events, commands, kind, answer, input, cancel));
        body(&exec, &run);
        drop(exec);
        coord.join()
    });
    platform.a11y.release();
    ran.map_err(|_| "the coordinator stopped".to_string())
}

fn coordinate(
    events: std::sync::mpsc::Receiver<TaskEvent>,
    commands: std::sync::mpsc::Sender<WorkerCmd>,
    kind: TaskKind,
    mut answer: impl FnMut(&Card) -> CardAnswer,
    input: &dyn Input,
    cancel: CancelToken,
) -> Ran {
    let mut sched = Scheduler::new();
    let mut ran = Ran::default();
    let mut wake: Option<Instant> = None;
    let started = Instant::now();
    let spec = TaskSpec {
        origin: Origin::Command,
        kind,
        after: None,
    };
    let limit = match kind {
        TaskKind::Plain => SEND_TIMEOUT,
        TaskKind::Loop => LOOP_TIME_LIMIT,
    };
    let step = |sched: &mut Scheduler, cmd: SchedCmd, ran: &mut Ran, wake: &mut Option<Instant>| {
        // The person's own input holds every step that needs the keyboard (the typing rule).
        let now = Instant::now();
        let mut out = Vec::new();
        if input.last_input_age() < TYPING_QUIET {
            let _ = sched.handle(SchedCmd::UserInput { island: false }, now, &mut out);
        }
        let _ = sched.handle(cmd, now, &mut out);
        *wake = None;
        for ev in out {
            match ev {
                SchedEvent::Granted {
                    locks, reverify, ..
                } => {
                    let _ = commands.send(WorkerCmd::Granted { locks, reverify });
                }
                SchedEvent::Revoked { locks, .. } => {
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
    step(
        &mut sched,
        SchedCmd::Submit { task: TASK, spec },
        &mut ran,
        &mut wake,
    );
    loop {
        if started.elapsed() > limit {
            cancel.cancel();
            step(&mut sched, SchedCmd::StopAll, &mut ran, &mut wake);
        }
        let wait = wake.map_or(Duration::from_millis(500), |t| {
            t.saturating_duration_since(Instant::now())
        });
        match events.recv_timeout(wait) {
            Ok(TaskEvent::Sched(cmd)) => step(&mut sched, cmd, &mut ran, &mut wake),
            Ok(TaskEvent::Card(c)) => {
                if matches!(c.accepts, Reply::Words(_)) {
                    ran.failed.push(c.title.0.clone());
                }
                ran.titles.push(c.title.0.clone());
                let a = answer(&c);
                let _ = commands.send(WorkerCmd::Card {
                    shown: c.armed_at,
                    answer: a,
                });
            }
            Ok(TaskEvent::Failed { why, .. }) => ran.failed.push(why.0),
            Ok(TaskEvent::Changed { why, .. }) => ran.changed.push(why.0),
            Ok(TaskEvent::Asked { why, .. }) => ran.failed.push(why.0),
            Ok(TaskEvent::Verified { verified, .. }) => {
                ran.verified.push(short_verified(&format!("{verified:?}")));
            }
            Ok(TaskEvent::Doing { title, .. }) => ran.did.push(title.0),
            Ok(TaskEvent::Told { line, .. }) => ran.told.push(line.0),
            Ok(TaskEvent::Commands { commands, .. }) => {
                ran.told.extend(commands.into_iter().map(|c| c.0));
            }
            Ok(
                TaskEvent::Undo { .. }
                | TaskEvent::Would { .. }
                | TaskEvent::Timed { .. }
                | TaskEvent::NotMine(_)
                | TaskEvent::Withdrawn(_)
                | TaskEvent::Went { .. },
            ) => {}
            Err(RecvTimeoutError::Timeout) => {
                step(&mut sched, SchedCmd::Tick, &mut ran, &mut wake);
            }
            Err(RecvTimeoutError::Disconnected) => return ran,
        }
    }
}

fn short_verified(s: &str) -> String {
    s.split('(').next().unwrap_or(s).to_owned()
}
