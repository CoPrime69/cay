//! Loads generated grammars into a real llama-server, to show its GBNF parser accepts them and that
//! what a model emits under them parses. Ignored by default: it needs a llama-server binary and a
//! GGUF model, given as CAY_LLAMA_SERVER and CAY_LLAMA_MODEL, and starts the server on 127.0.0.1.
//!
//! ```text
//! CAY_LLAMA_SERVER=<llama-server.exe> CAY_LLAMA_MODEL=<model.gguf> \
//!     cargo test -p cay-core --test llama_server -- --ignored --nocapture
//! ```

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

use cay_core::grammar::{LocalNow, Mode, ParseError, Request, build, parse_plan};
use cay_skill_api::ids::{ElemId, ID_ALPHABET, ListVersion, ShortId};
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::PlanSource;
use cay_skill_api::skill::{Element, ElementList};
use cay_skill_api::text::{Transcript, Word};

const PORT: u16 = 18_931;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Status code and body of one HTTP/1.1 request to the server.
fn http(method: &str, path: &str, body: &str) -> std::io::Result<(u16, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", PORT))?;
    s.set_read_timeout(Some(Duration::from_secs(120)))?;
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let raw = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Ok((code, body))
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The string value of the first `"key":` in a JSON body.
fn json_field(body: &str, key: &str) -> Option<String> {
    let at = body.find(&format!("\"{key}\":"))? + key.len() + 3;
    let mut chars = body[at..].trim_start().strip_prefix('"')?.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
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
            })
            .collect(),
    }
}

fn completion(prompt: &str, grammar: Option<&str>, n_predict: u32, seed: u32) -> (u16, String) {
    let grammar = grammar.map_or(String::new(), |g| {
        format!(",\"grammar\":{}", json_string(g))
    });
    let body = format!(
        "{{\"prompt\":{},\"n_predict\":{n_predict},\"temperature\":1.0,\"seed\":{seed},\
         \"cache_prompt\":false{grammar}}}",
        json_string(prompt)
    );
    http("POST", "/completion", &body).expect("the server answers")
}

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
        .args(["-c", "2048", "-np", "1", "-t", "4", "--no-webui"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("llama-server starts");
    let _server = Server(child);
    let started = Instant::now();
    while !matches!(http("GET", "/health", ""), Ok((200, _))) {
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

    // A grammar llama.cpp cannot parse is refused, so a 200 below means the grammar was accepted.
    let (code, _) = completion("x", Some("root ::= ( \"a\""), 1, 0);
    assert_ne!(code, 200, "a broken grammar was accepted");

    let route = Mode::Route {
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
    for (i, command) in commands.iter().enumerate() {
        let t = transcript(command);
        for (mode, l) in [
            (route, Some(&full)),
            (route, None),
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
            let numbered: Vec<String> = t
                .words
                .iter()
                .enumerate()
                .map(|(k, w)| format!("{}:{}", k + 1, w.w))
                .collect();
            let prompt = format!(
                "Route the command to one line.\nCommand: 1:turn 2:wifi 3:off\nLine: w|off\n\
                 Command: {}\nLine: ",
                numbered.join(" ")
            );
            for seed in 0..3 {
                let (code, body) = completion(&prompt, Some(&grammar), 48, seed + i as u32 * 10);
                assert_eq!(code, 200, "{mode:?}, {} bytes: {body}", grammar.len());
                let content = json_field(&body, "content").expect("a content field");
                if body.contains("\"stopped_limit\":true")
                    || body.contains("\"stop_type\":\"limit\"")
                {
                    eprintln!("truncated: {content:?}");
                    continue;
                }
                match parse_plan(&content, &set, &req, PlanSource::L0) {
                    Ok(_) | Err(ParseError::NoSkill) => parsed += 1,
                    // The one form the grammar allows and the parser refuses.
                    Err(ParseError::Fields { .. }) if backward_span(&content) => {
                        eprintln!("backward span: {content:?}");
                    }
                    Err(e) => panic!("{content:?} under {mode:?}: {e}\n{grammar}"),
                }
                eprintln!("{mode:?} {:>5} B -> {content:?}", grammar.len());
            }
        }
    }
    assert!(parsed > 0);

    // A rough cost of the grammar: one token with and without the largest one.
    let t = transcript(&["word"; 40].join(" "));
    let req = Request {
        transcript: &t,
        list: Some(&full),
        mode: route,
        bridge: true,
        now,
    };
    let grammar = build(&set, &req);
    let time = |g: Option<&str>| {
        let runs: Vec<Duration> = (0..5)
            .map(|k| {
                let start = Instant::now();
                let (code, _) = completion("Line: ", g, 1, k);
                assert_eq!(code, 200);
                start.elapsed()
            })
            .collect();
        *runs.iter().min().unwrap()
    };
    let (with, without) = (time(Some(&grammar)), time(None));
    eprintln!(
        "largest grammar {} B: one-token request {with:?} with it, {without:?} without",
        grammar.len()
    );
}
