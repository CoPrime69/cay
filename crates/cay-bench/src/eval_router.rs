//! `cay-bench eval-router`: the model router's accuracy and latency over a split, through a real
//! `llama-server` with the merged fine-tune (docs/evals.md, "Scoring the model router").
//!
//! By default a row asks for an unconstrained line and reads it with `parse_plan`; only a line that
//! does not parse is asked again under the route grammar. `--grammar` constrains the first call.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{self, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use cay_core::grammar::{self, ParseError, parse_plan};
use cay_core::llm::{ApiKey, CancelToken, ChatRequest, ChildClient, StopReason, Timings};
use cay_core::model::{API_KEY_VAR, Child, ChildSpec, Placement, ServerFiles, server_line};
use cay_core::prompt;
use cay_platform::ProcPriority;
use cay_skill_api::manifest::{Manifest, ManifestSet, Route};
use cay_skill_api::plan::PlanSource;

use crate::dataset::{self, repo_root};
use crate::eval::{Row, RowElement, element_list, pick, request_for, same_plan, transcript_of};
use crate::metrics::{Share, percentile};

pub const USAGE: &str = "usage: cay-bench eval-router --split <dev|test> --server <llama-server> --model <gguf> \
[--device <name>] [--subset <n>] [--gate] [--grammar] [--deadline-s <n>] [--server-arg <arg>]...";

pub const ASSETS_USAGE: &str = "usage: cay-bench router-assets (--prefix <file> | --out <folder>)";

/// The bars for the model router: exact match per language, routing time and prefix reuse.
const BARS: [(&str, f64); 2] = [("en", 0.90), ("hi-Latn", 0.85)];
const ROUTE_P95_S: f64 = 0.28;
const REUSE_BAR: f64 = 0.95;

/// Tokens a reply may use. A plan of three lines reaches about 36 and greedy decoding stops at its
/// end, so the cap costs nothing.
const N_PREDICT: u16 = 40;

/// One call's answer.
#[derive(Clone, Debug)]
pub struct Reply {
    pub text: String,
    pub stop: StopReason,
    pub wall_s: f64,
    pub timings: Option<Timings>,
}

/// What became of one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A plan equal to the expected line.
    Exact,
    /// A plan, and not the expected one.
    Wrong,
    /// The line `-`: the router declined, so Cay would ask.
    Declined,
    /// No line parsed, the retry included.
    ParseFailed,
}

/// Counts over a set of rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Tally {
    pub exact: usize,
    pub wrong: usize,
    pub declined: usize,
    pub parse_failed: usize,
    /// Rows whose first line did not parse.
    pub first_unparsed: usize,
}

impl Tally {
    fn add(&mut self, outcome: Outcome, first_unparsed: bool) {
        match outcome {
            Outcome::Exact => self.exact += 1,
            Outcome::Wrong => self.wrong += 1,
            Outcome::Declined => self.declined += 1,
            Outcome::ParseFailed => self.parse_failed += 1,
        }
        self.first_unparsed += usize::from(first_unparsed);
    }

    fn rows(self) -> usize {
        self.exact + self.wrong + self.declined + self.parse_failed
    }

    fn exact_match(self) -> Share {
        Share {
            count: self.exact,
            total: self.rows(),
        }
    }

    /// Exact matches out of the plans the router gave.
    fn precision(self) -> Share {
        Share {
            count: self.exact,
            total: self.exact + self.wrong,
        }
    }
}

/// The scores of one run; `Display` prints them.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub split: String,
    pub data: String,
    pub model: String,
    pub grammar_first: bool,
    pub all: Tally,
    pub by_lang: BTreeMap<String, Tally>,
    /// Template id -> rows that gave a wrong plan or no parsable line.
    pub wrong_templates: BTreeMap<String, usize>,
    /// Client wall time per row, retries included.
    pub wall_s: Vec<f64>,
    /// Prompt tokens read from the cache and in all, leaving out the first row's cold read.
    pub cached: u64,
    pub prompt: u64,
    pub offload: Option<String>,
}

impl Report {
    /// Exact match in every language at its bar, and the prefix reused. Time is reported and does
    /// not decide this: only a GPU can meet its bar, and the command also runs on the CPU.
    pub fn pass(&self) -> bool {
        let languages = BARS.iter().all(|(lang, bar)| {
            self.by_lang
                .get(*lang)
                .is_none_or(|t| t.exact_match().ratio().is_some_and(|r| r >= *bar))
        });
        languages && self.reuse().is_none_or(|r| r >= REUSE_BAR)
    }

