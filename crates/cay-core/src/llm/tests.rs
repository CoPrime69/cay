//! The client against a loopback server in the test that replays recorded-style responses.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use super::*;

const KEY: &str = "k3y-for-tests";
const LONG: Duration = Duration::from_secs(10);
/// How long a cancel may take to end a request whose deadline is `LONG`: far under the deadline,
/// and loose enough for the thread handoffs it waits on (the server's and the worker's) on a
/// loaded machine, where a tight bound flaked.
const PROMPT: Duration = Duration::from_secs(2);

/// What the server does after reading a request.
enum Step {
    /// Write these bytes as they are.
    Raw(Vec<u8>),
    /// Write these bytes as one HTTP chunk.
    Chunk(Vec<u8>),
    /// Wait until the client closes the connection, then report how long that took.
    WaitForClose,
}

/// A request as the server saw it.
struct Seen {
    head: String,
    body: Vec<u8>,
}

struct Server {
    port: u16,
    seen: Receiver<Seen>,
    closed: Receiver<Instant>,
}

impl Server {
    fn client(&self) -> ChildClient {
        ChildClient::new(
            &format!("http://127.0.0.1:{}", self.port),
            ApiKey::new(KEY.into()),
        )
        .expect("a loopback address")
    }

    fn request(&self) -> Seen {
        self.seen
            .recv_timeout(LONG)
            .expect("the server saw a request")
    }
}

/// Serves one connection with `steps`.
fn serve(steps: Vec<Step>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (seen_tx, seen) = mpsc::channel();
    let (closed_tx, closed) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).expect("head") == 0 || line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let len = head
            .lines()
            .find_map(|l| {
                l.strip_prefix("content-length: ")
                    .or(l.strip_prefix("Content-Length: "))
            })
            .map_or(0, |n| n.trim().parse().expect("length"));
        let mut body = vec![0; len];
        reader.read_exact(&mut body).expect("body");
        let _ = seen_tx.send(Seen { head, body });
        let mut out = stream;
        for step in steps {
            let ok = match step {
                Step::Raw(bytes) => out.write_all(&bytes).is_ok(),
                Step::Chunk(bytes) => {
                    let mut c = format!("{:x}\r\n", bytes.len()).into_bytes();
                    c.extend_from_slice(&bytes);
                    c.extend_from_slice(b"\r\n");
                    out.write_all(&c).is_ok()
                }
                Step::WaitForClose => {
                    let mut buf = [0; 64];
                    while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
                    let _ = closed_tx.send(Instant::now());
                    true
                }
            };
            if !ok {
                break;
            }
        }
    });
    Server { port, seen, closed }
}

const SSE_HEAD: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";

/// A streamed response carrying `sse`, cut into 7-byte chunks so events span chunk boundaries.
fn sse_steps(sse: &str) -> Vec<Step> {
    let mut steps = vec![Step::Raw(SSE_HEAD.to_vec())];
    steps.extend(sse.as_bytes().chunks(7).map(|c| Step::Chunk(c.to_vec())));
    steps.push(Step::Raw(b"0\r\n\r\n".to_vec()));
    steps
}

fn json_response(status: &str, body: &str) -> Vec<Step> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    vec![Step::Raw(head.into_bytes())]
}

fn collect(server: &Server, req: &ChatRequest) -> (Result<Completion, LlmError>, Vec<Chunk>) {
    let mut chunks = Vec::new();
    let result = server
        .client()
        .stream(req, LONG, &CancelToken::new(), |c| chunks.push(c));
    (result, chunks)
}

#[test]
fn deltas_are_assembled_in_order_and_timings_parsed() {
    let server = serve(sse_steps(include_str!("testdata/draft.sse")));
    let req = ChatRequest::draft("prefix", "suffix", "7|2|5-7>");
    let (result, chunks) = collect(&server, &req);
    let text: String = chunks.iter().map(|c| c.text.0.as_str()).collect();
    assert_eq!(text, " Running late, there in 10 \u{2014} sorry!");
    let done = result.expect("the stream completes");
    assert_eq!(done.stop, StopReason::Length);
    assert_eq!(
        done.timings,
        Some(Timings {
            cache_n: 3600,
            prompt_n: 12,
            prompt_ms: 9.5,
            predicted_n: 400,
            predicted_ms: 3396.0,
        })
    );
}

