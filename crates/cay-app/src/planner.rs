//! The models that can plan for `cay_core::planner`: a company's, on the user's own key; any server that
//! speaks the same chat format; or a command-line program the user is signed in to. Off unless the user
//! picks one, and then the goal and what the window shows go there (docs/architecture.md, "Planner").
//! What is asked and answered is never written to a file, except the answers in the debug log, which is off
//! unless the user turns it on.

use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant};

use cay_core::planner::{Ask, Mind};
use cay_platform::{Platform, Secret, wipe};
use cay_skill_api::skill::CancelToken;
use cay_skill_api::text::UserText;
use serde_json::{Value, json};
use ureq::Agent;
use ureq::http::HeaderValue;

use crate::keys::{self, Provider};
use crate::strings::{self, s};

const CONNECT: Duration = Duration::from_secs(5); // (est.)
/// One question, with the answer.
const LIMIT: Duration = Duration::from_secs(60); // (est.)
/// How long one started ahead waits for a question.
const KEPT: Duration = Duration::from_secs(60); // (est.)
/// Before the one other try, when a server is busy.
const RETRY: Duration = Duration::from_secs(1); // (est.)
const MAX_REPLY: u64 = 1024 * 1024;
/// On top of the answer, for a model that thinks before it writes.
const THINKING: u32 = 4000; // (est.)
const CLAUDE_SMALL: &str = "claude-haiku-5-5";

/// Who plans, as the settings file and `--planner` write it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// `anthropic:<model>`, and the same for the other companies Cay keeps a key for.
    Company(Provider, String),
    /// `http://127.0.0.1:1234/v1#<model>`: any server with the chat completions format, with no key.
    Server { base: String, model: String },
    /// `cli:<model>`, or `cli:<model>@<folder>` for a sign-in kept in a folder of its own. Only a build
    /// with the `cli-planner` feature reads it.
    Program {
        model: String,
        folder: Option<PathBuf>,
    },
}

impl Choice {
    /// What a company plans with unless the user names another model: its small one, which does a step for
    /// a fraction of a cent.
    pub fn usual(provider: Provider) -> Choice {
        let model = match provider {
            Provider::OpenAi => "gpt-6-luna",
            Provider::Anthropic => CLAUDE_SMALL,
            Provider::Gemini => "gemini-3.5-flash-lite",
            Provider::OpenRouter => "openai/gpt-6-luna",
        };
        Choice::Company(provider, model.into())
    }

    pub fn read(text: &str) -> Option<Choice> {
        let text = text.trim();
        if let Some((base, model)) = text.split_once('#') {
            let here = ["http://127.0.0.1:", "http://localhost:", "https://"];
            let fine = here.iter().any(|h| base.starts_with(h)) && !base.contains('@');
            return (fine && !model.is_empty()).then(|| Choice::Server {
                base: base.trim_end_matches('/').to_owned(),
                model: model.to_owned(),
            });
        }
        let (who, model) = text.split_once(':')?;
        if who == "cli" && cfg!(feature = "cli-planner") {
            let (model, folder) = match model.split_once('@') {
                Some((m, f)) => (m, Some(PathBuf::from(f)).filter(|f| f.is_absolute())?),
                None => {
                    return named(model).then(|| Choice::Program {
                        model: model.to_owned(),
                        folder: None,
                    });
                }
            };
            return named(model).then(|| Choice::Program {
                model: model.to_owned(),
                folder: Some(folder),
            });
        }
        let mut all = Provider::ALL.into_iter();
        let provider = all.find(|p| p.name().eq_ignore_ascii_case(who))?;
        named(model).then(|| Choice::Company(provider, model.to_owned()))
    }
}

/// As [`Choice::read`] reads it.
impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Choice::Company(p, model) => write!(f, "{}:{model}", p.name().to_ascii_lowercase()),
            Choice::Server { base, model } => write!(f, "{base}#{model}"),
            Choice::Program { model, folder } => {
                write!(f, "cli:{model}")?;
                folder
                    .as_ref()
                    .map_or(Ok(()), |d| write!(f, "@{}", d.display()))
            }
        }
    }
}

/// Whether it can be a model's name, which goes on a command line and in a request.
fn named(model: &str) -> bool {
    let fine = |c: char| c.is_ascii_alphanumeric() || "-._/:".contains(c);
    model.starts_with(|c: char| c.is_ascii_alphanumeric()) && model.chars().all(fine)
}