    fn reuse(&self) -> Option<f64> {
        (self.prompt > 0).then(|| self.cached as f64 / self.prompt as f64)
    }
}

/// Asks the model: prefix, suffix and, when given, a grammar.
pub type Ask<'a> = dyn FnMut(&str, &str, Option<&str>) -> Result<Reply, String> + 'a;

/// What [`score_row`] measured.
#[derive(Clone, Copy, Debug)]
pub struct Scored {
    pub outcome: Outcome,
    /// The first line did not parse.
    pub first_unparsed: bool,
    pub wall_s: f64,
    pub timings: Option<Timings>,
}

/// One row through the router. An error stops the run: the row's expected line is unreadable or the
/// server failed.
pub fn score_row(
    row: &Row,
    set: &ManifestSet,
    prefix: &str,
    grammar_first: bool,
    ask: &mut Ask<'_>,
) -> Result<Scored, String> {
    let transcript = transcript_of(row);
    let list = element_list(row)?;
    let request = request_for(&transcript, list.as_ref());
    let expected = parse_plan(&row.expected_line, set, &request, PlanSource::L0)
        .map_err(|e| format!("{}: {e}", row.template_id))?;
    let suffix = prompt::suffix(&transcript, list.as_ref());
    let route_grammar = grammar::build(set, &request);
    let read = |reply: &Reply| match reply.stop {
        StopReason::Length => Err(ParseError::Lines),
        StopReason::Stop => parse_plan(&reply.text, set, &request, PlanSource::L0),
    };
    let first = ask(
        prefix,
        &suffix,
        grammar_first.then_some(route_grammar.as_str()),
    )?;
    let mut wall_s = first.wall_s;
    let mut timings = first.timings;
    let mut parsed = read(&first);
    let first_unparsed = parsed.is_err() && !matches!(parsed, Err(ParseError::NoSkill));
    if first_unparsed && !grammar_first {
        let second = ask(prefix, &suffix, Some(&route_grammar))?;
        wall_s += second.wall_s;
        timings = second.timings.or(timings);
        parsed = read(&second);
    }
    let outcome = match parsed {
        Ok(plan) if same_plan(&plan, &expected) => Outcome::Exact,
        Ok(_) => Outcome::Wrong,
        Err(ParseError::NoSkill) => Outcome::Declined,
        Err(_) => Outcome::ParseFailed,
    };
    Ok(Scored {
        outcome,
        first_unparsed,
        wall_s,
        timings,
    })
}

/// What a run is over and how it reads the replies.
pub struct Run<'a> {
    pub split: &'a str,
    pub subset: Option<usize>,
    pub data: &'a str,
    pub model: &'a str,
    pub grammar_first: bool,
}

/// Scores the subset of `rows`. Fails on a row of another split, so test rows cannot be passed off
/// as dev.
pub fn evaluate(
    rows: &[Row],
    run: &Run<'_>,
    set: &ManifestSet,
    ask: &mut Ask<'_>,
) -> Result<Report, String> {
    if let Some(other) = rows.iter().find(|r| r.split != run.split) {
        return Err(format!(
            "{} holds a {} row; this run is for the {} split",
            run.data, other.split, run.split
        ));
    }
    let prefix = prompt::prefix(set);
    let mut report = Report {
        split: run.split.to_string(),
        data: run.data.to_string(),
        model: run.model.to_string(),
        grammar_first: run.grammar_first,
        all: Tally::default(),
        by_lang: BTreeMap::new(),
        wrong_templates: BTreeMap::new(),
        wall_s: Vec::new(),
        cached: 0,
        prompt: 0,
        offload: None,
    };
    for (n, i) in pick(rows, run.subset).into_iter().enumerate() {
        let row = &rows[i];
        let scored = score_row(row, set, &prefix, run.grammar_first, ask)?;
        report.all.add(scored.outcome, scored.first_unparsed);
        report
            .by_lang
            .entry(row.lang.clone())
            .or_default()
            .add(scored.outcome, scored.first_unparsed);
        if matches!(scored.outcome, Outcome::Wrong | Outcome::ParseFailed) {
            *report
                .wrong_templates
                .entry(row.template_id.clone())
                .or_default() += 1;
        }
        // The first row reads the prefix cold, as a warmed child never does.
        if n > 0 {
            report.wall_s.push(scored.wall_s);
            if let Some(t) = scored.timings {
                report.cached += u64::from(t.cache_n);
                report.prompt += u64::from(t.cache_n) + u64::from(t.prompt_n);
            }
        }
    }
    Ok(report)
}