#[test]
fn the_request_carries_the_key_and_the_body() {
    let server = serve(sse_steps(include_str!("testdata/route.sse")));
    let req = ChatRequest::route("prefix", "suffix", "root ::= \"-\"");
    collect(&server, &req).0.expect("the stream completes");
    let seen = server.request();
    assert!(
        seen.head
            .starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "{}",
        seen.head
    );
    assert!(
        seen.head
            .contains(&format!("authorization: Bearer {KEY}\r\n")),
        "{}",
        seen.head
    );
    assert_eq!(seen.body, req.to_json());
}

#[test]
fn top_tokens_are_parsed_per_position() {
    let server = serve(sse_steps(include_str!("testdata/route.sse")));
    let (result, chunks) = collect(&server, &ChatRequest::route("p", "s", "g"));
    assert_eq!(result.expect("completes").stop, StopReason::Stop);
    assert_eq!(chunks.len(), 2);
    let first = &chunks[0].probs[0];
    assert_eq!((first.token.id, first.token.text.0.as_str()), (22, "7"));
    let top: Vec<_> = first
        .top
        .iter()
        .map(|p| (p.id, p.text.0.as_str(), p.logprob))
        .collect();
    assert_eq!(top, [(22, "7", -0.0105), (70, "g", -4.75), (12, "-", -6.5)]);
    assert_eq!(chunks[1].probs[0].top[1].text.0, " |");
}

#[test]
fn cancel_from_another_thread_closes_the_connection_promptly() {
    let first = "data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"Hi\"}}]}\n\n";
    let mut steps = vec![Step::Raw(SSE_HEAD.to_vec()), Step::Chunk(first.into())];
    steps.push(Step::WaitForClose);
    let server = serve(steps);
    let token = CancelToken::new();
    let (got_tx, got_rx) = mpsc::channel();
    let client = server.client();
    let worker = {
        let token = token.clone();
        thread::spawn(move || {
            let req = ChatRequest::draft("p", "s", "7|2|3>");
            client.stream(&req, LONG, &token, |c| {
                let _ = got_tx.send(c.text.0);
            })
        })
    };
    assert_eq!(got_rx.recv_timeout(LONG).expect("the first chunk"), "Hi");
    let cancelled_at = Instant::now();
    token.cancel();
    let result = worker.join().expect("no panic");
    assert!(
        cancelled_at.elapsed() < PROMPT,
        "{:?}",
        cancelled_at.elapsed()
    );
    assert_eq!(result, Err(LlmError::Cancelled));
    let closed = server
        .closed
        .recv_timeout(LONG)
        .expect("the server saw the close");
    assert!(closed.duration_since(cancelled_at) < PROMPT);
}

#[test]
fn cancel_while_the_prompt_is_read_returns_promptly() {
    // Many times over: on Windows a socket handle duplicated just after connect now and then
    // refused the shutdown (WSAENOTCONN), which left the request running to its deadline.
    for _ in 0..50 {
        // No response head yet: the server is still reading the prompt.
        let server = serve(vec![Step::WaitForClose]);
        let token = CancelToken::new();
        let client = server.client();
        let worker = {
            let token = token.clone();
            thread::spawn(move || {
                let req = ChatRequest::score("p", "s");
                client.stream(&req, LONG, &token, |_| ())
            })
        };
        server.request();
        let cancelled_at = Instant::now();
        token.cancel();
        // `Cancelled`, not `Deadline`: the cancel ended the request, well inside the deadline.
        assert_eq!(worker.join().expect("no panic"), Err(LlmError::Cancelled));
        assert!(
            cancelled_at.elapsed() < PROMPT,
            "{:?}",
            cancelled_at.elapsed()
        );
        server
            .closed
            .recv_timeout(LONG)
            .expect("the server saw the close");
    }
}

#[test]
fn a_token_cancelled_while_connecting_refuses_the_new_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let stream =
        Arc::new(TcpStream::connect(listener.local_addr().expect("addr")).expect("connect"));
    let token = CancelToken::new();
    token.cancel();
    assert_eq!(
        token.attach(&stream).map_err(|e| e.kind()),
        Err(io::ErrorKind::Interrupted)
    );
}

#[test]
fn a_request_that_fails_closes_its_connection_while_the_token_lives() {
    let steps = vec![
        Step::Raw(SSE_HEAD.to_vec()),
        Step::Chunk(b"data: {\n\n".to_vec()),
        Step::WaitForClose,
    ];
    let server = serve(steps);
    let token = CancelToken::new();
    let result = server
        .client()
        .stream(&ChatRequest::route("p", "s", "g"), LONG, &token, |_| ());
    assert_eq!(result, Err(LlmError::Malformed { len: 1 }));
    server
        .closed
        .recv_timeout(Duration::from_secs(2))
        .expect("the server saw the close before the token was dropped");
    drop(token);
}

