//! The blocking HTTP client for Cay's `llama-server` children (docs/architecture.md, "Model
//! server client"). Plain HTTP to 127.0.0.1 only, with the child's API key; every chat request
//! streams, and closing its connection aborts it.

mod request;
mod sse;
#[cfg(test)]
mod tests;

pub use request::ChatRequest;

use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use ureq::Agent;
use ureq::http::Response;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
};

use sse::{ErrorBody, Event, SseError, SseReader};

/// How long a connect to a child may take (why: docs/architecture.md, "Model server client").
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(250); // (est.)

/// The most of an HTTP error body that is read.
const MAX_ERROR_BODY: u64 = 64 * 1024;

/// Text the model wrote. Its `Debug` prints `ModelText(..)`, so a stray `{:?}` cannot log it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ModelText(pub String);

impl fmt::Debug for ModelText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelText(..)")
    }
}

/// A child's per-launch API key (`LLAMA_API_KEY`). Its `Debug` prints `ApiKey(..)`.
#[derive(Clone)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: String) -> Self {
        Self(key)
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(..)")
    }
}

/// New text from one streamed chunk, and the top tokens of each position it covers (empty unless
/// the request asked for them).
#[derive(Clone, Debug, Default)]
pub struct Chunk {
    pub text: ModelText,
    pub probs: Vec<TokenProbs>,
}

/// One generated position: the token chosen and the most likely tokens before sampling.
#[derive(Clone, Debug)]
pub struct TokenProbs {
    pub token: TokenProb,
    pub top: Vec<TokenProb>,
}

#[derive(Clone, Debug)]
pub struct TokenProb {
    pub id: u32,
    pub text: ModelText,
    /// Natural log of the probability; `-inf` for 0.
    pub logprob: f32,
}

/// Why generation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// End of sequence, the end of the grammar, or a stop string.
    Stop,
    /// The `n_predict` cap.
    Length,
}

/// The server's timings for one request.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct Timings {
    /// Prompt tokens reused from the cache.
    pub cache_n: u32,
    /// Prompt tokens processed.
    pub prompt_n: u32,
    pub prompt_ms: f64,
    pub predicted_n: u32,
    pub predicted_ms: f64,
}

/// The end of a streamed request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Completion {
    pub stop: StopReason,
    /// `None` if the server sent none.
    pub timings: Option<Timings>,
}

/// A client error. It carries codes and lengths only, never request or response text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LlmError {
    /// The address is not `http://127.0.0.1:<port>`.
    NotLoopback,
    /// The API key is empty or has a character a header cannot carry.
    InvalidKey,
    /// The request was cancelled through its [`CancelToken`].
    Cancelled,
    /// No connection within [`CONNECT_TIMEOUT`].
    ConnectTimeout,
    /// The request's deadline passed.
    Deadline,
    /// The child answered with an HTTP error, or reported one inside the stream.
    Http { status: u16 },
    /// The prompt does not fit the child's context.
    ContextExceeded { prompt_tokens: u32, n_ctx: u32 },
    /// The response is not in llama-server's format; `len` is the offending event's length in
    /// bytes, or 0 when the HTTP itself is wrong.
    Malformed { len: usize },
    /// The connection failed, or closed before the response ended.
    Io(io::ErrorKind),
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LlmError::NotLoopback => {
                f.write_str("model server address is not http://127.0.0.1:<port>")
            }
            LlmError::InvalidKey => f.write_str("model server key is empty or not printable ASCII"),
            LlmError::Cancelled => f.write_str("model request cancelled"),
            LlmError::ConnectTimeout => {
                f.write_str("model server did not accept the connection in time")
            }
            LlmError::Deadline => f.write_str("model request missed its deadline"),
            LlmError::Http { status } => write!(f, "model server answered HTTP {status}"),
            LlmError::ContextExceeded {
                prompt_tokens,
                n_ctx,
            } => {
                write!(
                    f,
                    "prompt of {prompt_tokens} tokens exceeds the context of {n_ctx}"
                )
            }
            LlmError::Malformed { len } => {
                write!(f, "model server sent a malformed event ({len} bytes)")
            }
            LlmError::Io(kind) => write!(f, "model server connection failed: {kind}"),
        }
    }
}

impl std::error::Error for LlmError {}