/// The command's result: what to print, and whether the bars were met.
pub struct Outputs {
    pub report: String,
    pub pass: bool,
}

struct Options {
    split: String,
    server: PathBuf,
    model: PathBuf,
    device: Option<String>,
    subset: Option<usize>,
    gate: bool,
    grammar_first: bool,
    deadline: Duration,
    server_args: Vec<String>,
}

fn parse_args(args: &[String]) -> Option<Options> {
    let (command, mut rest) = args.split_first()?;
    if command != "eval-router" {
        return None;
    }
    let (mut split, mut server, mut model, mut device, mut subset) = (None, None, None, None, None);
    let (mut gate, mut grammar_first, mut deadline) = (false, false, None);
    let mut server_args = Vec::new();
    while let Some((flag, tail)) = rest.split_first() {
        rest = tail;
        match flag.as_str() {
            "--gate" if !gate => {
                gate = true;
                continue;
            }
            "--grammar" if !grammar_first => {
                grammar_first = true;
                continue;
            }
            _ => {}
        }
        let (value, tail) = rest.split_first()?;
        rest = tail;
        match flag.as_str() {
            "--split" if split.is_none() => split = Some(value.clone()),
            "--server" if server.is_none() => server = Some(PathBuf::from(value)),
            "--model" if model.is_none() => model = Some(PathBuf::from(value)),
            "--device" if device.is_none() => device = Some(value.clone()),
            "--subset" if subset.is_none() => {
                subset = Some(value.parse().ok().filter(|&n: &usize| n > 0)?);
            }
            "--deadline-s" if deadline.is_none() => {
                deadline = Some(Duration::from_secs(
                    value.parse().ok().filter(|&n: &u64| n > 0)?,
                ));
            }
            "--server-arg" => server_args.push(value.clone()),
            _ => return None,
        }
    }
    Some(Options {
        split: split?,
        server: server?,
        model: model?,
        device,
        subset,
        gate,
        grammar_first,
        deadline: deadline.unwrap_or(Duration::from_secs(120)),
        server_args,
    })
}

/// Runs the command for `args` (without the program name).
pub fn run(args: &[String]) -> Result<Outputs, String> {
    let options = parse_args(args).ok_or(USAGE)?;
    // Before anything starts: the test split is only for a gate.
    dataset::check_split(&options.split, options.gate)?;
    let (text, data) = dataset::router_split(&options.split)?;
    let rows: Vec<Row> = dataset::parse_jsonl(&text)?;
    let set = ManifestSet::load_dir(&repo_root().join("skills")).map_err(|e| e.to_string())?;
    let server = Server::start(&options)?;
    let deadline = options.deadline;
    let client = server.client.clone();
    let mut ask = move |prefix: &str, suffix: &str, grammar: Option<&str>| {
        ask_child(&client, prefix, suffix, grammar, deadline)
    };
    let model = options.model.display().to_string();
    let run = Run {
        split: &options.split,
        subset: options.subset,
        data: &data,
        model: &model,
        grammar_first: options.grammar_first,
    };
    let mut report = evaluate(&rows, &run, &set, &mut ask)?;
    report.offload = server.offload_line();
    Ok(Outputs {
        pass: report.pass(),
        report: report.to_string(),
    })
}

/// One streamed call to a child, timed on the client's side.
pub fn ask_child(
    client: &ChildClient,
    prefix: &str,
    suffix: &str,
    grammar: Option<&str>,
    deadline: Duration,
) -> Result<Reply, String> {
    let request = ChatRequest::route_capped(prefix, suffix, grammar, N_PREDICT);
    let start = Instant::now();
    let mut text = String::new();
    let done = client
        .stream(&request, deadline, &CancelToken::new(), |chunk| {
            text.push_str(&chunk.text.0);
        })
        .map_err(|e| format!("the server failed a request: {e:?}"))?;
    Ok(Reply {
        text,
        stop: done.stop,
        wall_s: start.elapsed().as_secs_f64(),
        timings: done.timings,
    })
}

