//! Loads generated grammars into a real llama-server through Cay's own client (`cay_core::llm`), to
//! show its GBNF parser accepts them and that what a model emits under them parses. Ignored by
//! default: it needs a llama-server binary and a GGUF model, given as CAY_LLAMA_SERVER and
//! CAY_LLAMA_MODEL, and starts the server on 127.0.0.1.
//!
//! ```text
//! CAY_LLAMA_SERVER=<llama-server.exe> CAY_LLAMA_MODEL=<model.gguf> \
//!     cargo test -p cay-core --test llama_server -- --ignored --nocapture
//! ```

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use cay_core::grammar::{LocalNow, Mode, ParseError, Request, build, parse_plan};
use cay_core::llm::{ApiKey, CancelToken, ChatRequest, ChildClient, LlmError, StopReason};
use cay_skill_api::ids::{ElemId, ID_ALPHABET, ListVersion, ShortId};
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::PlanSource;
use cay_skill_api::skill::{Element, ElementList};
use cay_skill_api::text::{Transcript, Word};

const PORT: u16 = 18_931;
const KEY: &str = "cay-grammar-test";
const DEADLINE: Duration = Duration::from_secs(120);

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What one route call returned: the line, whether `n_predict` cut it, and the server's decode time
/// per generated token in ms.
struct Reply {
    line: String,
    truncated: bool,
    ms_per_token: Option<f64>,
}

fn route(
    client: &ChildClient,
    prefix: &str,
    suffix: &str,
    grammar: &str,
) -> Result<Reply, LlmError> {
    let mut line = String::new();
    let req = ChatRequest::route(prefix, suffix, grammar);
    let done = client.stream(&req, DEADLINE, &CancelToken::new(), |c| {
        line.push_str(&c.text.0)
    })?;
    let ms_per_token = done
        .timings
        .filter(|t| t.predicted_n > 0)
        .map(|t| t.predicted_ms / f64::from(t.predicted_n));
    Ok(Reply {
        line,
        truncated: done.stop == StopReason::Length,
        ms_per_token,
    })
}

/// Does a field hold a span whose first word comes after its last (`5-3`)?
fn backward_span(line: &str) -> bool {
    line.split(['|', '\n']).any(|f| {
        let f = f.trim_end_matches('>').trim_start_matches('-');
        let n = |s: &str| s.parse::<u64>().ok();
        f.split_once('-')
            .is_some_and(|(a, b)| matches!((n(a), n(b)), (Some(a), Some(b)) if a > b))
    })
}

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
        utt_id: 1,
    }
}

fn list(n: usize) -> ElementList {
    ElementList {
        version: ListVersion(1),
        url: String::new(),
        elems: ID_ALPHABET[..n]
            .iter()
            .map(|&b| Element {
                id: ElemId(ShortId::parse(char::from(b)).unwrap()),
                role: "button".into(),
                name: format!("item {}", char::from(b)),
                state: None,
                hint: None,
            })
            .collect(),
    }
}

/// The command with each word numbered, as the router sees it.
fn numbered(t: &Transcript) -> String {
    let words: Vec<String> = t
        .words
        .iter()
        .enumerate()
        .map(|(k, w)| format!("{}:{}", k + 1, w.w))
        .collect();
    format!("Command: {}", words.join(" "))
}

const PREFIX: &str =
    "Route the command to one line. Example: \"Command: 1:turn 2:wifi 3:off\" gives \"w|off\".";

#[test]
#[ignore = "needs CAY_LLAMA_SERVER and CAY_LLAMA_MODEL"]
fn llama_server_accepts_the_generated_grammars() {
    let exe = std::env::var("CAY_LLAMA_SERVER").expect("CAY_LLAMA_SERVER");
    let model = std::env::var("CAY_LLAMA_MODEL").expect("CAY_LLAMA_MODEL");
    let child = Command::new(&exe)
        .args([
            "-m",
            &model,
            "--host",
            "127.0.0.1",
            "--port",
            &PORT.to_string(),
        ])
        .args([
            "--api-key",
            KEY,
            "-c",
            "2048",
            "-np",
            "1",
            "-t",
            "4",
            "--no-webui",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("llama-server starts");
    let _server = Server(child);
    let client = ChildClient::new(&format!("http://127.0.0.1:{PORT}"), ApiKey::new(KEY.into()))
        .expect("a loopback client");
    let started = Instant::now();
    while client.health(Duration::from_secs(2)).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "the server never got healthy"
        );
        std::thread::sleep(Duration::from_millis(250));
    }

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let set = ManifestSet::load_dir(&dir).unwrap();
    let now = LocalNow {
        utc: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        offset_s: 19_800,
    };

    // A grammar llama.cpp cannot parse is refused, so a reply below means the grammar was accepted.
    assert!(
        matches!(
            route(&client, PREFIX, "x", "root ::= ( \"a\""),
            Err(LlmError::Http { .. })
        ),
        "a broken grammar was accepted"
    );

    let route_mode = Mode::Route {
        chain: true,
        triggers: true,
    };
    let commands = [
        "turn wifi off and launch 007 on not the work account",
        "mail Rahul that I'll be late for the meeting today",
        "open the intern app in VS Code and pull the latest dev branch from origin",
        "turn bluetooth on in 30 minutes",
        "click the projects link",
    ];
    let full = list(60);
    let few = list(3);
    let mut parsed = 0;
    for command in commands {
        let t = transcript(command);
        let suffix = numbered(&t);
        for (mode, l) in [
            (route_mode, Some(&full)),
            (route_mode, None),
            (Mode::Click, Some(&few)),
            (Mode::Step { max_actions: 3 }, Some(&full)),
        ] {
            let req = Request {
                transcript: &t,
                list: l,
                mode,
                bridge: true,
                now,
            };
            let grammar = build(&set, &req);
            let reply = route(&client, PREFIX, &suffix, &grammar)
                .unwrap_or_else(|e| panic!("{mode:?}, {} bytes: {e:?}\n{grammar}", grammar.len()));
            let line = &reply.line;
            if reply.truncated {
                eprintln!("truncated: {line:?}");
                continue;
            }
            match parse_plan(line, &set, &req, PlanSource::L0) {
                Ok(_) | Err(ParseError::NoSkill) => parsed += 1,
                // The one form the grammar allows and the parser refuses.
                Err(ParseError::Fields { .. }) if backward_span(line) => {
                    eprintln!("backward span: {line:?}");
                }
                Err(e) => panic!("{line:?} under {mode:?}: {e}\n{grammar}"),
            }
            eprintln!("{mode:?} {:>5} B -> {line:?}", grammar.len());
        }
    }
    assert!(parsed > 0);

    // A rough cost of the grammar: decode time per token under the largest grammar (a 40-word
    // command and a 60-id list) and under the smallest (a click on 3 ids).
    let t = transcript(&["word"; 40].join(" "));
    let suffix = numbered(&t);
    let cost = |list: &ElementList, mode: Mode| {
        let req = Request {
            transcript: &t,
            list: Some(list),
            mode,
            bridge: true,
            now,
        };
        let grammar = build(&set, &req);
        let best = (0..3)
            .filter_map(|_| route(&client, PREFIX, &suffix, &grammar).ok()?.ms_per_token)
            .fold(f64::INFINITY, f64::min);
        (grammar.len(), best)
    };
    let (large, large_ms) = cost(&full, route_mode);
    let (small, small_ms) = cost(&few, Mode::Click);
    eprintln!(
        "decode per token: {large_ms:.1} ms under {large} B of grammar, {small_ms:.1} ms under {small} B"
    );
}