/// Cancels one request from any thread. Cancelling shuts the request's connection down: the server
/// sees the close, stops generating and closes its end, which ends a read blocked on it (on Windows
/// a local shutdown alone does not wake the read, so a server that never reacts holds it until the
/// deadline). Use a new token per request; a token cancelled before its request connects stops it
/// from connecting.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<Mutex<CancelState>>);

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    /// The request's socket while it is open, shared with its transport. Not a duplicated handle:
    /// on Windows a handle duplicated just after connect can refuse every shutdown (WSAENOTCONN).
    stream: Option<Arc<TcpStream>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        if let Some(stream) = state.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    fn lock(&self) -> MutexGuard<'_, CancelState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attach(&self, stream: &Arc<TcpStream>) -> io::Result<()> {
        let mut state = self.lock();
        if state.cancelled {
            return Err(io::ErrorKind::Interrupted.into());
        }
        state.stream = Some(Arc::clone(stream));
        Ok(())
    }

    /// Closes the request's connection when it ends. The token's share would otherwise keep the
    /// socket open after the request is dropped, and the server would keep generating.
    fn detach(&self) {
        if let Some(stream) = self.lock().stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CancelToken")
            .field(&self.is_cancelled())
            .finish()
    }
}

/// Detaches the token however the request ends.
struct Detach<'a>(&'a CancelToken);

impl Drop for Detach<'_> {
    fn drop(&mut self) {
        self.0.detach();
    }
}

/// The client for one child. Cheap to clone; every request opens its own connection.
#[derive(Clone, Debug)]
pub struct ChildClient {
    port: u16,
    key: ApiKey,
}