#[test]
fn the_connector_reaches_no_address_but_127_0_0_1() {
    let client = ChildClient::new("http://127.0.0.1:8080", ApiKey::new(KEY.into())).expect("ok");
    for url in ["http://192.0.2.1:9/", "http://[::1]:9/"] {
        let got = client.agent(LONG, &CancelToken::new()).get(url).call();
        assert!(
            matches!(&got, Err(ureq::Error::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied),
            "{url}: {got:?}"
        );
    }
}

#[test]
fn trace_logging_is_compiled_out_and_debug_is_not() {
    // ureq writes raw request and response bytes at the trace level; Cay's own log lines (ids,
    // lengths, timings, codes) need the levels above it.
    assert_eq!(log::STATIC_MAX_LEVEL, log::LevelFilter::Debug);
}

#[test]
fn a_token_cancelled_before_the_request_stops_it_connecting() {
    let server = serve(sse_steps(include_str!("testdata/route.sse")));
    let token = CancelToken::new();
    token.cancel();
    let result = server
        .client()
        .stream(&ChatRequest::route("p", "s", "g"), LONG, &token, |_| ());
    assert_eq!(result, Err(LlmError::Cancelled));
    assert!(
        server
            .seen
            .recv_timeout(Duration::from_millis(200))
            .is_err()
    );
}

#[test]
fn a_missed_deadline_ends_the_request_and_closes_the_connection() {
    let mut steps = vec![Step::Raw(SSE_HEAD.to_vec())];
    steps.push(Step::WaitForClose);
    let server = serve(steps);
    let start = Instant::now();
    let deadline = Duration::from_millis(300);
    let result = server.client().stream(
        &ChatRequest::route("p", "s", "g"),
        deadline,
        &CancelToken::new(),
        |_| (),
    );
    assert_eq!(result, Err(LlmError::Deadline));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    server
        .closed
        .recv_timeout(LONG)
        .expect("the server saw the close");
}

#[test]
fn a_port_nobody_listens_on_fails_within_the_connect_timeout() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let client = ChildClient::new(&format!("http://127.0.0.1:{port}"), ApiKey::new(KEY.into()))
        .expect("a loopback address");
    let start = Instant::now();
    let result = client.health(LONG);
    assert!(
        start.elapsed() < CONNECT_TIMEOUT * 3,
        "{:?}",
        start.elapsed()
    );
    // Windows retries a refused loopback connect for about 2 s, so there the timeout fires first.
    assert!(
        matches!(
            result,
            Err(LlmError::ConnectTimeout | LlmError::Io(io::ErrorKind::ConnectionRefused))
        ),
        "{result:?}"
    );
}

#[test]
fn only_plain_http_to_127_0_0_1_is_accepted() {
    for url in [
        "http://10.0.0.7:8080",
        "http://localhost:8080",
        "https://127.0.0.1:8080",
        "http://127.0.0.1",
        "http://127.0.0.1:",
        "http://127.0.0.1:0",
        "http://127.0.0.1:+80",
        "http://127.0.0.1:70000",
        "http://127.0.0.1:8080/v1",
        "http://127.0.0.1:8080@example.com:80",
        "http://127.0.0.10:8080",
        "http://[::1]:8080",
    ] {
        let got = ChildClient::new(url, ApiKey::new(KEY.into()));
        assert_eq!(got.err(), Some(LlmError::NotLoopback), "{url}");
    }
    for url in ["http://127.0.0.1:8080", "http://127.0.0.1:8080/"] {
        assert!(
            ChildClient::new(url, ApiKey::new(KEY.into())).is_ok(),
            "{url}"
        );
    }
}

#[test]
fn keys_a_header_cannot_carry_are_refused() {
    for key in ["", "has space", "line\nbreak", "caf\u{e9}"] {
        let got = ChildClient::new("http://127.0.0.1:8080", ApiKey::new(key.into()));
        assert_eq!(got.err(), Some(LlmError::InvalidKey), "{key:?}");
    }
}

