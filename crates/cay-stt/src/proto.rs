//! The pipe protocol between `cay.exe` and `cay-stt` (docs/protocol-stt.md).
//!
//! This file exists twice on purpose, as `cay-core::speech::proto` and as `cay-stt`'s `proto`
//! module, so that `cay-stt` depends on no workspace crate. The two copies are the same byte for
//! byte (a test checks it), and both are checked against `evals/stt-frames.jsonl`; change both
//! and the fixture together.
//!
//! Every frame is a 1-byte type, a 3-byte little-endian payload length, then the payload. Audio
//! payloads are exactly 640 bytes of 16 kHz mono i16; every other payload is compact UTF-8 JSON
//! of at most [`MAX_JSON_PAYLOAD`] bytes, in canonical form: fields in the order the structs
//! below declare them, no whitespace, absent optional fields left out. Lengths are checked
//! before any payload is read, every field is validated on encode, and decode accepts a payload
//! only if it re-encodes to the same bytes.
//!
//! Text a user said or a model wrote is wrapped in [`Text`], whose `Debug` prints only its
//! length, and no error carries payload content, so neither can reach a log.

use std::fmt;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// The protocol version carried in `hello` both ways.
pub const VERSION: u32 = 1;
/// Type byte plus the 3-byte length.
pub const HEADER_LEN: usize = 4;
/// Samples in one audio frame: 20 ms at 16 kHz mono.
pub const AUDIO_SAMPLES: usize = 320;
/// Bytes in one audio payload.
pub const AUDIO_BYTES: usize = AUDIO_SAMPLES * 2;
/// The largest JSON payload either side accepts or sends.
pub const MAX_JSON_PAYLOAD: usize = 64 * 1024;
/// The longest audio span a `window` may name (25 s).
pub const MAX_WINDOW_MS: u64 = 25_000;
/// The most hotwords one `hello` may carry.
pub const MAX_HOTWORDS: usize = 512;
/// The longest hotword, in bytes.
pub const MAX_HOTWORD_BYTES: usize = 64;
/// The most threads `hello` may ask for per stage.
pub const MAX_THREADS: u8 = 16;
/// The longest `error` message, in bytes.
pub const MAX_ERROR_MSG_BYTES: usize = 256;

/// Type bytes. `0x0_` frames go to `cay-stt`, `0x8_` frames come from it.
pub mod ty {
    pub const HELLO: u8 = 0x01;
    pub const AUDIO: u8 = 0x02;
    pub const UTT_START: u8 = 0x03;
    pub const UTT_END: u8 = 0x04;
    pub const RAW_TEXT: u8 = 0x05;
    pub const XLIT: u8 = 0x06;
    pub const SHUTDOWN: u8 = 0x07;
    pub const PING: u8 = 0x08;
    pub const HELLO_REPLY: u8 = 0x81;
    pub const VAD: u8 = 0x82;
    pub const EOT: u8 = 0x83;
    pub const WINDOW: u8 = 0x84;
    pub const PARTIAL: u8 = 0x85;
    pub const FINAL: u8 = 0x86;
    pub const XLIT_RESULT: u8 = 0x87;
    pub const HEARTBEAT: u8 = 0x88;
    pub const ERROR: u8 = 0x8F;

    /// Every type byte the protocol defines.
    pub const ALL: [u8; 17] = [
        HELLO,
        AUDIO,
        UTT_START,
        UTT_END,
        RAW_TEXT,
        XLIT,
        SHUTDOWN,
        PING,
        HELLO_REPLY,
        VAD,
        EOT,
        WINDOW,
        PARTIAL,
        FINAL,
        XLIT_RESULT,
        HEARTBEAT,
        ERROR,
    ];
}

/// Type bytes of the voice, which is `cay-stt` started with `--voice` as a process of its own. It speaks
/// only these, in the same framing, and each payload is plain bytes.
pub mod voice {
    /// To the voice: one of the moods below, then the line as UTF-8. It takes the place of any line before
    /// it, and an empty line only ends that one.
    pub const SAY: u8 = 0x10;
    /// From the voice, once: it is loaded.
    pub const READY: u8 = 0x90;
    /// From the voice: the next piece of the line, 24 kHz mono i16 little-endian.
    pub const SOUND: u8 = 0x91;
    /// From the voice, once for each `SAY` in order: nothing more comes of it.
    pub const SAID: u8 = 0x92;