/// A `llama-server` on the router's flags, killed when dropped.
struct Server {
    child: process::Child,
    client: ChildClient,
    folder: PathBuf,
}

impl Server {
    fn start(options: &Options) -> Result<Self, String> {
        let folder = std::env::temp_dir().join(format!("cay-bench-router-{}", process::id()));
        fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let cores = thread::available_parallelism().map_or(4, |n| n.get() / 2);
        let spec = ChildSpec {
            kind: Child::Router,
            on: if options.device.is_some() {
                Placement::Gpu
            } else {
                Placement::Cpu
            },
            english_only: false,
            priority: ProcPriority::Normal,
        };
        let files = ServerFiles {
            exe: options.server.clone(),
            model: options.model.clone(),
            mmproj: None,
            slot_dir: Some(folder.clone()),
            device: options.device.clone(),
            cores,
        };
        let line = server_line(&spec, &files).ok_or("the router's flags need a file")?;
        let port = free_port()?;
        let key = random_key();
        let log = fs::File::create(folder.join("server.log")).map_err(|e| e.to_string())?;
        let log2 = log.try_clone().map_err(|e| e.to_string())?;
        let child = process::Command::new(&line.exe)
            .args(&line.args)
            .args(["--port", &port.to_string()])
            .args(&options.server_args)
            .envs(line.env.iter().map(|(k, v)| (k, v)))
            .env(API_KEY_VAR, &key)
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log2))
            .spawn()
            .map_err(|e| format!("{}: {e}", line.exe.display()))?;
        let client = ChildClient::new(&format!("http://127.0.0.1:{port}"), ApiKey::new(key))
            .map_err(|e| format!("{e:?}"))?;
        let mut server = Server {
            child,
            client,
            folder,
        };
        server.wait_until_loaded()?;
        Ok(server)
    }

    fn wait_until_loaded(&mut self) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(300) {
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!(
                    "the server stopped while loading ({status}); its log: {}",
                    tail(&self.folder.join("server.log"))
                ));
            }
            if self.client.health(Duration::from_secs(1)).is_ok() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err("the server did not load in 5 minutes".to_string())
    }

    /// The server's own line saying how many layers went to the GPU.
    fn offload_line(&self) -> Option<String> {
        let log = fs::read_to_string(self.folder.join("server.log")).ok()?;
        let line = log.lines().find(|l| l.contains("offloaded"))?;
        Some(line.trim().to_string())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn tail(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().rev().take(5).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join(" / ")
}

fn free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    Ok(port)
}

/// A key for this run's server only, on the loopback address, so the standard library's per-process
/// random hash state is enough.
fn random_key() -> String {
    (0..4)
        .map(|_| format!("{:016x}", RandomState::new().build_hasher().finish()))
        .collect()
}

fn rate(share: Share) -> String {
    let value = share
        .ratio()
        .map_or("n/a".to_string(), |v| format!("{v:.4}"));
    format!("{value} ({}/{})", share.count, share.total)
}

