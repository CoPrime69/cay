//! The speech worker: PCM pipe, VAD, end of turn, the commit stage and IndicXlit. Never touches the network.
//!
//! This build speaks the protocol only (docs/protocol-stt.md): it answers `hello`, sends
//! heartbeats, accepts audio and drops it unread, and answers every request that needs a speech
//! engine with an `error` saying none is loaded. Frames come on stdin and go out on stdout; the
//! main thread is the only stdout writer. Logs go to stderr and never hold content.
//!
//! Exit codes: 0 on `shutdown` or when stdin closes, 1 when stdout fails, 2 on a protocol error
//! the stream cannot recover from, 3 on a protocol version mismatch.

use std::io::{self, BufWriter, Write};
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use cay_stt::proto::{
    self, ErrorCode, ErrorFrame, Frame, Heartbeat, HelloReply, Mode, ProtoError, RawFrame,
};
use cay_stt::rss::private_commit_kb;

const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);
const NO_ENGINE: &str = "no speech engine is loaded";
const NO_XLIT: &str = "no transliteration model is loaded";

enum Exit {
    Clean,
    Protocol,
    Version,
}

fn main() -> ExitCode {
    let (tx, rx) = mpsc::channel();
    let reader = thread::Builder::new()
        .name("main-reader".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            loop {
                let item = proto::read_raw(&mut stdin);
                let more = matches!(item, Ok(Some(_)));
                if tx.send(item).is_err() || !more {
                    break;
                }
            }
        });
    if let Err(e) = reader {
        log(&format!("cannot start the reader thread: {e}"));
        return ExitCode::from(1);
    }
    let mut out = BufWriter::new(io::stdout().lock());
    match run(&rx, &mut out) {
        Ok(Exit::Clean) => ExitCode::SUCCESS,
        Ok(Exit::Protocol) => ExitCode::from(2),
        Ok(Exit::Version) => ExitCode::from(3),
        Err(e) => {
            log(&format!("cannot write to stdout: {e}"));
            ExitCode::from(1)
        }
    }
}

type Incoming = Result<Option<RawFrame>, ProtoError>;

fn run(rx: &mpsc::Receiver<Incoming>, out: &mut impl Write) -> Result<Exit, ProtoError> {
    let mut hello_done = false;
    // Set while a session-mode utterance is open: when the next heartbeat is due.
    let mut next_beat: Option<Instant> = None;
    loop {
        let item = match next_beat {
            Some(due) => match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(item) => item,
                Err(RecvTimeoutError::Timeout) => {
                    proto::write_frame(out, &heartbeat())?;
                    next_beat = Some(due + HEARTBEAT_EVERY);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(Exit::Clean),
            },
            None => match rx.recv() {
                Ok(item) => item,
                Err(_) => return Ok(Exit::Clean),
            },
        };
        let raw = match item {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(Exit::Clean),
            Err(e) => {
                // The framing itself is broken, so nothing after this can be trusted.
                log(&format!("stopping: {e}"));
                error(out, ErrorCode::Frame, "unreadable frame; stopping")?;
                return Ok(Exit::Protocol);
            }
        };
        let frame = match Frame::decode(&raw) {
            Ok(frame) => frame,
            Err(ProtoError::UnknownType(t)) => {
                log(&format!("skipped a frame of unknown type {t:#04x}"));
                continue;
            }
            Err(e @ ProtoError::Version { .. }) => {
                log(&format!("stopping: {e}"));
                error(out, ErrorCode::Version, "protocol version mismatch")?;
                return Ok(Exit::Version);
            }
            Err(e) if !hello_done => {
                log(&format!("stopping: {e} before hello"));
                error(out, ErrorCode::Frame, "malformed hello")?;
                return Ok(Exit::Protocol);
            }
            Err(e) => {
                log(&format!("skipped a frame: {e}"));
                error(out, ErrorCode::Frame, "malformed frame skipped")?;
                continue;
            }
        };
        if !hello_done {
            let Frame::Hello(hello) = frame else {
                log(&format!(
                    "stopping: the first frame was {}, not hello",
                    frame.name()
                ));
                error(out, ErrorCode::Frame, "the first frame must be hello")?;
                return Ok(Exit::Protocol);
            };
            proto::write_frame(
                out,
                &Frame::HelloReply(HelloReply {
                    v: proto::VERSION,
                    engine: hello.engine,
                    ready: false,
                    rss_kb: private_commit_kb().unwrap_or(0),
                }),
            )?;
            hello_done = true;
            continue;
        }
        match frame {
            Frame::Hello(_) => error(out, ErrorCode::Frame, "duplicate hello ignored")?,
            // Accepted and dropped: no engine reads audio yet, and audio is never stored.
            Frame::Audio(_) => {}
            Frame::UttStart(u) => {
                next_beat = match u.mode {
                    Mode::Session => Some(Instant::now() + HEARTBEAT_EVERY),
                    Mode::Ptt => None,
                };
                error(out, ErrorCode::EngineLoad, NO_ENGINE)?;
            }
            Frame::UttEnd(_) => next_beat = None,
            Frame::RawText(_) => error(out, ErrorCode::EngineLoad, NO_ENGINE)?,
            Frame::Xlit(_) => error(out, ErrorCode::Xlit, NO_XLIT)?,
            Frame::Ping => proto::write_frame(out, &heartbeat())?,
            Frame::Shutdown => return Ok(Exit::Clean),
            Frame::HelloReply(_)
            | Frame::Vad(_)
            | Frame::Eot(_)
            | Frame::Window(_)
            | Frame::Partial(_)
            | Frame::Final(_)
            | Frame::XlitResult(_)
            | Frame::Heartbeat(_)
            | Frame::Error(_) => {
                log(&format!(
                    "skipped {}: it travels the other way",
                    frame.name()
                ));
                error(
                    out,
                    ErrorCode::Frame,
                    "frame for the wrong direction skipped",
                )?;
            }
        }
    }
}

fn heartbeat() -> Frame {
    // CPU load is not measured until an engine runs here.
    Frame::Heartbeat(Heartbeat {
        load: 0.0,
        rss: private_commit_kb().unwrap_or(0),
    })
}

fn error(out: &mut impl Write, code: ErrorCode, msg: &str) -> Result<(), ProtoError> {
    proto::write_frame(
        out,
        &Frame::Error(ErrorFrame {
            code,
            msg: msg.to_owned(),
        }),
    )
}

/// Meta lines only: frame names, type bytes, error kinds. Never content.
fn log(line: &str) {
    eprintln!("cay-stt: {line}");
}