/// The planner in use, with the choice it was made from.
pub struct Picked {
    pub choice: Choice,
    pub minds: Arc<Minds>,
}

impl Picked {
    pub fn new(choice: Choice, platform: &Arc<Platform>) -> Picked {
        Picked {
            minds: Arc::new(Minds::new(&choice, platform)),
            choice,
        }
    }
}

/// Who plans, and who checks that a goal is met.
pub struct Minds {
    pub planner: Box<dyn Mind>,
    pub checker: Box<dyn Mind>,
    pub trouble: Trouble,
}

/// Why the last question had no answer, by the string of its status line; `None` once one has.
#[derive(Clone, Default)]
pub struct Trouble(Arc<Mutex<Option<&'static str>>>);

impl Trouble {
    pub fn get(&self) -> Option<&'static str> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self, key: Option<&'static str>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = key;
    }

    /// `program`: a command-line program, with a sign-in of its own in place of a key.
    fn after(&self, got: &Result<String, Refused>, program: bool) {
        self.set(match got {
            Ok(_) | Err(Refused::Declined) => None,
            Err(Refused::NoKey) if program => Some(strings::STATUS_PLANNER_MISSING),
            Err(Refused::Key) if program => Some(strings::STATUS_PLANNER_SIGNED_OUT),
            Err(Refused::NoKey | Refused::Key) => Some(strings::STATUS_PLANNER_KEY),
            Err(Refused::Credit | Refused::Busy) => Some(strings::STATUS_PLANNER_LIMIT),
            Err(Refused::Model) => Some(strings::STATUS_PLANNER_MISSING),
            Err(Refused::Unreachable | Refused::Effort) => {
                Some(strings::STATUS_PLANNER_UNREACHABLE)
            }
        });
    }
}

impl Minds {
    pub fn new(choice: &Choice, platform: &Arc<Platform>) -> Minds {
        let trouble = Trouble::default();
        let agent = agent();
        let chat = |provider, base: &str, model: &str| Chat {
            trouble: trouble.clone(),
            ..Chat::new(agent.clone(), provider, base, model, platform)
        };
        let mind = |c: &Choice| -> Box<dyn Mind> {
            match c {
                Choice::Company(provider, model) => {
                    Box::new(chat(Some(*provider), base(*provider), model))
                }
                Choice::Server { base, model } => Box::new(chat(None, base, model)),
                Choice::Program { model, folder } => Box::new(Program {
                    exe: program(),
                    model: model.clone(),
                    folder: folder.clone(),
                    spares: Arc::default(),
                    trouble: trouble.clone(),
                }),
            }
        };
        // A yes or no about one screen: the small model of the same maker does it sooner. Through the
        // command-line program it does not: about 1.5 s against 0.8 s, so the planner's own does it.
        let quick = match choice {
            Choice::Company(Provider::Anthropic, _) => {
                Choice::Company(Provider::Anthropic, CLAUDE_SMALL.into())
            }
            same => same.clone(),
        };
        Minds {
            planner: mind(choice),
            checker: mind(&quick),
            trouble,
        }
    }
}

fn base(provider: Provider) -> &'static str {
    match provider {
        Provider::OpenAi => "https://api.openai.com/v1",
        Provider::Anthropic => "https://api.anthropic.com/v1",
        Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
        Provider::OpenRouter => "https://openrouter.ai/api/v1",
    }
}

/// Why there is no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refused {
    NoKey,
    Key,
    Credit,
    Busy,
    Model,
    Unreachable,
    Declined,
    /// It doesn't know the effort setting.
    Effort,
}

/// A model over HTTP.
#[derive(Clone)]
struct Chat {
    /// The planner and the checker have one between them, so they use the same connection.
    agent: Agent,
    /// Whose key goes along; `None` for a server with none.
    provider: Option<Provider>,
    base: String,
    model: String,
    platform: Arc<Platform>,
    /// The model turned the effort setting down, as older ones do.
    plain: Arc<AtomicBool>,
    trouble: Trouble,
}

/// No proxy from the environment and no redirect, so the key and the screen go to one host.
fn agent() -> Agent {
    let config = Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(None)
        .user_agent("cay")
        .timeout_connect(Some(CONNECT))
        .timeout_global(Some(LIMIT))
        .max_idle_age(KEPT);
    #[cfg(windows)]
    let config = config.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    config.build().into()
}