    pub const PLAIN: u8 = 0;
    pub const HAPPY: u8 = 1;
    pub const SOFT: u8 = 2;

    pub const RATE: u32 = 24_000;
}

/// Why a frame could not be read, decoded or encoded. Never carries payload content.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("pipe I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("the pipe closed inside a frame")]
    Truncated,
    #[error("frame type {0:#04x} is not defined")]
    UnknownType(u8),
    #[error("frame type {ty:#04x} with a {len}-byte payload is outside its size limit")]
    BadLength { ty: u8, len: usize },
    #[error("malformed {name} payload ({category} error at column {column})")]
    Json {
        name: &'static str,
        category: &'static str,
        column: usize,
    },
    #[error("invalid {field} in {name}")]
    Invalid {
        name: &'static str,
        field: &'static str,
    },
    #[error("{name} payload is not in canonical form")]
    NotCanonical { name: &'static str },
    #[error("protocol version {got} is not {VERSION}")]
    Version { got: u64 },
}

/// Content text: what the user said, a model wrote or an alias name. `Debug` shows only the
/// length, and there is no `Display`, so the text cannot be formatted into a log by accident.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Text(String);

impl Text {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes redacted>", self.0.len())
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for Text {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// One 20 ms audio frame. `Debug` shows no samples.
#[derive(Clone, PartialEq, Eq)]
pub struct Pcm(pub Box<[i16; AUDIO_SAMPLES]>);

impl fmt::Debug for Pcm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pcm(<{AUDIO_SAMPLES} samples>)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// `cay.exe` decodes with Srota in its own `llama-server` child and relays the raw text.
    Relay,
    /// English-only mode: Moonshine on the CPU inside `cay-stt`.
    Moonshine,
}

/// How an utterance is captured: the wire form of `cay-core`'s `memory::InputMode`, less `Typed`.
/// It is a type of its own because `cay-stt` depends on no workspace crate; `cay.exe` maps
/// `InputMode` to it where it sends `utt_start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Ptt,
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VadState {
    Speech,
    Silence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Complete,
    Incomplete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Partial,
    Final,
    Cap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    EngineLoad,
    Ort,
    Frame,
    Version,
    Xlit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Threads {
    pub vad: u8,
    pub turn: u8,
    pub xlit: u8,
    pub engine: u8,
}

/// `hello` from `cay.exe`, the first frame it sends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u32,
    pub engine: Engine,
    pub threads: Threads,
    pub aec: bool,
    pub hotwords: Vec<Text>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UttStart {
    pub utt: u64,
    pub mode: Mode,
    pub t0: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UttEnd {
    pub utt: u64,
    pub t: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawText {
    pub window_id: u64,
    pub utt: u64,
    pub text: Text,
    pub is_final: bool,
}

/// `xlit` (to `cay-stt`) and `xlit_result` (from it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Xlit {
    pub id: u64,
    pub text: Text,
}

/// The `{}` payload of `shutdown` and `ping`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

/// `hello` from `cay-stt`, its answer to `cay.exe`'s `hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelloReply {
    pub v: u32,
    pub engine: Engine,
    pub ready: bool,
    pub rss_kb: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vad {
    pub state: VadState,
    pub t: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Eot {
    pub utt: u64,
    pub verdict: Verdict,
    /// Smart Turn's probability that the turn is complete, 0 to 1.
    pub p: f64,
    pub t: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub window_id: u64,
    pub utt: u64,
    pub from_t: u64,
    pub to_t: u64,
    pub forced_prefix: Text,
    pub kind: WindowKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Partial {
    pub window_id: u64,
    pub utt: u64,
    pub committed: Text,
    pub tail: Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Word {
    pub w: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t0: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t1: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Final {
    pub utt: u64,
    pub text: Text,
    pub words: Vec<Word>,
    /// Share of the words in Latin script, 0 to 1.
    pub script_share: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heartbeat {
    /// `cay-stt`'s share of the machine's CPU time since the last heartbeat, 0 to 1.
    pub load: f64,
    /// Private commit in KiB.
    pub rss: u64,
}

/// `error` from `cay-stt`. `msg` is Cay's own wording and never holds content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorFrame {
    pub code: ErrorCode,
    pub msg: String,
    /// The `xlit` request this error answers, when it answers one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    /// The utterance this error ends, when it ends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utt: Option<u64>,
}

/// Every frame either side can send.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Hello(Hello),
    Audio(Pcm),
    UttStart(UttStart),
    UttEnd(UttEnd),
    RawText(RawText),
    Xlit(Xlit),
    Shutdown,
    Ping,
    HelloReply(HelloReply),
    Vad(Vad),
    Eot(Eot),
    Window(Window),
    Partial(Partial),
    Final(Final),
    XlitResult(Xlit),
    Heartbeat(Heartbeat),
    Error(ErrorFrame),
}

/// A frame as read off the pipe: its type byte and payload, not yet decoded. `Debug` shows only
/// the payload's length.
#[derive(Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub ty: u8,
    pub payload: Vec<u8>,
}

impl fmt::Debug for RawFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RawFrame({:#04x}, <{} bytes>)",
            self.ty,
            self.payload.len()
        )
    }
}

/// The wire name of a type byte, or `None` if the protocol does not define it.
pub fn name_of(ty: u8) -> Option<&'static str> {
    Some(match ty {
        ty::HELLO | ty::HELLO_REPLY => "hello",
        ty::AUDIO => "audio",
        ty::UTT_START => "utt_start",
        ty::UTT_END => "utt_end",
        ty::RAW_TEXT => "raw_text",
        ty::XLIT => "xlit",
        ty::SHUTDOWN => "shutdown",
        ty::PING => "ping",
        ty::VAD => "vad",
        ty::EOT => "eot",
        ty::WINDOW => "window",
        ty::PARTIAL => "partial",
        ty::FINAL => "final",
        ty::XLIT_RESULT => "xlit_result",
        ty::HEARTBEAT => "heartbeat",
        ty::ERROR => "error",
        _ => return None,
    })
}

/// True for frames `cay.exe` sends to `cay-stt`, false for frames `cay-stt` sends.
pub fn is_to_stt(ty: u8) -> bool {
    ty & 0x80 == 0
}

/// The size limit for a type byte's payload: audio is exact, everything else is a maximum.
fn length_ok(ty: u8, len: usize) -> bool {
    if ty == ty::AUDIO {
        len == AUDIO_BYTES
    } else {
        len <= MAX_JSON_PAYLOAD
    }
}

/// Reads one frame. `Ok(None)` is a clean end of stream at a frame boundary. The length is
/// checked against the type's limit before the payload is read, so an oversized frame never
/// allocates. Frames of an undefined type are returned as read (within the JSON limit) so the
/// caller can log and skip them.
pub fn read_raw(r: &mut impl Read) -> Result<Option<RawFrame>, ProtoError> {
    let mut header = [0u8; HEADER_LEN];
    loop {
        match r.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    read_exact(r, &mut header[1..])?;
    let ty = header[0];
    let len = usize::from(header[1]) | usize::from(header[2]) << 8 | usize::from(header[3]) << 16;
    if !length_ok(ty, len) {
        return Err(ProtoError::BadLength { ty, len });
    }
    let mut payload = vec![0u8; len];
    read_exact(r, &mut payload)?;
    Ok(Some(RawFrame { ty, payload }))
}

fn read_exact(r: &mut impl Read, buf: &mut [u8]) -> Result<(), ProtoError> {
    r.read_exact(buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtoError::Truncated,
        _ => ProtoError::Io(e),
    })
}

/// Writes one frame of plain bytes, then flushes. One over the limit is refused.
pub fn write_raw(w: &mut impl Write, ty: u8, payload: &[u8]) -> Result<(), ProtoError> {
    let len = payload.len();
    if !length_ok(ty, len) {
        return Err(ProtoError::BadLength { ty, len });
    }
    let bytes = len.to_le_bytes();
    w.write_all(&[ty, bytes[0], bytes[1], bytes[2]])?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

/// Encodes and writes one frame, then flushes.
pub fn write_frame(w: &mut impl Write, frame: &Frame) -> Result<(), ProtoError> {
    w.write_all(&frame.encode()?)?;
    w.flush()?;
    Ok(())
}

impl Frame {
    pub fn ty(&self) -> u8 {
        match self {
            Frame::Hello(_) => ty::HELLO,
            Frame::Audio(_) => ty::AUDIO,
            Frame::UttStart(_) => ty::UTT_START,
            Frame::UttEnd(_) => ty::UTT_END,
            Frame::RawText(_) => ty::RAW_TEXT,
            Frame::Xlit(_) => ty::XLIT,
            Frame::Shutdown => ty::SHUTDOWN,
            Frame::Ping => ty::PING,
            Frame::HelloReply(_) => ty::HELLO_REPLY,
            Frame::Vad(_) => ty::VAD,
            Frame::Eot(_) => ty::EOT,
            Frame::Window(_) => ty::WINDOW,
            Frame::Partial(_) => ty::PARTIAL,
            Frame::Final(_) => ty::FINAL,
            Frame::XlitResult(_) => ty::XLIT_RESULT,
            Frame::Heartbeat(_) => ty::HEARTBEAT,
            Frame::Error(_) => ty::ERROR,
        }
    }

    pub fn name(&self) -> &'static str {
        name_of(self.ty()).unwrap_or("unknown")
    }

    /// Decodes and validates a payload read by [`read_raw`].
    pub fn decode(raw: &RawFrame) -> Result<Frame, ProtoError> {
        let p = raw.payload.as_slice();
        if !length_ok(raw.ty, p.len()) {
            return Err(ProtoError::BadLength {
                ty: raw.ty,
                len: p.len(),
            });
        }
        let frame = match raw.ty {
            ty::HELLO => {
                check_version(p)?;
                Frame::Hello(json("hello", p)?)
            }
            ty::AUDIO => {
                let mut pcm = Box::new([0i16; AUDIO_SAMPLES]);
                let (pairs, _) = p.as_chunks::<2>();
                for (s, b) in pcm.iter_mut().zip(pairs) {
                    *s = i16::from_le_bytes(*b);
                }
                Frame::Audio(Pcm(pcm))
            }
            ty::UTT_START => Frame::UttStart(json("utt_start", p)?),
            ty::UTT_END => Frame::UttEnd(json("utt_end", p)?),
            ty::RAW_TEXT => Frame::RawText(json("raw_text", p)?),
            ty::XLIT => Frame::Xlit(json("xlit", p)?),
            ty::SHUTDOWN => {
                let Empty {} = json("shutdown", p)?;
                Frame::Shutdown
            }
            ty::PING => {
                let Empty {} = json("ping", p)?;
                Frame::Ping
            }
            ty::HELLO_REPLY => {
                check_version(p)?;
                Frame::HelloReply(json("hello", p)?)
            }
            ty::VAD => Frame::Vad(json("vad", p)?),
            ty::EOT => Frame::Eot(json("eot", p)?),
            ty::WINDOW => Frame::Window(json("window", p)?),
            ty::PARTIAL => Frame::Partial(json("partial", p)?),
            ty::FINAL => Frame::Final(json("final", p)?),
            ty::XLIT_RESULT => Frame::XlitResult(json("xlit_result", p)?),
            ty::HEARTBEAT => Frame::Heartbeat(json("heartbeat", p)?),
            ty::ERROR => Frame::Error(json("error", p)?),
            other => return Err(ProtoError::UnknownType(other)),
        };
        // One frame has exactly one byte form: this rejects what serde alone would let through
        // (an array for an object, `null` for an absent field, extra whitespace, other key
        // orders), so both implementations agree on every frame they accept.
        if raw.ty != ty::AUDIO && frame.encode()?[HEADER_LEN..] != *p {
            return Err(ProtoError::NotCanonical { name: frame.name() });
        }
        Ok(frame)
    }

    /// Validates the frame and encodes it with its header.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        self.validate()?;
        let payload = match self {
            Frame::Audio(Pcm(pcm)) => pcm.iter().flat_map(|s| s.to_le_bytes()).collect(),
            Frame::Hello(x) => to_json(x),
            Frame::UttStart(x) => to_json(x),
            Frame::UttEnd(x) => to_json(x),
            Frame::RawText(x) => to_json(x),
            Frame::Xlit(x) | Frame::XlitResult(x) => to_json(x),
            Frame::Shutdown | Frame::Ping => to_json(&Empty {}),
            Frame::HelloReply(x) => to_json(x),
            Frame::Vad(x) => to_json(x),
            Frame::Eot(x) => to_json(x),
            Frame::Window(x) => to_json(x),
            Frame::Partial(x) => to_json(x),
            Frame::Final(x) => to_json(x),
            Frame::Heartbeat(x) => to_json(x),
            Frame::Error(x) => to_json(x),
        };
        let ty = self.ty();
        if !length_ok(ty, payload.len()) {
            return Err(ProtoError::BadLength {
                ty,
                len: payload.len(),
            });
        }
        let len = payload.len().to_le_bytes();
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(&[ty, len[0], len[1], len[2]]);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// The field rules JSON types alone cannot express.
    fn validate(&self) -> Result<(), ProtoError> {
        let name = self.name();
        let check = |ok: bool, field: &'static str| {
            if ok {
                Ok(())
            } else {
                Err(ProtoError::Invalid { name, field })
            }
        };
        match self {
            Frame::Hello(h) => {
                check(h.v == VERSION, "v")?;
                let t = h.threads;
                check(
                    [t.vad, t.turn, t.xlit, t.engine]
                        .iter()
                        .all(|n| (1..=MAX_THREADS).contains(n)),
                    "threads",
                )?;
                check(h.hotwords.len() <= MAX_HOTWORDS, "hotwords")?;
                check(
                    h.hotwords.iter().all(|w| {
                        let w = w.as_str();
                        !w.is_empty()
                            && w.len() <= MAX_HOTWORD_BYTES
                            && !w.chars().any(char::is_control)
                    }),
                    "hotwords",
                )
            }
            Frame::HelloReply(h) => check(h.v == VERSION, "v"),
            Frame::Eot(e) => check(unit(e.p), "p"),
            Frame::Window(w) => check(
                w.from_t <= w.to_t && w.to_t - w.from_t <= MAX_WINDOW_MS,
                "from_t/to_t",
            ),
            Frame::Final(f) => {
                check(unit(f.script_share), "script_share")?;
                check(
                    f.words.iter().all(|w| {
                        !w.w.as_str().is_empty()
                            && match (w.t0, w.t1) {
                                (Some(a), Some(b)) => a <= b,
                                _ => true,
                            }
                    }),
                    "words",
                )
            }
            Frame::Heartbeat(h) => check(unit(h.load), "load"),
            Frame::Error(e) => check(e.msg.len() <= MAX_ERROR_MSG_BYTES, "msg"),
            Frame::Audio(_)
            | Frame::UttStart(_)
            | Frame::UttEnd(_)
            | Frame::RawText(_)
            | Frame::Xlit(_)
            | Frame::Shutdown
            | Frame::Ping
            | Frame::Vad(_)
            | Frame::Partial(_)
            | Frame::XlitResult(_) => Ok(()),
        }
    }
}

/// Reads only `v` from a `hello`, so a peer on another version gets a version error even if its
/// `hello` has other fields.
fn check_version(payload: &[u8]) -> Result<(), ProtoError> {
    #[derive(Deserialize)]
    struct V {
        v: u64,
    }
    let V { v } = json("hello", payload)?;
    if v == u64::from(VERSION) {
        Ok(())
    } else {
        Err(ProtoError::Version { got: v })
    }
}

/// A finite value from 0 to 1 (NaN fails the range check).
fn unit(x: f64) -> bool {
    (0.0..=1.0).contains(&x)
}

fn json<T: DeserializeOwned>(name: &'static str, payload: &[u8]) -> Result<T, ProtoError> {
    // serde_json's own message can quote the offending value, so only its category and
    // position are kept.
    serde_json::from_slice(payload).map_err(|e| ProtoError::Json {
        name,
        category: match e.classify() {
            serde_json::error::Category::Io => "io",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "eof",
        },
        column: e.column(),
    })
}

fn to_json<T: Serialize>(x: &T) -> Vec<u8> {
    // Infallible for these types: every map key is a field name, and validate() has already
    // rejected the non-finite floats serde_json would write as null.
    serde_json::to_vec(x).unwrap_or_default()
}

#[cfg(test)]
mod tests;
