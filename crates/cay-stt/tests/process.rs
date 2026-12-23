//! Spawns the built worker and speaks the protocol to it over its stdin and stdout.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use cay_stt::proto::{
    self, AUDIO_SAMPLES, Engine, ErrorCode, ErrorFrame, Frame, Hello, Mode, Pcm, RawText, Threads,
    UttEnd, UttStart, VERSION, Vad, VadState, Xlit, ty,
};

struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: mpsc::Receiver<Frame>,
}

fn spawn() -> Worker {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cay-stt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cay-stt");
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("stdout");
    let (tx, frames) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(Some(raw)) = proto::read_raw(&mut stdout) {
            let frame = Frame::decode(&raw).expect("the worker sends valid frames");
            if tx.send(frame).is_err() {
                break;
            }
        }
    });
    Worker {
        child,
        stdin,
        frames,
    }
}

impl Worker {
    fn send(&mut self, frame: &Frame) {
        proto::write_frame(self.stdin.as_mut().expect("stdin open"), frame).expect("write");
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        // The worker may already have exited on a bad frame; its exit code is what we check.
        let _ = stdin.write_all(bytes).and_then(|()| stdin.flush());
    }

    fn recv(&self) -> Frame {
        self.frames
            .recv_timeout(Duration::from_secs(10))
            .expect("a frame within 10 s")
    }