fn seconds(samples: &[f64], pct: u8) -> String {
    percentile(samples, pct).map_or("n/a".to_string(), |s| format!("{s:.3} s"))
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let all = self.all;
        writeln!(f, "{:<18} {}", "split", self.split)?;
        writeln!(f, "{:<18} {}", "data", self.data)?;
        writeln!(f, "{:<18} {}", "model", self.model)?;
        let first = if self.grammar_first {
            "under the route grammar"
        } else {
            "unconstrained, retried under the route grammar"
        };
        writeln!(f, "{:<18} {first}", "first call")?;
        if let Some(offload) = &self.offload {
            writeln!(f, "{:<18} {offload}", "offload")?;
        }
        writeln!(f, "{:<18} {}", "rows", all.rows())?;
        writeln!(f, "{:<18} {}", "exact_match", rate(all.exact_match()))?;
        writeln!(f, "{:<18} {}", "precision", rate(all.precision()))?;
        let share = |count| Share {
            count,
            total: all.rows(),
        };
        writeln!(f, "{:<18} {}", "declined", rate(share(all.declined)))?;
        writeln!(
            f,
            "{:<18} {}",
            "first_unparsed",
            rate(share(all.first_unparsed))
        )?;
        writeln!(
            f,
            "{:<18} {}",
            "parse_failed",
            rate(share(all.parse_failed))
        )?;
        for (lang, tally) in &self.by_lang {
            let exact = tally.exact_match();
            let verdict = match BARS.iter().find(|(l, _)| l == lang) {
                Some((_, bar)) if exact.ratio().is_some_and(|r| r >= *bar) => {
                    format!("pass (bar {bar:.2})")
                }
                Some((_, bar)) => format!("FAIL (bar {bar:.2})"),
                None => "no bar".to_string(),
            };
            writeln!(f, "{lang} exact_match {} {verdict}", rate(exact))?;
            writeln!(f, "{lang} precision {}", rate(tally.precision()))?;
            writeln!(f, "{lang} parse_failed {}", tally.parse_failed)?;
        }
        let verdict = match percentile(&self.wall_s, 95) {
            Some(s) if s <= ROUTE_P95_S => "pass",
            Some(_) => "over",
            None => "n/a",
        };
        writeln!(
            f,
            "routing p50 {} p95 {} {verdict} (bar {ROUTE_P95_S} s on the GPU; reported)",
            seconds(&self.wall_s, 50),
            seconds(&self.wall_s, 95)
        )?;
        match self.reuse() {
            Some(r) => {
                let verdict = if r >= REUSE_BAR { "pass" } else { "FAIL" };
                writeln!(f, "prefix_reuse {r:.4} {verdict} (bar {REUSE_BAR})")?;
            }
            None => writeln!(f, "prefix_reuse n/a")?,
        }
        for (template, count) in &self.wrong_templates {
            writeln!(f, "wrong {template} {count}")?;
        }
        writeln!(f, "verdict {}", if self.pass() { "pass" } else { "FAIL" })
    }
}