#[test]
fn the_agent_uses_no_proxy_and_follows_no_redirect() {
    let client = ChildClient::new("http://127.0.0.1:8080", ApiKey::new(KEY.into())).expect("ok");
    let agent = client.agent(LONG, &CancelToken::new());
    assert!(agent.config().proxy().is_none());
    assert_eq!(agent.config().max_redirects(), 0);
}

#[test]
fn malformed_streams_are_errors_with_lengths_only() {
    let chunk = "data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"x\"}}]}\n\n";
    let end = "data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n";
    for (sse, want) in [
        // Not JSON.
        (
            format!("{chunk}data: {{\"choices\": [\n\n"),
            LlmError::Malformed { len: 13 },
        ),
        // An unknown finish reason.
        (
            "data: {\"choices\":[{\"finish_reason\":\"tool_calls\",\"delta\":{}}]}\n\n".to_string(),
            LlmError::Malformed { len: 55 },
        ),
        // `[DONE]` before any chunk said why generation stopped.
        (
            format!("{chunk}data: [DONE]\n\n"),
            LlmError::Malformed { len: 6 },
        ),
        // Cut inside an event.
        (
            format!("{chunk}data: {{\"cho"),
            LlmError::Malformed { len: 11 },
        ),
        // Ended between events, before the last chunk.
        (
            chunk.to_string(),
            LlmError::Io(io::ErrorKind::UnexpectedEof),
        ),
    ] {
        let server = serve(sse_steps(&sse));
        let (result, _) = collect(&server, &ChatRequest::route("p", "s", "g"));
        assert_eq!(result, Err(want), "{sse:?}");
    }
    // The last chunk arrived but `[DONE]` did not: everything is there.
    let server = serve(sse_steps(&format!("{chunk}{end}")));
    let (result, chunks) = collect(&server, &ChatRequest::route("p", "s", "g"));
    assert_eq!(result.map(|c| c.stop), Ok(StopReason::Stop));
    assert_eq!(chunks.len(), 1);
}

#[test]
fn http_errors_map_to_codes() {
    for (status, body, want) in [
        (
            "401 Unauthorized",
            r#"{"error":{"message":"Invalid API Key","type":"authentication_error","code":401}}"#,
            LlmError::Http { status: 401 },
        ),
        (
            "400 Bad Request",
            r#"{"error":{"code":400,"message":"request (3013 tokens) exceeds the available context size (2048 tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":3013,"n_ctx":2048}}"#,
            LlmError::ContextExceeded {
                prompt_tokens: 3013,
                n_ctx: 2048,
            },
        ),
        (
            "503 Service Unavailable",
            "not json",
            LlmError::Http { status: 503 },
        ),
    ] {
        let server = serve(json_response(status, body));
        let (result, _) = collect(&server, &ChatRequest::route("p", "s", "g"));
        assert_eq!(result, Err(want), "{status}");
    }
}

#[test]
fn an_error_inside_the_stream_maps_to_its_code() {
    let chunk = "data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"x\"}}]}\n\n";
    let error = "data: {\"error\":{\"code\":500,\"message\":\"secret detail\",\"type\":\"server_error\"}}\n\n";
    let server = serve(sse_steps(&format!("{chunk}{error}")));
    let (result, chunks) = collect(&server, &ChatRequest::route("p", "s", "g"));
    assert_eq!(result, Err(LlmError::Http { status: 500 }));
    assert_eq!(chunks.len(), 1);
}

