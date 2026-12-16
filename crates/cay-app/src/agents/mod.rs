//! Coding agents that speak the Model Context Protocol (MCP) and run on this PC. An agent starts
//! `cay.exe mcp`, which passes each tool call over a local pipe to the running Cay; nothing listens on
//! the network. Off until the user turns it on. An agent only asks: what it asks for passes the same
//! gates as the user's words, only the user answers cards, and it never gets window titles or anything
//! else from the screen.

pub mod mcp;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{Acl, Conn, Platform, in_folder, read_frame, write_frame};
use crossbeam_channel::{Sender, bounded, select};
use serde_json::{Value, json};

/// The pipe agents' calls arrive on, apart from the browser bridge's.
pub const AGENT_PIPE: &str = "cay-agents";
/// A command longer than this is no command.
const MAX_COMMAND: usize = 500;
/// How long `run_task` waits for the end before it answers "still running".
const WAIT_FOR_END: Duration = Duration::from_secs(20);
const LOOK_AGAIN: Duration = Duration::from_millis(150);
/// Calls answered at once; more are turned away.
const MAX_CALLS: usize = 8;

/// What an agent may ask the coordinator.
#[derive(Clone, PartialEq, Eq)]
pub enum Ask {
    Run(String),
    Status(u32),
    /// Ends every task agents started, and none of the user's.
    Stop,
    Observe,
    /// Turns Preview only on. Only the user turns it off.
    Preview,
}

/// How an agent's task stands. It can hold the user's text, so it has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub enum Stand {
    Running,
    /// A card waits for the user.
    AsksUser,
    Done(String),
    Failed(String),
}