impl ChildClient {
    /// A client for the child at `base_url`, which must be `http://127.0.0.1:<port>`.
    pub fn new(base_url: &str, key: ApiKey) -> Result<Self, LlmError> {
        let port = base_url
            .strip_prefix("http://127.0.0.1:")
            .map(|rest| rest.strip_suffix('/').unwrap_or(rest))
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|&p| p != 0)
            .ok_or(LlmError::NotLoopback)?;
        if key.0.is_empty() || !key.0.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(LlmError::InvalidKey);
        }
        Ok(Self { port, key })
    }

    /// `GET /health`: `Ok` once the model is loaded.
    pub fn health(&self, timeout: Duration) -> Result<(), LlmError> {
        let token = CancelToken::new();
        let _detach = Detach(&token);
        let response = self
            .agent(timeout, &token)
            .get(self.url("/health"))
            .header("Authorization", self.bearer())
            .call();
        ok_status(finish(response, &token)?).map(drop)
    }

    /// Streams one chat completion, calling `on_chunk` with each piece of new text (in order) and
    /// its top tokens. Returns when the stream ends, the deadline passes or `cancel` is cancelled;
    /// in the last two cases the connection is closed, which aborts generation.
    pub fn stream(
        &self,
        req: &ChatRequest,
        deadline: Duration,
        cancel: &CancelToken,
        mut on_chunk: impl FnMut(Chunk),
    ) -> Result<Completion, LlmError> {
        let _detach = Detach(cancel);
        let response = self
            .agent(deadline, cancel)
            .post(self.url("/v1/chat/completions"))
            .header("Authorization", self.bearer())
            .content_type("application/json")
            .send(&req.to_json()[..]);
        let response = ok_status(finish(response, cancel)?)?;
        let mut events = SseReader::new(BufReader::new(response.into_body().into_reader()));
        let mut stop = None;
        let mut timings = None;
        loop {
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            let data = match events.next_data() {
                Ok(Some(data)) => data,
                Ok(None) => break,
                Err(_) if cancel.is_cancelled() => return Err(LlmError::Cancelled),
                Err(SseError::Io(e)) => return Err(ureq_error(e.into())),
                Err(SseError::Framing { len }) => return Err(LlmError::Malformed { len }),
            };
            let len = data.len();
            match sse::parse_event(data).ok_or(LlmError::Malformed { len })? {
                Event::Done => {
                    return stop
                        .map(|stop| Completion { stop, timings })
                        .ok_or(LlmError::Malformed { len });
                }
                Event::Error(e) => return Err(server_error(e)),
                Event::Chunk {
                    chunk,
                    stop: s,
                    timings: t,
                } => {
                    if !chunk.text.0.is_empty() || !chunk.probs.is_empty() {
                        on_chunk(chunk);
                    }
                    stop = s.or(stop);
                    timings = t.or(timings);
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        // The stream ended without `[DONE]`: complete only if the last chunk arrived.
        stop.map(|stop| Completion { stop, timings })
            .ok_or(LlmError::Io(io::ErrorKind::UnexpectedEof))
    }

    /// `POST /slots/0?action=save`: writes the slot's KV cache to `<slot dir>/<name>`.
    pub fn slot_save(&self, name: &str, deadline: Duration) -> Result<(), LlmError> {
        self.slot_action("save", name, deadline)
    }

    /// `POST /slots/0?action=restore`: reads `<slot dir>/<name>` into the slot's KV cache.
    pub fn slot_restore(&self, name: &str, deadline: Duration) -> Result<(), LlmError> {
        self.slot_action("restore", name, deadline)
    }

    fn slot_action(&self, action: &str, name: &str, deadline: Duration) -> Result<(), LlmError> {
        let token = CancelToken::new();
        let _detach = Detach(&token);
        let body = serde_json::json!({ "filename": name }).to_string();
        let response = self
            .agent(deadline, &token)
            .post(self.url(&format!("/slots/0?action={action}")))
            .header("Authorization", self.bearer())
            .content_type("application/json")
            .send(body.as_bytes());
        ok_status(finish(response, &token)?).map(drop)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn bearer(&self) -> String {
        format!("Bearer {}", self.key.0)
    }

    /// An agent for one request: no proxy, no redirects, the connect timeout and the deadline, and
    /// a connector that reaches 127.0.0.1 only and hands the socket to `cancel`.
    fn agent(&self, deadline: Duration, cancel: &CancelToken) -> Agent {
        let config = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(deadline))
            .build();
        let connector = LoopbackConnector {
            cancel: cancel.clone(),
        };
        Agent::with_parts(config, connector, DefaultResolver::default())
    }
}

/// Maps a failed call; any failure after a cancel is the cancel.
fn finish(
    response: Result<Response<ureq::Body>, ureq::Error>,
    cancel: &CancelToken,
) -> Result<Response<ureq::Body>, LlmError> {
    response.map_err(|e| match e {
        _ if cancel.is_cancelled() => LlmError::Cancelled,
        e => ureq_error(e),
    })
}

fn ok_status(response: Response<ureq::Body>) -> Result<Response<ureq::Body>, LlmError> {
    match response.status().as_u16() {
        200 => Ok(response),
        _ => Err(http_error(response)),
    }
}

/// Maps an HTTP error response, reading its `error.type` and sizes only.
fn http_error(response: Response<ureq::Body>) -> LlmError {
    let status = response.status().as_u16();
    let mut body = Vec::new();
    let read = response
        .into_body()
        .into_reader()
        .take(MAX_ERROR_BODY)
        .read_to_end(&mut body);
    match read
        .ok()
        .and_then(|_| serde_json::from_slice::<ErrorBody>(&body).ok())
    {
        Some(b) => server_error(sse::ServerError {
            code: status,
            ..b.error
        }),
        None => LlmError::Http { status },
    }
}

fn server_error(e: sse::ServerError) -> LlmError {
    match (e.kind.as_str(), e.n_prompt_tokens, e.n_ctx) {
        ("exceed_context_size_error", Some(prompt_tokens), Some(n_ctx)) => {
            LlmError::ContextExceeded {
                prompt_tokens,
                n_ctx,
            }
        }
        _ => LlmError::Http { status: e.code },
    }
}

/// Maps a ureq error; a read error from the body arrives as an I/O error wrapping one.
fn ureq_error(e: ureq::Error) -> LlmError {
    match e {
        ureq::Error::Timeout(ureq::Timeout::Connect) => LlmError::ConnectTimeout,
        ureq::Error::Timeout(_) => LlmError::Deadline,
        ureq::Error::Io(e) => LlmError::Io(e.kind()),
        // Something answered, so the connection isn't what failed.
        _ => LlmError::Malformed { len: 0 },
    }
}

/// Opens plain TCP connections to 127.0.0.1 only, whatever address ureq resolved.
#[derive(Debug)]
struct LoopbackConnector {
    cancel: CancelToken,
}

impl Connector for LoopbackConnector {
    type Out = LoopbackTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<LoopbackTransport>, ureq::Error> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::from(io::ErrorKind::Interrupted).into());
        }
        let addr = details
            .addrs
            .iter()
            .find(|a| a.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST))
            .ok_or(io::Error::from(io::ErrorKind::PermissionDenied))?;
        let timeout = details.timeout.not_zero().map_or(CONNECT_TIMEOUT, |d| *d);
        let stream = TcpStream::connect_timeout(addr, timeout)
            .map(Arc::new)
            .map_err(|e| timeout_or_io(e, details.timeout))?;
        stream.set_nodelay(true)?;
        self.cancel.attach(&stream)?;
        let config = details.config;
        let buffers = LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size());
        Ok(Some(LoopbackTransport { stream, buffers }))
    }
}

fn timeout_or_io(e: io::Error, timeout: NextTimeout) -> ureq::Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ureq::Error::Timeout(timeout.reason),
        _ => ureq::Error::Io(e),
    }
}

/// A plain TCP transport that is never put back in the pool, so every request has its own
/// connection and closing it aborts that request only.
#[derive(Debug)]
struct LoopbackTransport {
    stream: Arc<TcpStream>,
    buffers: LazyBuffers,
}

impl Transport for LoopbackTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream
            .set_write_timeout(timeout.not_zero().map(|d| *d))?;
        let output = &self.buffers.output()[..amount];
        (&*self.stream)
            .write_all(output)
            .map_err(|e| timeout_or_io(e, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream
            .set_read_timeout(timeout.not_zero().map(|d| *d))?;
        let input = self.buffers.input_append_buf();
        let amount = (&*self.stream)
            .read(input)
            .map_err(|e| timeout_or_io(e, timeout))?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        false
    }
}