    fn exit_code(mut self) -> i32 {
        drop(self.stdin.take());
        for _ in 0..200 {
            if let Some(status) = self.child.try_wait().expect("wait") {
                return status.code().expect("exit code");
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        panic!("cay-stt did not exit within 10 s");
    }
}

fn hello() -> Frame {
    Frame::Hello(Hello {
        v: VERSION,
        engine: Engine::Relay,
        threads: Threads {
            vad: 1,
            turn: 1,
            xlit: 1,
            engine: 2,
        },
        aec: true,
        hotwords: vec!["Manan".into()],
    })
}

fn started() -> Worker {
    let mut w = spawn();
    w.send(&hello());
    assert!(matches!(w.recv(), Frame::HelloReply(_)));
    w
}

fn expect_error(frame: Frame, want: ErrorCode) -> ErrorFrame {
    match frame {
        Frame::Error(e) => {
            assert_eq!(e.code, want);
            e
        }
        other => panic!("expected an error frame, got {other:?}"),
    }
}

fn expect_heartbeat(frame: Frame) {
    assert!(
        matches!(frame, Frame::Heartbeat(_)),
        "expected a heartbeat, got {frame:?}"
    );
}

#[test]
fn hello_heartbeat_audio_and_shutdown() {
    let mut w = spawn();
    w.send(&hello());
    match w.recv() {
        Frame::HelloReply(r) => {
            assert_eq!(r.v, VERSION);
            assert_eq!(r.engine, Engine::Relay);
            assert!(!r.ready, "no engine is loaded yet");
            if cfg!(windows) {
                assert!(r.rss_kb > 0);
            }
        }
        other => panic!("expected hello, got {other:?}"),
    }

    w.send(&Frame::Ping);
    expect_heartbeat(w.recv());

    w.send(&Frame::UttStart(UttStart {
        utt: 1,
        mode: Mode::Ptt,
        t0: 0,
    }));
    expect_error(w.recv(), ErrorCode::EngineLoad);
    for _ in 0..50 {
        w.send(&Frame::Audio(Pcm(Box::new([0; AUDIO_SAMPLES]))));
    }
    w.send(&Frame::UttEnd(UttEnd { utt: 1, t: 1000 }));
    // Audio and utt_end get no reply, so the next frame answers this ping.
    w.send(&Frame::Ping);
    expect_heartbeat(w.recv());

    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn unknown_types_are_skipped_and_malformed_frames_get_an_error() {
    let mut w = started();
    w.send_bytes(&[0x42, 2, 0, 0, b'{', b'}']);
    w.send_bytes(&[ty::UTT_END, 2, 0, 0, b'{', b'}']);
    expect_error(w.recv(), ErrorCode::Frame);
    w.send(&Frame::Ping);
    expect_heartbeat(w.recv());
    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn a_session_gets_a_heartbeat_every_second() {
    let mut w = started();
    w.send(&Frame::UttStart(UttStart {
        utt: 2,
        mode: Mode::Session,
        t0: 0,
    }));
    expect_error(w.recv(), ErrorCode::EngineLoad);
    expect_heartbeat(w.recv());
    expect_heartbeat(w.recv());
    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn heartbeats_stop_at_utt_end() {
    let mut w = started();
    w.send(&Frame::UttStart(UttStart {
        utt: 3,
        mode: Mode::Session,
        t0: 0,
    }));
    expect_error(w.recv(), ErrorCode::EngineLoad);
    w.send(&Frame::UttEnd(UttEnd { utt: 3, t: 10 }));
    thread::sleep(Duration::from_millis(1500));
    // A heartbeat sent after utt_end would arrive before this frame's error.
    w.send_bytes(&[ty::UTT_END, 2, 0, 0, b'{', b'}']);
    expect_error(w.recv(), ErrorCode::Frame);
    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn errors_name_the_request_or_utterance_they_end() {
    let mut w = started();
    w.send(&Frame::UttStart(UttStart {
        utt: 4,
        mode: Mode::Ptt,
        t0: 0,
    }));
    let e = expect_error(w.recv(), ErrorCode::EngineLoad);
    assert_eq!((e.id, e.utt), (None, Some(4)));
    w.send(&Frame::RawText(RawText {
        window_id: 1,
        utt: 4,
        text: "kholo".into(),
        is_final: true,
    }));
    let e = expect_error(w.recv(), ErrorCode::EngineLoad);
    assert_eq!((e.id, e.utt), (None, Some(4)));
    w.send(&Frame::Xlit(Xlit {
        id: 9,
        text: "भेज दो".into(),
    }));
    let e = expect_error(w.recv(), ErrorCode::Xlit);
    assert_eq!((e.id, e.utt), (Some(9), None));
    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn a_duplicate_hello_and_a_wrong_way_frame_get_an_error_and_are_skipped() {
    let mut w = started();
    w.send(&hello());
    let e = expect_error(w.recv(), ErrorCode::Frame);
    assert_eq!((e.id, e.utt), (None, None));
    w.send(&Frame::Vad(Vad {
        state: VadState::Speech,
        t: 1,
    }));
    expect_error(w.recv(), ErrorCode::Frame);
    w.send(&Frame::Ping);
    expect_heartbeat(w.recv());
    w.send(&Frame::Shutdown);
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn closing_stdin_is_a_clean_exit() {
    let w = started();
    assert_eq!(w.exit_code(), 0);
}

#[test]
fn a_version_mismatch_exits_with_code_3() {
    let mut w = spawn();
    let p = br#"{"v":2,"engine":"relay"}"#;
    let mut bytes = vec![ty::HELLO, u8::try_from(p.len()).unwrap(), 0, 0];
    bytes.extend_from_slice(p);
    w.send_bytes(&bytes);
    expect_error(w.recv(), ErrorCode::Version);
    assert_eq!(w.exit_code(), 3);
}

#[test]
fn a_first_frame_other_than_hello_exits_with_code_2() {
    let mut w = spawn();
    w.send(&Frame::Ping);
    expect_error(w.recv(), ErrorCode::Frame);
    assert_eq!(w.exit_code(), 2);
}

#[test]
fn an_oversized_frame_exits_with_code_2() {
    let mut w = started();
    w.send_bytes(&[ty::RAW_TEXT, 0xFF, 0xFF, 0xFF]);
    expect_error(w.recv(), ErrorCode::Frame);
    assert_eq!(w.exit_code(), 2);
}

#[test]
fn random_bytes_never_crash_the_worker() {
    // A fixed pseudo-random stream after a valid hello: whatever it decodes to, the worker
    // ends with one of its defined exit codes, never a panic.
    for seed in [0x9E37_79B9u32, 0x0BAD_F00D, 0x1234_5678, 0xDEAD_BEEF] {
        let mut w = started();
        let mut x = seed;
        let junk: Vec<u8> = (0..4096)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x.to_le_bytes()[0]
            })
            .collect();
        w.send_bytes(&junk);
        let code = w.exit_code();
        assert!(
            [0, 2, 3].contains(&code),
            "seed {seed:#x}: exit code {code}"
        );
    }
}

#[test]
fn stdout_carries_only_frames() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cay-stt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn cay-stt");
    let mut stdin = child.stdin.take().expect("stdin");
    for f in [hello(), Frame::Ping, Frame::Shutdown] {
        proto::write_frame(&mut stdin, &f).expect("write");
    }
    let mut out = Vec::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_end(&mut out)
        .expect("read");
    assert!(child.wait().expect("wait").success());
    let mut r = out.as_slice();
    let mut names = Vec::new();
    while let Some(raw) = proto::read_raw(&mut r).expect("only whole frames") {
        names.push(Frame::decode(&raw).expect("valid").name());
    }
    assert_eq!(names, ["hello", "heartbeat"]);
}

#[test]
fn a_voice_without_its_files_ends_at_once() {
    let status = Command::new(env!("CARGO_BIN_EXE_cay-stt"))
        .args(["--voice", "no such folder"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn cay-stt");
    assert_eq!(status.code(), Some(1));
}
