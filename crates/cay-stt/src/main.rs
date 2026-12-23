//! The speech worker: PCM pipe, VAD, end of turn, the commit stage and IndicXlit. Never touches the network.
//!
//! This build romanises `xlit` frames with the IndicXlit files in the folder `--xlit` names, and
//! otherwise speaks the protocol only (docs/protocol-stt.md): it answers `hello`, sends heartbeats,
//! accepts audio and drops it unread, and answers every request that needs a speech engine with an
//! `error` saying none is loaded. Frames come on stdin and go out on stdout; the main thread is the
//! only stdout writer. Logs go to stderr and never hold content.
//!
//! Started with `--voice` and a folder instead, it is Cay's voice and nothing else: text in, speech out.
//!
//! Exit codes: 0 on `shutdown` or when stdin closes, 1 when stdout fails or the voice
//! can't load, 2 on a protocol error
//! the stream cannot recover from, 3 on a protocol version mismatch.

#![deny(unsafe_code)]

use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use cay_stt::proto::{
    self, ErrorCode, ErrorFrame, Frame, Heartbeat, HelloReply, Mode, ProtoError, RawFrame, Text,
    Xlit,
};
use cay_stt::rss::private_commit_kb;
use cay_stt::voice::serve::{serve, threads};
use cay_stt::xlit::Romaniser;

const HEARTBEAT_EVERY: Duration = Duration::from_secs(1);
/// Frames the reader may hold ahead of the main loop: at most about 1 MiB.
const QUEUE: usize = 16;
const NO_ENGINE: &str = "no speech engine is loaded";
const NO_XLIT: &str = "no transliteration model is loaded";
const XLIT_FAILED: &str = "the transliteration model failed";

enum Exit {
    Clean,
    Protocol,
    Version,
}

fn main() -> ExitCode {
    if let Some(folder) = folder_after("--voice") {
        let mut out = BufWriter::new(io::stdout().lock());
        return match serve(&folder, threads(), io::stdin(), &mut out) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                log(&format!("the voice stopped: {e}"));
                ExitCode::from(1)
            }
        };
    }
    let rx = match spawn_reader(io::stdin()) {
        Ok(rx) => rx,
        Err(e) => {
            log(&format!("cannot start the reader thread: {e}"));
            return ExitCode::from(1);
        }
    };
    let mut out = BufWriter::new(io::stdout().lock());
    match run(&rx, &mut out, folder_after("--xlit")) {
        Ok(Exit::Clean) => ExitCode::SUCCESS,
        Ok(Exit::Protocol) => ExitCode::from(2),
        Ok(Exit::Version) => ExitCode::from(3),
        Err(e) => {
            log(&format!("cannot write to stdout: {e}"));
            ExitCode::from(1)
        }
    }
}

/// The folder the command line names after this option.
fn folder_after(option: &str) -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == option {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

/// Reads frames on their own thread, so the main loop can wait on frames and the heartbeat timer
/// at once. It reads at most [`QUEUE`] frames ahead of the main loop; past that it stops reading,
/// and `cay.exe`'s writes wait in the pipe instead of piling up in this process.
fn spawn_reader(mut input: impl Read + Send + 'static) -> io::Result<mpsc::Receiver<Incoming>> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    thread::Builder::new()
        .name("main-reader".into())
        .spawn(move || {
            loop {
                let item = proto::read_raw(&mut input);
                let more = matches!(item, Ok(Some(_)));
                if tx.send(item).is_err() || !more {
                    break;
                }
            }
        })?;
    Ok(rx)
}

type Incoming = Result<Option<RawFrame>, ProtoError>;

fn run(
    rx: &mpsc::Receiver<Incoming>,
    out: &mut impl Write,
    xlit_folder: Option<PathBuf>,
) -> Result<Exit, ProtoError> {
    let mut hello_done = false;
    let mut romaniser = None;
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
            // Loaded here, so `ready` says whether it worked and an idle worker holds no model.
            romaniser = xlit_folder.as_deref().and_then(|dir| {
                Romaniser::load(dir)
                    .inspect_err(|e| log(&format!("no romanising: {e}")))
                    .ok()
            });
            proto::write_frame(
                out,
                &Frame::HelloReply(HelloReply {
                    v: proto::VERSION,
                    engine: hello.engine,
                    ready: romaniser.is_some(),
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
                error_about(out, ErrorCode::EngineLoad, NO_ENGINE, None, Some(u.utt))?;
            }
            Frame::UttEnd(_) => next_beat = None,
            Frame::RawText(r) => {
                error_about(out, ErrorCode::EngineLoad, NO_ENGINE, None, Some(r.utt))?;
            }
            Frame::Xlit(x) => answer_xlit(out, romaniser.as_ref(), &x)?,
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

fn answer_xlit(
    out: &mut impl Write,
    romaniser: Option<&Romaniser>,
    x: &Xlit,
) -> Result<(), ProtoError> {
    let Some(romaniser) = romaniser else {
        return error_about(out, ErrorCode::Xlit, NO_XLIT, Some(x.id), None);
    };
    match romaniser.text(x.text.as_str()) {
        Ok(text) => proto::write_frame(
            out,
            &Frame::XlitResult(Xlit {
                id: x.id,
                text: Text::new(text),
            }),
        ),
        Err(_) => error_about(out, ErrorCode::Xlit, XLIT_FAILED, Some(x.id), None),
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
    error_about(out, code, msg, None, None)
}

/// An error that ends one `xlit` request (`id`) or one utterance (`utt`).
fn error_about(
    out: &mut impl Write,
    code: ErrorCode,
    msg: &str,
    id: Option<u64>,
    utt: Option<u64>,
) -> Result<(), ProtoError> {
    proto::write_frame(
        out,
        &Frame::Error(ErrorFrame {
            code,
            msg: msg.to_owned(),
            id,
            utt,
        }),
    )
}

/// Meta lines only: frame names, type bytes, error kinds. Never content.
fn log(line: &str) {
    eprintln!("cay-stt: {line}");
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// An endless stream of `ping` frames that counts the frames it has started handing out.
    struct Endless {
        frame: Vec<u8>,
        at: usize,
        started: Arc<AtomicUsize>,
    }

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.at == 0 {
                self.started.fetch_add(1, Ordering::SeqCst);
            }
            let n = buf.len().min(self.frame.len() - self.at);
            buf[..n].copy_from_slice(&self.frame[self.at..self.at + n]);
            self.at = (self.at + n) % self.frame.len();
            Ok(n)
        }
    }

    #[test]
    fn the_reader_stops_reading_while_the_main_loop_is_busy() {
        let started = Arc::new(AtomicUsize::new(0));
        let rx = spawn_reader(Endless {
            frame: Frame::Ping.encode().unwrap(),
            at: 0,
            started: Arc::clone(&started),
        })
        .unwrap();
        // Nothing receives: an unbounded reader would read millions of frames in this time.
        thread::sleep(Duration::from_millis(300));
        let n = started.load(Ordering::SeqCst);
        assert!(n <= QUEUE + 2, "read {n} frames ahead of the main loop");
        drop(rx);
    }
}