pub enum Answer {
    Task(u32, Stand),
    Stopped(usize),
    Seen {
        front: Option<String>,
        programs: Vec<String>,
        card_waiting: bool,
        preview: bool,
    },
    PreviewOn,
    No(&'static str),
}

/// One question and where its answer goes.
pub struct Asked {
    pub ask: Ask,
    pub reply: Sender<Answer>,
}

/// Listens until it is dropped.
pub struct Server {
    _stop: Sender<()>,
}

/// Starts listening for `cay.exe mcp` from this install's own folder. `None` if the pipe is taken.
pub fn serve(platform: Arc<Platform>, folder: PathBuf, to_coord: Sender<Asked>) -> Option<Server> {
    let listener = platform.ipc.listen(AGENT_PIPE, Acl::CurrentUser).ok()?;
    let (stop, stopped) = bounded::<()>(0);
    let calls = Arc::new(AtomicUsize::new(0));
    thread::Builder::new()
        .name("agents".into())
        .spawn(move || {
            // Whole, or only its `incoming` would move here and the pipe would close.
            let listener = listener;
            loop {
                let conn = select! {
                    recv(stopped) -> _ => break,
                    recv(listener.incoming) -> c => match c {
                        Ok(c) => c,
                        Err(_) => break,
                    },
                };
                // Anything else of the same user has to come through `cay.exe mcp`.
                let ours = platform
                    .ipc
                    .client_image(&conn)
                    .is_ok_and(|image| in_folder(&image, &folder));
                if !ours || calls.load(Ordering::Relaxed) >= MAX_CALLS {
                    continue;
                }
                calls.fetch_add(1, Ordering::Relaxed);
                let (to_coord, open) = (to_coord.clone(), calls.clone());
                let spawned = thread::Builder::new()
                    .name("agent-call".into())
                    .spawn(move || {
                        answer_call(conn, &to_coord);
                        open.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    calls.fetch_sub(1, Ordering::Relaxed);
                }
            }
        })
        .ok()?;
    Some(Server { _stop: stop })
}

/// One connection is one call.
fn answer_call(mut conn: Conn, to_coord: &Sender<Asked>) {
    let Ok(Some(frame)) = read_frame(&mut conn.reader) else {
        return;
    };
    let asked = serde_json::from_slice(&frame).ok().and_then(|v| parse(&v));
    let out = match asked {
        Some(ask) => to_json(call(ask, to_coord)),
        None => failed("Unknown tool, or its arguments are wrong."),
    };
    let _ = write_frame(&mut conn.writer, out.to_string().as_bytes());
}

fn call(ask: Ask, to_coord: &Sender<Asked>) -> Answer {
    let waits = matches!(ask, Ask::Run(_));
    let mut answer = put(ask, to_coord);
    let until = Instant::now() + WAIT_FOR_END;
    while let Answer::Task(id, Stand::Running) = answer {
        if !waits || Instant::now() >= until {
            break;
        }
        thread::sleep(LOOK_AGAIN);
        answer = put(Ask::Status(id), to_coord);
    }
    answer
}

fn put(ask: Ask, to_coord: &Sender<Asked>) -> Answer {
    let (reply, rx) = bounded(1);
    let _ = to_coord.send(Asked { ask, reply });
    rx.recv().unwrap_or(Answer::No("Cay is closing."))
}

fn parse(v: &Value) -> Option<Ask> {
    let args = &v["arguments"];
    Some(match v["name"].as_str()? {
        "run_task" => {
            let text = args["command"].as_str()?.trim();
            // One line, as a person would type it.
            let fits = !text.is_empty() && text.len() <= MAX_COMMAND;
            if !fits || text.chars().any(char::is_control) {
                return None;
            }
            Ask::Run(text.to_owned())
        }
        "task_status" => Ask::Status(u32::try_from(args["task"].as_u64()?).ok()?),
        "stop" => Ask::Stop,
        "observe" => Ask::Observe,
        "preview_only" => Ask::Preview,
        _ => return None,
    })
}

fn failed(why: &str) -> Value {
    json!({"error": true, "text": why})
}

fn to_json(a: Answer) -> Value {
    let text = match a {
        Answer::No(why) => return failed(why),
        Answer::Task(_, Stand::Failed(why)) => return failed(&why),
        Answer::Task(id, Stand::Done(line)) => format!("Task {id} is done: {line}"),
        Answer::Task(id, Stand::Running) => {
            format!("Task {id} is still running. Ask task_status for it.")
        }
        Answer::Task(id, Stand::AsksUser) => format!(
            "Task {id} waits for the user to answer Cay on the screen. Only they can. Tell them, then ask task_status."
        ),
        Answer::Stopped(n) => format!("Stopped {n} of the tasks agents started."),
        Answer::PreviewOn => "Preview only is on: Cay says what it would do and does nothing. \
                              Only the user can turn it off."
            .to_owned(),
        Answer::Seen {
            front,
            programs,
            card_waiting,
            preview,
        } => json!({
            "in_front": front,
            "open_programs": programs,
            "waiting_for_user": card_waiting,
            "preview_only": preview,
        })
        .to_string(),
    };
    json!({"error": false, "text": text})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(name: &str, args: Value) -> Option<Ask> {
        parse(&json!({"name": name, "arguments": args}))
    }

    #[test]
    fn only_known_tools_with_whole_arguments_are_read() {
        let run = |c: &str| ask("run_task", json!({"command": c}));
        assert!(run(" volume up ") == Some(Ask::Run("volume up".into())));
        assert!(ask("task_status", json!({"task": 3})) == Some(Ask::Status(3)));
        for no in [
            run(""),
            run("open notepad\nsend it"),
            run(&"a".repeat(MAX_COMMAND + 1)),
            ask("run_task", json!({})),
            ask("task_status", json!({"task": -1})),
            ask("confirm", json!({})),
        ] {
            assert!(no.is_none());
        }
    }

    #[test]
    fn a_refusal_and_a_failed_task_are_errors() {
        for (a, error) in [
            (Answer::No("no"), true),
            (Answer::Task(1, Stand::Failed("x".into())), true),
            (Answer::Task(1, Stand::AsksUser), false),
            (Answer::Stopped(0), false),
        ] {
            assert_eq!(to_json(a)["error"], error);
        }
    }
}