#[test]
fn health_is_ok_only_once_loaded() {
    let server = serve(json_response("200 OK", r#"{"status":"ok"}"#));
    assert_eq!(server.client().health(LONG), Ok(()));
    assert!(
        server
            .request()
            .head
            .starts_with("GET /health HTTP/1.1\r\n")
    );
    let server = serve(json_response(
        "503 Service Unavailable",
        r#"{"error":{"code":503,"message":"Loading model","type":"unavailable_error"}}"#,
    ));
    assert_eq!(
        server.client().health(LONG),
        Err(LlmError::Http { status: 503 })
    );
}

#[test]
fn slots_are_saved_and_restored_by_file_name() {
    let saved = r#"{"id_slot":0,"filename":"ab12.bin","n_saved":45,"n_written":5162404,"timings":{"save_ms":27.8}}"#;
    let server = serve(json_response("200 OK", saved));
    assert_eq!(server.client().slot_save("ab12.bin", LONG), Ok(()));
    let seen = server.request();
    assert!(
        seen.head
            .starts_with("POST /slots/0?action=save HTTP/1.1\r\n"),
        "{}",
        seen.head
    );
    assert!(
        seen.head
            .contains(&format!("authorization: Bearer {KEY}\r\n"))
    );
    assert_eq!(seen.body, br#"{"filename":"ab12.bin"}"#);

    let missing = r#"{"error":{"code":400,"message":"Unable to restore slot","type":"invalid_request_error"}}"#;
    let server = serve(json_response("400 Bad Request", missing));
    assert_eq!(
        server.client().slot_restore("ab12.bin", LONG),
        Err(LlmError::Http { status: 400 })
    );
    assert!(
        server
            .request()
            .head
            .starts_with("POST /slots/0?action=restore HTTP/1.1\r\n")
    );
}

#[test]
fn nothing_said_or_written_reaches_debug_or_display() {
    let chunk = Chunk {
        text: ModelText("tell Manan".into()),
        probs: vec![TokenProbs {
            token: TokenProb {
                id: 1,
                text: ModelText("Manan".into()),
                logprob: 0.0,
            },
            top: vec![],
        }],
    };
    let key = ApiKey::new("sekrit".into());
    let shown = format!(
        "{chunk:?} {key:?} {:?}",
        ChildClient::new("http://127.0.0.1:9", key.clone())
    );
    assert!(
        !shown.contains("Manan") && !shown.contains("sekrit"),
        "{shown}"
    );
}

/// Against a real llama-server: `CAY_LLAMA_TEST_URL=http://127.0.0.1:<port>` and, if it has one,
/// its key in `CAY_LLAMA_TEST_KEY`. Any model will do.
#[test]
#[ignore = "needs a running llama-server"]
fn real_server() {
    let url = std::env::var("CAY_LLAMA_TEST_URL").expect("CAY_LLAMA_TEST_URL");
    let key = std::env::var("CAY_LLAMA_TEST_KEY").unwrap_or_else(|_| "none".into());
    let client = ChildClient::new(&url, ApiKey::new(key)).expect("a loopback address");
    client.health(LONG).expect("healthy");

    let prefix = "Answer with one digit from 0 to 3, then a bar.";
    let route = ChatRequest::route(prefix, "transcript: 1 open 2 notes", "root ::= [0-3] \"|\"");
    let mut chunks = Vec::new();
    let done = client
        .stream(&route, LONG, &CancelToken::new(), |c| chunks.push(c))
        .expect("route");
    let line: String = chunks.iter().map(|c| c.text.0.as_str()).collect();
    assert_eq!(line.len(), 2, "one digit and a bar");
    assert_eq!(chunks[0].probs[0].top.len(), 50);
    assert!(done.timings.is_some());

    let score = ChatRequest::score(prefix, "Is 2 even? yes or no:");
    let mut probs = Vec::new();
    client
        .stream(&score, LONG, &CancelToken::new(), |c| probs.extend(c.probs))
        .expect("score");
    assert_eq!(
        probs.first().map(|p| p.top.len()),
        Some(50),
        "the next position's top tokens"
    );

    let token = CancelToken::new();
    let draft = ChatRequest::draft("Write a long story.", "Begin.", "Once");
    let mut n = 0;
    let result = client.stream(&draft, LONG, &token, |_| {
        n += 1;
        if n == 3 {
            token.cancel();
        }
    });
    assert_eq!(result, Err(LlmError::Cancelled));
    client.health(LONG).expect("still healthy after the abort");
}

#[test]
fn an_answer_that_is_not_http_is_malformed_not_a_lost_connection() {
    let big = format!("HTTP/1.1 200 OK\r\nX-Big: {}\r\n\r\n", "a".repeat(200_000));
    for bytes in [
        b"not http at all\r\n\r\n".to_vec(),
        b"HTTP/9.9 abc\r\n\r\n".to_vec(),
        big.into_bytes(),
    ] {
        let server = serve(vec![Step::Raw(bytes)]);
        let (result, _) = collect(&server, &ChatRequest::route("p", "s", "g"));
        assert_eq!(result, Err(LlmError::Malformed { len: 0 }));
    }
}

#[test]
fn a_connection_cut_inside_a_chunk_is_still_a_lost_connection() {
    let mut cut = SSE_HEAD.to_vec();
    cut.extend_from_slice(b"40\r\ndata: {");
    let server = serve(vec![Step::Raw(cut)]);
    let (result, _) = collect(&server, &ChatRequest::route("p", "s", "g"));
    assert!(matches!(result, Err(LlmError::Io(_))), "{result:?}");
}