impl Chat {
    fn new(
        agent: Agent,
        provider: Option<Provider>,
        base: &str,
        model: &str,
        platform: &Arc<Platform>,
    ) -> Chat {
        Chat {
            agent,
            provider,
            base: base.to_owned(),
            model: model.to_owned(),
            platform: platform.clone(),
            plain: Arc::default(),
            trouble: Trouble::default(),
        }
    }

    fn body(&self, ask: &Ask) -> Value {
        let limit = ask.max_tokens + THINKING;
        if self.provider == Some(Provider::Anthropic) {
            let mut body = json!({
                "model": self.model,
                "max_tokens": limit,
                "system": ask.system,
                "messages": [{ "role": "user", "content": ask.user }],
            });
            // The models before this setting refuse it.
            if !self.model.contains("haiku-4") && !self.model.contains("sonnet-4-5") {
                body["output_config"] = json!({ "effort": "low" });
            }
            return body;
        }
        // OpenAI's newer models take only the first name, and other servers only the second.
        let name = match self.provider {
            Some(Provider::OpenAi) => "max_completion_tokens",
            _ => "max_tokens",
        };
        let mut body = json!({
            "model": self.model,
            name: limit,
            "messages": [
                { "role": "system", "content": ask.system },
                { "role": "user", "content": ask.user },
            ],
        });
        // A step is a small question. A server of the user's own may not know the setting.
        if self.provider.is_some() && !self.plain.load(Ordering::Relaxed) {
            body["reasoning_effort"] = json!("low");
        }
        body
    }

    fn send(&self, body: &[u8]) -> Result<String, Refused> {
        let anthropic = self.provider == Some(Provider::Anthropic);
        let path = if anthropic {
            "messages"
        } else {
            "chat/completions"
        };
        let mut post = self
            .agent
            .post(format!("{}/{path}", self.base))
            .header("Content-Type", "application/json");
        if let Some(provider) = self.provider {
            let key = keys::get(&*self.platform.secrets, provider).ok_or(Refused::NoKey)?;
            let (name, before) = if anthropic {
                ("x-api-key", "")
            } else {
                ("Authorization", "Bearer ")
            };
            post = post.header(name, secret_header(before, key).ok_or(Refused::Key)?);
        }
        if anthropic {
            post = post.header("anthropic-version", "2026-10-21");
        }
        let mut answer = post.send(body).map_err(|_| Refused::Unreachable)?;
        let status = answer.status().as_u16();
        let body = answer
            .body_mut()
            .with_config()
            .limit(MAX_REPLY)
            .read_to_vec()
            .map_err(|_| Refused::Unreachable)?;
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status == 200 {
            answered(&body)
        } else {
            Err(refused(status, &body))
        }
    }

    /// Asks a second time where that may help, unless nobody waits for it any more.
    fn answer(&self, mut body: Value, gone: &CancelToken) -> Result<String, Refused> {
        let mut got = self.send(body.to_string().as_bytes());
        if got == Err(Refused::Effort) {
            self.plain.store(true, Ordering::Relaxed);
            if let Some(all) = body.as_object_mut() {
                all.remove("reasoning_effort");
            }
            got = self.send(body.to_string().as_bytes());
        }
        // Asking does nothing but answer, so asking twice is safe.
        if matches!(got, Err(Refused::Busy | Refused::Unreachable)) && !gone.is_cancelled() {
            sleep(RETRY);
            if !gone.is_cancelled() {
                got = self.send(body.to_string().as_bytes());
            }
        }
        got
    }

    fn say(&self, why: Refused) -> UserText {
        let who = match self.provider {
            Some(p) => p.name().to_owned(),
            None => s(strings::PLANNER_COMPANY_SERVER, &[]),
        };
        said(why, &who, &self.model)
    }
}

impl Mind for Chat {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        // A request can't be cut short, so it has its own thread, and one that was stopped is left to end by
        // itself, within `LIMIT`.
        let (chat, body, gone) = (self.clone(), self.body(ask), CancelToken::new());
        let (done, answer) = channel();
        let left = gone.clone();
        spawn(move || {
            let _ = done.send(chat.answer(body, &left));
        });
        let got = loop {
            match answer.recv_timeout(Duration::from_millis(20)) {
                Ok(got) => break got,
                Err(RecvTimeoutError::Timeout) if !cancel.is_cancelled() => {}
                Err(_) => {
                    gone.cancel();
                    break Err(Refused::Unreachable);
                }
            }
        };
        if !cancel.is_cancelled() {
            self.trouble.after(&got, false);
        }
        got.map_err(|why| self.say(why))
    }

    /// Opens the connection, which takes longer than a short answer. Nothing goes along, not even the key.
    fn ready(&self, _: &str) {
        if self.provider.is_none() {
            return;
        }
        let (agent, base) = (self.agent.clone(), self.base.clone());
        spawn(move || {
            if let Ok(mut answer) = agent.get(format!("{base}/models")).call() {
                // Read to its end, or the connection can't be used again.
                let _ = answer
                    .body_mut()
                    .with_config()
                    .limit(MAX_REPLY)
                    .read_to_vec();
            }
        });
    }
}