/// `router-assets`: writes the committed prefix, or the prefix and sample grammars the bench scripts
/// measure.
pub fn router_assets(args: &[String]) -> Result<String, String> {
    let write = |path: &Path, text: &str| {
        fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let skills = || ManifestSet::load_dir(&repo_root().join("skills")).map_err(|e| e.to_string());
    match args {
        [_, flag, path] if flag == "--prefix" => {
            write(Path::new(path), &prompt::prefix(&skills()?))?;
            Ok(format!("wrote {path}\n"))
        }
        [_, flag, dir] if flag == "--out" => {
            let set = skills()?;
            let dir = Path::new(dir);
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            write(&dir.join("prefix.txt"), &prompt::prefix(&set))?;
            for (name, text) in sample_grammars(&set, &small_set()?) {
                write(&dir.join(name), &text)?;
            }
            Ok(format!("wrote {}\n", dir.display()))
        }
        _ => Err(ASSETS_USAGE.to_string()),
    }
}

/// Ten plain skills, as a context filter might keep: the first ten by file name that are not composites.
fn small_set() -> Result<ManifestSet, String> {
    let mut paths: Vec<PathBuf> = fs::read_dir(repo_root().join("skills"))
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    let mut keep = Vec::new();
    for path in paths {
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let m = Manifest::from_toml(&text).map_err(|e| e.to_string())?;
        if !matches!(m.route, Route::Composite) {
            keep.push(m);
        }
        if keep.len() == 10 {
            break;
        }
    }
    ManifestSet::new(keep).map_err(|e| e.to_string())
}

/// Grammars for a 12-word command, with and without a 20-element list.
fn sample_grammars(set: &ManifestSet, small: &ManifestSet) -> Vec<(&'static str, String)> {
    use cay_core::grammar::Mode;

    let row = |elements: usize| Row {
        words: (0..12).map(|i| format!("w{i}")).collect(),
        expected_line: String::new(),
        lang: "en".into(),
        template_id: "sample".into(),
        elements: (0..elements)
            .map(|i| RowElement {
                id: char::from(cay_skill_api::ids::ID_ALPHABET[i]).to_string(),
                role: "button".into(),
                name: format!("n{i}"),
            })
            .collect(),
        split: "dev".into(),
    };
    let (plain, listed) = (row(0), row(20));
    let (t_plain, t_listed) = (transcript_of(&plain), transcript_of(&listed));
    let list = element_list(&listed).ok().flatten();
    let route = request_for(&t_plain, None);
    let with_list = request_for(&t_listed, list.as_ref());
    let single = grammar::Request {
        mode: Mode::Route {
            chain: false,
            triggers: false,
        },
        ..route
    };
    let click = grammar::Request {
        mode: Mode::Click,
        ..with_list
    };
    let step = grammar::Request {
        mode: Mode::Step { max_actions: 2 },
        ..with_list
    };
    vec![
        ("route.gbnf", grammar::build(set, &route)),
        ("route_list.gbnf", grammar::build(set, &with_list)),
        ("route_single.gbnf", grammar::build(set, &single)),
        ("route_ten_skills.gbnf", grammar::build(small, &route)),
        ("click.gbnf", grammar::build(set, &click)),
        ("step.gbnf", grammar::build(set, &step)),
    ]
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Read, Write};

    use super::*;

    fn skills() -> ManifestSet {
        ManifestSet::load_dir(&repo_root().join("skills")).unwrap()
    }

    fn row(words: &str, line: &str, lang: &str, template: &str) -> Row {
        Row {
            words: words.split(' ').map(String::from).collect(),
            expected_line: line.into(),
            lang: lang.into(),
            template_id: template.into(),
            elements: Vec::new(),
            split: "dev".into(),
        }
    }

    fn timings(cache_n: u32, prompt_n: u32) -> Option<Timings> {
        Some(Timings {
            cache_n,
            prompt_n,
            prompt_ms: 10.0,
            predicted_n: 4,
            predicted_ms: 40.0,
        })
    }

    fn reply(text: &str) -> Reply {
        Reply {
            text: text.into(),
            stop: StopReason::Stop,
            wall_s: 0.1,
            timings: timings(3600, 40),
        }
    }

    /// Replies in order, recording whether each call carried a grammar.
    struct Script {
        replies: RefCell<Vec<Reply>>,
        grammars: RefCell<Vec<bool>>,
    }

    impl Script {
        fn new(replies: Vec<Reply>) -> Self {
            Script {
                replies: RefCell::new(replies),
                grammars: RefCell::new(Vec::new()),
            }
        }

        fn ask(&self, _: &str, _: &str, grammar: Option<&str>) -> Result<Reply, String> {
            self.grammars.borrow_mut().push(grammar.is_some());
            Ok(self.replies.borrow_mut().remove(0))
        }
    }

    fn one(r: &Row, grammar_first: bool, script: &Script) -> Scored {
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        score_row(r, &skills(), "prefix", grammar_first, &mut ask).unwrap()
    }

    fn wifi() -> Row {
        row("turn wifi off", "w|off", "en", "t/en/00")
    }

    #[test]
    fn a_free_line_that_parses_is_scored_with_no_grammar_and_no_retry() {
        let script = Script::new(vec![reply("w|off")]);
        let s = one(&wifi(), false, &script);
        assert_eq!(s.outcome, Outcome::Exact);
        assert!(!s.first_unparsed);
        assert_eq!(*script.grammars.borrow(), [false]);
    }

    #[test]
    fn a_free_line_that_does_not_parse_is_asked_again_under_the_grammar() {
        let script = Script::new(vec![reply("wifi off please"), reply("w|off")]);
        let s = one(&wifi(), false, &script);
        assert_eq!(s.outcome, Outcome::Exact);
        assert!(s.first_unparsed);
        assert_eq!(*script.grammars.borrow(), [false, true]);
        assert!((s.wall_s - 0.2).abs() < 1e-9, "both calls are timed");
    }

    #[test]
    fn a_line_cut_off_at_the_cap_counts_as_unparsed() {
        let mut cut = reply("w|off");
        cut.stop = StopReason::Length;
        let script = Script::new(vec![cut, reply("w|on")]);
        let s = one(&wifi(), false, &script);
        assert_eq!(s.outcome, Outcome::Wrong);
        assert!(s.first_unparsed);
    }

    #[test]
    fn two_lines_that_do_not_parse_are_a_parse_failure() {
        let script = Script::new(vec![reply("nope"), reply("still nope")]);
        assert_eq!(one(&wifi(), false, &script).outcome, Outcome::ParseFailed);
    }

    #[test]
    fn a_decline_is_a_valid_answer_and_is_not_retried() {
        let script = Script::new(vec![reply("-")]);
        let s = one(&wifi(), false, &script);
        assert_eq!(s.outcome, Outcome::Declined);
        assert!(!s.first_unparsed);
        assert_eq!(script.grammars.borrow().len(), 1);
    }

    #[test]
    fn with_the_grammar_first_a_bad_line_is_not_asked_again() {
        let script = Script::new(vec![reply("nope")]);
        let s = one(&wifi(), true, &script);
        assert_eq!(s.outcome, Outcome::ParseFailed);
        assert_eq!(*script.grammars.borrow(), [true]);
    }

    #[test]
    fn an_expected_line_the_grammar_cannot_read_stops_the_run() {
        let script = Script::new(vec![reply("w|off")]);
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let r = row("turn wifi off", "w|sideways", "en", "t/en/00");
        let e = score_row(&r, &skills(), "prefix", false, &mut ask).unwrap_err();
        assert!(e.contains("t/en/00"), "{e}");
    }

    fn run_of(split: &str) -> Run<'_> {
        Run {
            split,
            subset: None,
            data: "here",
            model: "m.gguf",
            grammar_first: false,
        }
    }

    #[test]
    fn evaluate_counts_by_language_precision_and_failures() {
        let rows = [
            row("turn wifi off", "w|off", "en", "good/en/00"),
            row("turn wifi off", "w|off", "en", "bad/en/01"),
            row("wifi band karo", "w|off", "hi-Latn", "good/hi/00"),
            row("wifi band karo", "w|off", "hi-Latn", "broken/hi/01"),
        ];
        let script = Script::new(vec![
            reply("w|off"),
            reply("w|on"),
            reply("w|off"),
            reply("junk"),
            reply("junk"),
        ]);
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let r = evaluate(&rows, &run_of("dev"), &skills(), &mut ask).unwrap();
        assert_eq!(r.all.exact, 2);
        assert_eq!(r.all.wrong, 1);
        assert_eq!(r.all.parse_failed, 1);
        assert_eq!(r.all.first_unparsed, 1);
        assert_eq!(r.by_lang["en"].exact, 1);
        assert_eq!(r.by_lang["hi-Latn"].parse_failed, 1);
        assert_eq!(r.wrong_templates["bad/en/01"], 1);
        assert_eq!(r.wrong_templates["broken/hi/01"], 1);
        assert_eq!(r.wrong_templates.len(), 2);
        let text = r.to_string();
        assert!(text.contains("exact_match        0.5000 (2/4)"), "{text}");
        assert!(text.contains("precision          0.6667 (2/3)"), "{text}");
        assert!(text.contains("parse_failed       0.2500 (1/4)"), "{text}");
        assert!(
            text.contains("en exact_match 0.5000 (1/2) FAIL (bar 0.90)"),
            "{text}"
        );
        assert!(text.ends_with("verdict FAIL\n"), "{text}");
        assert!(!r.pass());
    }

    #[test]
    fn a_language_at_its_bar_passes_and_one_under_it_fails() {
        let pass = |exact: usize, wrong: usize, lang: &str| {
            let mut r = Report {
                split: "dev".into(),
                data: String::new(),
                model: String::new(),
                grammar_first: false,
                all: Tally::default(),
                by_lang: BTreeMap::new(),
                wrong_templates: BTreeMap::new(),
                wall_s: Vec::new(),
                cached: 0,
                prompt: 0,
                offload: None,
            };
            let tally = Tally {
                exact,
                wrong,
                ..Tally::default()
            };
            r.by_lang.insert(lang.to_string(), tally);
            r.pass()
        };
        assert!(pass(90, 10, "en"));
        assert!(!pass(89, 11, "en"));
        assert!(pass(85, 15, "hi-Latn"));
        assert!(!pass(84, 16, "hi-Latn"));
    }

    #[test]
    fn the_first_rows_cold_read_counts_neither_for_time_nor_for_reuse() {
        let rows = vec![wifi(); 3];
        let mut cold = reply("w|off");
        cold.wall_s = 9.0;
        cold.timings = timings(0, 3640);
        let script = Script::new(vec![cold, reply("w|off"), reply("w|off")]);
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let r = evaluate(&rows, &run_of("dev"), &skills(), &mut ask).unwrap();
        assert_eq!(r.wall_s, [0.1, 0.1]);
        assert_eq!(r.cached, 7200);
        assert_eq!(r.prompt, 7280);
        assert!(r.pass());
    }

    #[test]
    fn low_prefix_reuse_fails_the_run() {
        let rows = vec![wifi(); 2];
        let mut uncached = reply("w|off");
        uncached.timings = timings(100, 3500);
        let script = Script::new(vec![reply("w|off"), uncached]);
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let r = evaluate(&rows, &run_of("dev"), &skills(), &mut ask).unwrap();
        assert!(!r.pass());
        assert!(r.to_string().contains("prefix_reuse 0.0278 FAIL"));
    }

    #[test]
    fn slow_routing_is_reported_and_does_not_fail_the_run() {
        let rows = vec![wifi(); 2];
        let mut slow = reply("w|off");
        slow.wall_s = 6.0;
        let script = Script::new(vec![reply("w|off"), slow]);
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let r = evaluate(&rows, &run_of("dev"), &skills(), &mut ask).unwrap();
        assert!(r.pass());
        assert!(r.to_string().contains("p95 6.000 s over"), "{r}");
    }

    #[test]
    fn evaluate_refuses_a_row_of_another_split() {
        let mut r = wifi();
        r.split = "test".into();
        let script = Script::new(Vec::new());
        let mut ask = |p: &str, s: &str, g: Option<&str>| script.ask(p, s, g);
        let e = evaluate(&[r], &run_of("dev"), &skills(), &mut ask).unwrap_err();
        assert!(e.contains("test"), "{e}");
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_test_split_needs_the_gate_flag_before_anything_starts() {
        // The server's path does not exist, so a refusal has to come first.
        let base = ["eval-router", "--server", "nope", "--model", "nope"];
        let mut test = args(&base);
        test.extend(args(&["--split", "test"]));
        assert!(run(&test).err().unwrap().contains("--gate"));
        let mut train = args(&base);
        train.extend(args(&["--split", "train"]));
        assert!(run(&train).err().unwrap().contains("train"));
    }

    #[test]
    fn usage_errors_name_the_command() {
        let full = ["--split", "dev", "--server", "s", "--model", "m"];
        for bad in [
            vec!["eval-router"],
            vec!["eval-router", "--split", "dev"],
            vec!["eval-router", "--split", "dev", "--server", "s"],
            [&["eval-router"], &full[..], &["--subset", "0"]].concat(),
            [&["eval-router"], &full[..], &["--what", "x"]].concat(),
            [&["other"], &full[..]].concat(),
        ] {
            assert_eq!(run(&args(&bad)).err(), Some(USAGE.to_string()), "{bad:?}");
        }
    }

    /// One real HTTP exchange through `ChildClient`: the body's grammar field, and the text, stop and
    /// timings of the stream.
    #[test]
    fn a_call_through_the_client_sends_the_grammar_and_reads_the_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let events = "data: {\"choices\":[{\"finish_reason\":null,\"index\":0,\"delta\":{\"content\":\"w|off\"}}]}\n\n\
                data: {\"choices\":[{\"finish_reason\":\"stop\",\"index\":0,\"delta\":{}}],\"timings\":{\"cache_n\":3600,\"prompt_n\":40,\"prompt_ms\":9.0,\"predicted_n\":4,\"predicted_ms\":40.0}}\n\n\
                data: [DONE]\n\n";
            let mut out = stream;
            write!(
                out,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
                events.len()
            )
            .unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        });
        let client =
            ChildClient::new(&format!("http://127.0.0.1:{port}"), ApiKey::new("k".into())).unwrap();
        let grammar = Some("root ::= \"x\"");
        let r = ask_child(&client, "p", "s", grammar, Duration::from_secs(5)).unwrap();
        assert_eq!(r.text, "w|off");
        assert_eq!(r.stop, StopReason::Stop);
        assert_eq!(r.timings.unwrap().cache_n, 3600);
        let body = server.join().unwrap();
        assert_eq!(body["grammar"], "root ::= \"x\"");
        assert_eq!(body["n_predict"], 40);
        assert_eq!(body["temperature"], 0);
    }

    #[test]
    fn the_sample_grammars_are_written_and_the_small_set_is_smaller() {
        let (set, small) = (skills(), small_set().unwrap());
        let grammars = sample_grammars(&set, &small);
        let size = |name: &str| grammars.iter().find(|(n, _)| *n == name).unwrap().1.len();
        assert!(
            grammars
                .iter()
                .all(|(_, text)| text.starts_with("root ::="))
        );
        assert!(size("route_ten_skills.gbnf") < size("route.gbnf"));
        assert!(size("click.gbnf") < size("route.gbnf"));
    }

    #[test]
    fn router_assets_refuses_anything_else() {
        assert_eq!(
            router_assets(&args(&["router-assets"])),
            Err(ASSETS_USAGE.to_string())
        );
    }
}
