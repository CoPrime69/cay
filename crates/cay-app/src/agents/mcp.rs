//! `cay.exe mcp`: the Model Context Protocol over stdin and stdout, one JSON-RPC message a line. It
//! speaks the 2026-07-28 revision, where every request names its version, and the earlier ones that
//! open with `initialize`. Nothing is kept between requests. Cancellation isn't supported: a call ends
//! by itself within about 20 seconds.

use std::io::{self, BufRead, Read, Write};
use std::path::Path;

use cay_platform::{Ipc, in_folder, read_frame, write_frame};
use serde_json::{Value, json};

use super::AGENT_PIPE;

const CURRENT: &str = "2026-07-28";
/// Newest first. All of them share what this server uses: `tools/list` and `tools/call` with text.
const EARLIER: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
/// A line longer than this ends the session.
const MAX_LINE: u64 = 1024 * 1024;
/// The tool list changes only with a new build.
const CACHE_MS: u64 = 3_600_000;

const INSTRUCTIONS: &str = "Cay does small tasks on this person's PC: open apps, switch display or \
sound output, scroll, change volume, press a key. Give one short plain command at a time, as a person \
would say it. Cay asks the person on the screen before anything that deletes, sends or can't be undone; \
you can't answer for them.";

/// Serves until stdin closes. `call` takes a tool call's params and gives whether it failed, and its text.
pub fn run(
    mut input: impl BufRead,
    mut output: impl Write,
    call: impl Fn(&Value) -> (bool, String),
) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input.by_ref().take(MAX_LINE).read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if n as u64 == MAX_LINE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        let reply = match serde_json::from_slice(&line) {
            Ok(m) => respond(&m, &call),
            Err(_) => Some(error(&Value::Null, -32700, "That isn't JSON.")),
        };
        if let Some(r) = reply {
            writeln!(output, "{r}")?;
            output.flush()?;
        }
    }
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// `None` for a notification, which gets no answer.
fn respond(m: &Value, call: &impl Fn(&Value) -> (bool, String)) -> Option<Value> {
    let id = m.get("id")?;
    let Some(method) = m["method"].as_str() else {
        return Some(error(id, -32600, "That isn't a request."));
    };
    let params = &m["params"];
    if let Some(asked) = params["_meta"].get(VERSION_KEY)
        && asked != CURRENT
    {
        let mut e = error(id, -32022, "Unsupported protocol version");
        e["error"]["data"] = json!({"supported": [CURRENT], "requested": asked});
        return Some(e);
    }
    let me = json!({"name": "cay", "version": env!("CARGO_PKG_VERSION")});
    let mut result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or_default();
            let agreed = EARLIER.iter().find(|v| **v == asked).unwrap_or(&EARLIER[0]);
            json!({
                "protocolVersion": agreed,
                "capabilities": {"tools": {}},
                "serverInfo": me,
                "instructions": INSTRUCTIONS,
            })
        }
        "server/discover" => json!({
            "supportedVersions": [CURRENT],
            "capabilities": {"tools": {}},
            "instructions": INSTRUCTIONS,
            "ttlMs": CACHE_MS,
            "cacheScope": "public",
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools(), "ttlMs": CACHE_MS, "cacheScope": "public"}),
        "tools/call" => {
            let (is_error, text) = call(params);
            json!({"content": [{"type": "text", "text": text}], "isError": is_error})
        }
        _ => return Some(error(id, -32601, "There's no such method.")),
    };
    // Earlier revisions ignore both fields.
    result["resultType"] = json!("complete");
    result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": me});
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tool(name: &str, about: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": about,
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false,
        },
    })
}

fn tools() -> Value {
    json!([
        tool(
            "run_task",
            "Run one short command on the user's PC, such as \"open notepad\", \"volume down\" or \
             \"extend my display\". Waits up to 20 seconds for it to end.",
            json!({"command": {"type": "string", "description": "One line, in plain words"}}),
            &["command"],
        ),
        tool(
            "task_status",
            "How a task you started stands.",
            json!({"task": {
                "type": "integer", "minimum": 1, "description": "The number run_task gave",
            }}),
            &["task"],
        ),
        tool(
            "stop",
            "Stop every task agents started. The user's own go on.",
            json!({}),
            &[],
        ),
        tool(
            "observe",
            "Which programs are open and which is in front, whether Cay waits for the user, and \
             whether Preview only is on. No window titles and nothing from the screen.",
            json!({}),
            &[],
        ),
        tool(
            "preview_only",
            "Turn Preview only on: Cay then says what it would do and does nothing. Only the user \
             can turn it off.",
            json!({}),
            &[],
        ),
    ])
}

/// Passes one call to the running Cay, if what holds the pipe is from this program's own folder.
pub fn relay(ipc: &dyn Ipc, folder: &Path, params: &Value) -> (bool, String) {
    let asked = || {
        let mut conn = ipc.connect(AGENT_PIPE).ok()?;
        let image = ipc.client_image(&conn).ok()?;
        if !in_folder(&image, folder) {
            return None;
        }
        write_frame(&mut conn.writer, params.to_string().as_bytes()).ok()?;
        let frame = read_frame(&mut conn.reader).ok()??;
        serde_json::from_slice::<Value>(&frame).ok()
    };
    match asked() {
        Some(v) => (
            v["error"] != false,
            v["text"].as_str().unwrap_or_default().to_owned(),
        ),
        None => (
            true,
            "I can't reach Cay. Ask the user to open Cay and turn on \"Let coding agents use Cay\" \
             in its tray menu."
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &str) -> Vec<Value> {
        let mut out = Vec::new();
        run(input.as_bytes(), &mut out, |p| {
            (false, p["name"].to_string())
        })
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        out.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn talk(said: &[Value]) -> Vec<Value> {
        lines(&said.iter().map(|l| format!("{l}\n")).collect::<String>())
    }

    #[test]
    fn an_earlier_client_shakes_hands_lists_and_calls() {
        let got = talk(&[
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                   "params": {"protocolVersion": "2025-06-18", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {"name": "stop"}}),
        ]);
        assert_eq!(got.len(), 3, "a notification gets no answer");
        assert_eq!(got[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(got[1]["result"]["tools"].as_array().unwrap().len(), 5);
        assert_eq!(got[2]["id"], "a");
        assert_eq!(got[2]["result"]["content"][0]["text"], "\"stop\"");
    }

    #[test]
    fn a_current_client_needs_no_handshake() {
        let meta = |v: &str| json!({"_meta": {VERSION_KEY: v}});
        let got = talk(&[
            json!({"id": 1, "method": "server/discover", "params": meta(CURRENT)}),
            json!({"id": 2, "method": "tools/list", "params": meta("1900-01-01")}),
        ]);
        assert_eq!(got[0]["result"]["supportedVersions"][0], CURRENT);
        assert_eq!(got[0]["result"]["resultType"], "complete");
        assert_eq!(got[1]["error"]["code"], -32022);
        assert_eq!(got[1]["error"]["data"]["requested"], "1900-01-01");
    }

    #[test]
    fn bad_lines_get_an_error_and_the_session_goes_on() {
        let got = lines("{oops\n\n{\"id\":1,\"method\":\"nope\"}\n{\"id\":2}\n");
        let codes: Vec<i64> = got
            .iter()
            .map(|r| r["error"]["code"].as_i64().unwrap())
            .collect();
        assert_eq!(codes, [-32700, -32601, -32600]);
    }
}