fn secret_header(before: &str, mut key: Secret) -> Option<HeaderValue> {
    let mut line = [before.as_bytes(), &key.0[..]].concat();
    wipe(&mut key.0);
    let value = HeaderValue::from_bytes(&line).ok();
    wipe(&mut line);
    let mut value = value?;
    // Keeps it out of `Debug`.
    value.set_sensitive(true);
    Some(value)
}

/// The text of an answer in either format.
fn answered(body: &Value) -> Result<String, Refused> {
    if body["stop_reason"] == "refusal" || body["choices"][0]["message"]["refusal"].is_string() {
        return Err(Refused::Declined);
    }
    let text = match body["content"].as_array() {
        Some(blocks) => blocks.iter().filter_map(|b| b["text"].as_str()).collect(),
        None => body["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    };
    let cut =
        body["stop_reason"] == "max_tokens" || body["choices"][0]["finish_reason"] == "length";
    Ok(if cut { cut_off(&text) } else { text })
}

/// An answer that hit its limit, so that its last command can't pass for a whole one: "click 1" may be the
/// start of "click 12".
fn cut_off(text: &str) -> String {
    format!("{text}…")
}

fn refused(status: u16, body: &Value) -> Refused {
    let error = &body["error"];
    let no_credit = error["code"] == "insufficient_quota"
        || error["message"]
            .as_str()
            .is_some_and(|m| m.contains("credit balance"));
    match status {
        _ if no_credit => Refused::Credit,
        400 if error["param"] == "reasoning_effort"
            || error["message"]
                .as_str()
                .is_some_and(|m| m.contains("reasoning_effort")) =>
        {
            Refused::Effort
        }
        402 => Refused::Credit,
        401 | 403 => Refused::Key,
        404 => Refused::Model,
        429 | 529 | 503 => Refused::Busy,
        _ => Refused::Unreachable,
    }
}

fn said(why: Refused, who: &str, model: &str) -> UserText {
    let key = match why {
        Refused::NoKey => return UserText(s(strings::PLANNER_NO_KEY, &[("company", who)])),
        Refused::Model => {
            let names = [("who", who), ("model", model)];
            return UserText(s(strings::PLANNER_MODEL, &names));
        }
        Refused::Declined => return UserText(s(strings::PLANNER_DECLINED, &[])),
        Refused::Key => strings::PLANNER_KEY,
        Refused::Credit => strings::PLANNER_CREDIT,
        Refused::Busy => strings::PLANNER_BUSY,
        Refused::Unreachable | Refused::Effort => strings::PLANNER_UNREACHABLE,
    };
    UserText(s(key, &[("who", who)]))
}

/// The command-line program the user is signed in to, a new one for each question, with no tools, no
/// settings and no saved session, so all it can do is answer.
struct Program {
    exe: Option<PathBuf>,
    model: String,
    folder: Option<PathBuf>,
    /// Started ahead of the questions that come next.
    spares: Arc<Mutex<Vec<Session>>>,
    trouble: Trouble,
}

/// The program itself, not the script beside it: a script can't take a line break in an argument.
fn program() -> Option<PathBuf> {
    let npm = "npm/node_modules/@anthropic-ai/claude-code/bin/claude.exe";
    let at = |var: &str, rest: &str| Some(Path::new(&std::env::var_os(var)?).join(rest));
    [
        at("USERPROFILE", ".local/bin/claude.exe"),
        at("APPDATA", npm),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())
}

impl Program {
    fn command(&self, exe: &Path, system: &str) -> Command {
        let mut c = Command::new(exe);
        c.args(["-p", "--model", &self.model, "--effort", "low"])
            .args(["--tools", "", "--strict-mcp-config"])
            .args(["--setting-sources", "", "--disable-slash-commands"])
            .args(["--no-session-persistence", "--verbose"])
            .arg("--include-partial-messages")
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args(["--system-prompt", system])
            // The sign-in is what the user picked, not a key some other program left here.
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            // Nor may one send what the screen shows to another host.
            .env_remove("ANTHROPIC_BASE_URL")
            // It tells the model the folder it runs in, and that is nobody's business.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // It tells the model the folder it runs in, so it runs in one that says nothing: the drive's root.
        if let Some(root) = exe.ancestors().last().filter(|r| r.has_root()) {
            c.current_dir(root);
        }
        if let Some(folder) = &self.folder {
            c.env("CLAUDE_CONFIG_DIR", folder);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    }

    fn start(&self, system: &str) -> Result<Session, Refused> {
        let exe = self.exe.as_deref().ok_or(Refused::NoKey)?;
        let mut child = self
            .command(exe, system)
            .spawn()
            .map_err(|_| Refused::NoKey)?;
        let stdin = child.stdin.take();
        let (said, lines) = channel();
        if let Some(out) = child.stdout.take() {
            spawn(move || {
                let mut out = BufReader::new(out.take(MAX_REPLY));
                let mut line = Vec::new();
                while matches!(out.read_until(b'\n', &mut line), Ok(1..)) {
                    let event = serde_json::from_slice::<Value>(&line).ok();
                    line.clear();
                    let told = event.and_then(Told::of);
                    if told.is_some_and(|t| said.send(t).is_err()) {
                        break;
                    }
                }
            });
        }
        Ok(Session {
            system: system.to_owned(),
            since: Instant::now(),
            child,
            stdin,
            lines,
        })
    }

    fn spares(&self) -> MutexGuard<'_, Vec<Session>> {
        self.spares.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spare(&self, system: &str) -> Option<Session> {
        let mut spares = self.spares();
        let i = spares.iter().position(|s| s.system == system)?;
        Some(spares.remove(i))
    }

    fn run(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, Refused> {
        let spare = self.spare(ask.system);
        if ask.again {
            // Now and not after the answer, so it has started by the next question.
            self.ready(ask.system);
        }
        // One that waited may have ended by itself; then a new one is asked.
        if let Some(Ok(answer)) = spare.map(|s| s.ask(ask, cancel)) {
            return read(&answer);
        }
        if cancel.is_cancelled() {
            return Err(Refused::Unreachable);
        }
        read(&self.start(ask.system)?.ask(ask, cancel)?)
    }
}

/// What the program says while it answers.
enum Told {
    /// Some more of the answer.
    More(String),
    /// The model has written all of it. The program's own last event comes some time later.
    Written,
    /// That last event.
    Last(Value),
}

impl Told {
    fn of(mut event: Value) -> Option<Told> {
        if event["type"] == "result" {
            return Some(Told::Last(event));
        }
        let part = &mut event["event"];
        if part["delta"]["stop_reason"] == "end_turn" {
            return Some(Told::Written);
        }
        match part["delta"]["text"].take() {
            Value::String(more) => Some(Told::More(more)),
            _ => None,
        }
    }
}

/// The program, started and waiting for its one question. Starting takes it longer than answering.
struct Session {
    system: String,
    since: Instant,
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Told>,
}

impl Session {
    /// One that takes too long, or whose task was stopped, is ended.
    fn ask(mut self, ask: &Ask, cancel: &CancelToken) -> Result<Value, Refused> {
        let message = json!({"role": "user", "content": ask.user});
        let question = format!("{}\n", json!({"type": "user", "message": message}));
        let mut stdin = self.stdin.take().ok_or(Refused::Unreachable)?;
        // On its own thread, so a full pipe can't hold up a stop. It stays open until the answer.
        let (done, open) = channel::<()>();
        spawn(move || {
            let _ = stdin.write_all(question.as_bytes());
            let _ = stdin.flush();
            let _ = open.recv();
        });
        let until = Instant::now() + LIMIT;
        let mut so_far = String::new();
        let whole = |text: &str| Ok(json!({"result": text, "is_error": false}));
        let answer = loop {
            match self.lines.recv_timeout(Duration::from_millis(20)) {
                Ok(Told::Last(v)) => break Ok(v),
                Ok(Told::Written) if !so_far.is_empty() => break whole(&so_far),
                Ok(Told::Written) => {}
                Ok(Told::More(more)) => {
                    so_far.push_str(&more);
                    if (ask.enough)(&so_far) {
                        break whole(&so_far);
                    }
                }
                Err(RecvTimeoutError::Timeout)
                    if !cancel.is_cancelled() && Instant::now() < until => {}
                Err(_) => break Err(Refused::Unreachable),
            }
        };
        drop(done);
        answer
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The text of the program's last event.
fn read(answer: &Value) -> Result<String, Refused> {
    let text = answer["result"].as_str().unwrap_or_default();
    if answer["stop_reason"] == "refusal" {
        return Err(Refused::Declined);
    }
    if answer["is_error"] != false {
        return Err(match answer["api_error_status"].as_u64() {
            Some(429 | 529) => Refused::Busy,
            Some(404) => Refused::Model,
            Some(500..) => Refused::Unreachable,
            Some(_) => Refused::Key,
            None if text.contains("limit") && !text.contains("login") => Refused::Busy,
            None => Refused::Key,
        });
    }
    Ok(match answer["stop_reason"].as_str() {
        Some("max_tokens") => cut_off(text),
        _ => text.to_owned(),
    })
}

impl Mind for Program {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        let got = self.run(ask, cancel);
        // One that was stopped says nothing about the next.
        if !cancel.is_cancelled() {
            self.trouble.after(&got, true);
        }
        got.map_err(|why| match why {
            Refused::NoKey => UserText(s(strings::PLANNER_NO_PROGRAM, &[])),
            why => {
                let who = s(strings::PLANNER_COMPANY_COMMAND, &[]);
                said(why, &who, &self.model)
            }
        })
    }

    fn ready(&self, system: &str) {
        let mut spares = self.spares();
        if spares.iter().any(|s| s.system == system) {
            return;
        }
        let Ok(new) = self.start(system) else { return };
        spares.push(new);
        drop(spares);
        // Each holds about 140 MB, and a press may come to nothing.
        let spares = Arc::downgrade(&self.spares);
        spawn(move || {
            sleep(KEPT);
            if let Some(spares) = spares.upgrade() {
                let mut spares = spares.lock().unwrap_or_else(PoisonError::into_inner);
                spares.retain(|s| s.since.elapsed() < KEPT);
            }
        });
    }

    fn rest(&self) {
        self.spares().clear();
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use cay_platform::fakes;

    use super::*;

    const ASK: Ask = Ask {
        system: "plan",
        user: "the goal",
        max_tokens: 10,
        again: false,
        enough: |_| false,
    };

    #[test]
    fn who_plans_reads_from_one_line() {
        let program = |model: &str, folder: Option<&str>| Choice::Program {
            model: model.into(),
            folder: folder.map(Into::into),
        };
        let company = |p, m: &str| Some(Choice::Company(p, m.into()));
        let ours = cfg!(feature = "cli-planner");
        for (text, want) in [
            ("anthropic:m-1", company(Provider::Anthropic, "m-1")),
            ("OpenAI:gpt-x", company(Provider::OpenAi, "gpt-x")),
            (
                "openrouter:a/b:free",
                company(Provider::OpenRouter, "a/b:free"),
            ),
            ("cli:sonnet", ours.then(|| program("sonnet", None))),
            (
                "http://127.0.0.1:1234/v1/#qwen",
                Some(Choice::Server {
                    base: "http://127.0.0.1:1234/v1".into(),
                    model: "qwen".into(),
                }),
            ),
            // What the screen shows never goes over a network in the clear.
            ("http://example.com/v1#m", None),
            ("http://127.0.0.1:1@example.com/v1#m", None),
            ("https://example.com/v1#", None),
            ("anthropic:", None),
            ("cli:--model", None),
            ("cli:sonnet@relative", None),
            ("someone:m", None),
            ("off", None),
            ("", None),
        ] {
            assert_eq!(Choice::read(text), want, "{text}");
            let written = want.as_ref().map(Choice::to_string);
            assert_eq!(written.and_then(|w| Choice::read(&w)), want, "{text}");
        }
        #[cfg(windows)]
        {
            let text = r"cli:sonnet@C:\Users\me\.other";
            let want = program("sonnet", Some(r"C:\Users\me\.other"));
            assert_eq!(want.to_string(), text);
            assert_eq!(Choice::read(text), ours.then_some(want));
        }
        for p in Provider::ALL {
            let usual = Choice::usual(p);
            assert_eq!(Choice::read(&usual.to_string()), Some(usual));
        }
    }

    /// Answers each connection with the next of `answers`, and gives back the requests.
    fn server(answers: Vec<(u16, &'static str)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let served = spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut head, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                        length = n.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    head.push_str(&line);
                }
                let mut asked = vec![0; length];
                reader.read_exact(&mut asked).unwrap();
                seen.push(format!("{head}\n{}", String::from_utf8(asked).unwrap()));
                write!(
                    stream,
                    "HTTP/1.1 {status} x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            seen
        });
        (base, served)
    }

    fn chat(provider: Option<Provider>, base: &str, key: &str) -> Chat {
        let platform = Arc::new(fakes::platform().0);
        if let Some(p) = provider {
            keys::save(&*platform.secrets, p, key).unwrap();
        }
        Chat::new(agent(), provider, base, "m", &platform)
    }

    #[test]
    fn both_formats_send_the_key_their_way_and_give_the_text() {
        let chat_answer = r#"{"choices":[{"message":{"content":"click 1"}}]}"#;
        let (base, served) = server(vec![(200, chat_answer)]);
        let c = chat(Some(Provider::OpenAi), &base, "sk-a1");
        assert_eq!(c.ask(&ASK, &CancelToken::new()).unwrap(), "click 1");
        let seen = served.join().unwrap().remove(0);
        assert!(seen.starts_with("POST /v1/chat/completions"), "{seen}");
        assert!(seen.to_lowercase().contains("authorization: bearer sk-a1"));
        assert!(seen.contains("max_completion_tokens"));

        let blocks = r#"{"stop_reason":"end_turn","content":[{"type":"thinking","thinking":""},{"type":"text","text":"done \"ok\""}]}"#;
        let (base, served) = server(vec![(200, blocks)]);
        let c = chat(Some(Provider::Anthropic), &base, "sk-ant-a1");
        assert_eq!(c.ask(&ASK, &CancelToken::new()).unwrap(), "done \"ok\"");
        let seen = served.join().unwrap().remove(0);
        assert!(seen.starts_with("POST /v1/messages"), "{seen}");
        assert!(seen.to_lowercase().contains("x-api-key: sk-ant-a1"));
        assert!(seen.contains("anthropic-version: 2026-10-21"));
        assert!(!seen.to_lowercase().contains("authorization"));
    }

    #[test]
    fn a_busy_server_is_asked_once_more() {
        let answer = r#"{"choices":[{"message":{"content":"wait"}}]}"#;
        let (base, served) = server(vec![(429, "{}"), (200, answer)]);
        let c = chat(None, &base, "");
        assert_eq!(c.ask(&ASK, &CancelToken::new()).unwrap(), "wait");
        let seen = served.join().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(!seen[0].to_lowercase().contains("authorization"));
    }

    #[test]
    fn nobody_waits_for_an_answer_to_a_question_that_was_stopped() {
        // It takes the request and says nothing.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", silent.local_addr().unwrap());
        let c = chat(None, &base, "");
        let (cancel, start) = (CancelToken::new(), Instant::now());
        let stop = cancel.clone();
        spawn(move || {
            sleep(Duration::from_millis(50));
            stop.cancel();
        });
        assert!(c.ask(&ASK, &cancel).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
        // It says nothing about the server.
        assert_eq!(c.trouble.get(), None);
    }

    #[test]
    fn a_model_that_knows_no_effort_is_asked_without_it() {
        let no =
            r#"{"error":{"message":"Unrecognized request argument supplied: reasoning_effort"}}"#;
        let answer = r#"{"choices":[{"message":{"content":"wait"}}]}"#;
        let (base, served) = server(vec![(400, no), (200, answer), (200, answer)]);
        let c = chat(Some(Provider::OpenAi), &base, "sk-a1");
        for _ in 0..2 {
            assert_eq!(c.ask(&ASK, &CancelToken::new()).unwrap(), "wait");
        }
        let seen = served.join().unwrap();
        let had: Vec<_> = seen.iter().map(|r| r.contains("effort")).collect();
        assert_eq!(had, [true, false, false]);
    }

    #[test]
    fn with_no_key_nothing_is_sent() {
        let platform = Arc::new(fakes::platform().0);
        // Nothing listens there, so a request would say it can't be reached.
        let c = Chat::new(
            agent(),
            Some(Provider::Gemini),
            "http://127.0.0.1:9/v1",
            "m",
            &platform,
        );
        let why = c.ask(&ASK, &CancelToken::new()).unwrap_err().0;
        assert_eq!(why, s(strings::PLANNER_NO_KEY, &[("company", "Gemini")]));
    }

    #[test]
    fn what_a_server_says_is_wrong_is_told_apart() {
        let quota = json!({"error": {"code": "insufficient_quota"}});
        let balance = json!({"error": {"message": "Your credit balance is too low"}});
        for (status, body, want) in [
            (429, &quota, Refused::Credit),
            (400, &balance, Refused::Credit),
            (401, &Value::Null, Refused::Key),
            (404, &Value::Null, Refused::Model),
            (529, &Value::Null, Refused::Busy),
            (500, &Value::Null, Refused::Unreachable),
        ] {
            assert_eq!(refused(status, body), want, "{status}");
        }
        let content = json!([{"type": "text", "text": "click 1"}]);
        let cut = json!({"stop_reason": "max_tokens", "content": content});
        assert_eq!(answered(&cut), Ok("click 1…".into()));
        let choice = json!({"finish_reason": "length", "message": {"content": "click 1"}});
        assert_eq!(
            answered(&json!({"choices": [choice]})),
            Ok("click 1…".into())
        );
        let declined = json!({"stop_reason": "refusal", "content": []});
        assert_eq!(answered(&declined), Err(Refused::Declined));
    }

    #[test]
    fn what_the_program_says_is_wrong_is_told_apart() {
        let said = |v: Value| read(&v);
        let fine = json!({"result": "click 1", "is_error": false, "stop_reason": "end_turn"});
        assert_eq!(said(fine), Ok("click 1".into()));
        let status = |n: u16| json!({"is_error": true, "api_error_status": n});
        assert_eq!(said(status(529)), Err(Refused::Busy));
        assert_eq!(said(status(404)), Err(Refused::Model));
        assert_eq!(said(status(401)), Err(Refused::Key));
        let limit = json!({"is_error": true, "result": "You've hit your limit"});
        assert_eq!(said(limit), Err(Refused::Busy));
        let refusal = json!({"is_error": false, "stop_reason": "refusal"});
        assert_eq!(said(refusal), Err(Refused::Declined));
    }

    /// A program that has written `events` and is still at it.
    fn telling(events: &[Value]) -> Session {
        let mut c = Command::new(if cfg!(windows) { "cmd" } else { "sh" });
        c.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = c.spawn().unwrap();
        let (said, lines) = channel();
        for told in events.iter().cloned().filter_map(Told::of) {
            said.send(told).unwrap();
        }
        std::mem::forget(said);
        Session {
            system: "plan".into(),
            since: Instant::now(),
            stdin: child.stdin.take(),
            child,
            lines,
        }
    }

    #[test]
    fn nobody_waits_for_the_rest_of_an_answer_that_says_enough() {
        let more = |t: &str| json!({"type": "stream_event", "event": {"delta": {"type": "text_delta", "text": t}}});
        let end =
            |why: &str| json!({"type": "stream_event", "event": {"delta": {"stop_reason": why}}});
        let thought = json!({"type": "stream_event", "event": {"delta": {"thinking": "no"}}});
        let answer = |events: &[Value], enough| {
            let ask = Ask { enough, ..ASK };
            let got = telling(events).ask(&ask, &CancelToken::new())?;
            read(&got)
        };
        let yes = |s: &str| s.starts_with("yes,");
        let begun = [thought, more("yes"), more(", it"), more(" plays")];
        assert_eq!(answer(&begun, yes), Ok("yes, it".into()));
        let whole = [more("click"), more(" 1"), end("end_turn")];
        assert_eq!(answer(&whole, |_| false), Ok("click 1".into()));
        // Anything but a plain end is read from the program's own last word on it.
        let last = json!({"type": "result", "is_error": false, "stop_reason": "refusal"});
        let declined = [more("I"), end("refusal"), last];
        assert_eq!(answer(&declined, |_| false), Err(Refused::Declined));
    }

    #[test]
    fn the_status_line_names_the_trouble_until_an_answer_comes() {
        let t = Trouble::default();
        t.after(&Err(Refused::Key), true);
        assert_eq!(t.get(), Some(strings::STATUS_PLANNER_SIGNED_OUT));
        t.after(&Err(Refused::Key), false);
        assert_eq!(t.get(), Some(strings::STATUS_PLANNER_KEY));
        t.after(&Ok("wait".into()), true);
        assert_eq!(t.get(), None);
    }

    #[test]
    fn a_missing_program_says_so() {
        let p = Program {
            exe: None,
            model: "m".into(),
            folder: None,
            spares: Arc::default(),
            trouble: Trouble::default(),
        };
        p.ready("plan");
        let why = p.ask(&ASK, &CancelToken::new()).unwrap_err().0;
        assert_eq!(why, s(strings::PLANNER_NO_PROGRAM, &[]));
        assert_eq!(p.trouble.get(), Some(strings::STATUS_PLANNER_MISSING));
    }
}
