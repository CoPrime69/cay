//! A server-sent-events reader and the chat-completions chunk format llama-server streams.

use std::io::{self, BufRead, Read};

use serde::Deserialize;

use super::{Chunk, ModelText, StopReason, Timings, TokenProb, TokenProbs};

/// The longest event Cay accepts. A chunk with 50 top tokens is about 5 KB.
const MAX_EVENT: usize = 1 << 20;

/// Why the stream could not be read.
#[derive(Debug)]
pub(super) enum SseError {
    Io(io::Error),
    /// A line or an event over [`MAX_EVENT`], or the stream ended inside an event.
    Framing {
        len: usize,
    },
}

impl From<io::Error> for SseError {
    fn from(e: io::Error) -> Self {
        SseError::Io(e)
    }
}

/// Splits a byte stream into events and returns each event's `data`. Comment lines (`:`, which
/// llama-server sends as keep-alive pings) and fields other than `data` are skipped.
pub(super) struct SseReader<R> {
    inner: R,
    line: Vec<u8>,
    data: Vec<u8>,
}

impl<R: BufRead> SseReader<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            line: Vec::new(),
            data: Vec::new(),
        }
    }

    /// The next event's data, its lines joined by `\n`; `None` at a clean end of the stream.
    pub(super) fn next_data(&mut self) -> Result<Option<&[u8]>, SseError> {
        self.data.clear();
        let mut in_event = false;
        loop {
            self.line.clear();
            let limit = (MAX_EVENT + 1) as u64;
            let n = (&mut self.inner)
                .take(limit)
                .read_until(b'\n', &mut self.line)?;
            if n == 0 {
                return match in_event {
                    false => Ok(None),
                    true => Err(SseError::Framing {
                        len: self.data.len(),
                    }),
                };
            }
            let Some(line) = self.line.strip_suffix(b"\n") else {
                // Over the limit, or the stream ended inside a line.
                return Err(SseError::Framing {
                    len: self.line.len(),
                });
            };
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                if in_event {
                    return Ok(Some(&self.data));
                }
                continue;
            }
            if line[0] == b':' {
                continue;
            }
            let (field, value) = match line.iter().position(|&b| b == b':') {
                Some(i) => (&line[..i], &line[i + 1..]),
                None => (line, &[][..]),
            };
            if field != b"data" {
                continue;
            }
            let value = value.strip_prefix(b" ").unwrap_or(value);
            if in_event {
                self.data.push(b'\n');
            }
            self.data.extend_from_slice(value);
            in_event = true;
            if self.data.len() > MAX_EVENT {
                return Err(SseError::Framing {
                    len: self.data.len(),
                });
            }
        }
    }
}

/// One parsed event.
pub(super) enum Event {
    /// `[DONE]`: the stream is complete.
    Done,
    /// A chunk: new text and its top tokens (either may be empty), and on the last chunk the stop
    /// reason and the timings.
    Chunk {
        chunk: Chunk,
        stop: Option<StopReason>,
        timings: Option<Timings>,
    },
    /// An error the server reported after the stream started.
    Error(ServerError),
}

/// The `error` object llama-server sends, in a stream or as an HTTP error body.
#[derive(Deserialize)]
pub(super) struct ServerError {
    pub code: u16,
    #[serde(rename = "type", default)]
    pub kind: String,
    pub n_prompt_tokens: Option<u32>,
    pub n_ctx: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct ErrorBody {
    pub error: ServerError,
}

#[derive(Deserialize)]
struct WireEvent {
    #[serde(default)]
    choices: Vec<WireChoice>,
    timings: Option<Timings>,
    error: Option<ServerError>,
}

#[derive(Deserialize)]
struct WireChoice {
    finish_reason: Option<String>,
    #[serde(default)]
    delta: WireDelta,
    logprobs: Option<WireLogprobs>,
}

#[derive(Deserialize, Default)]
struct WireDelta {
    content: Option<String>,
}

#[derive(Deserialize)]
struct WireLogprobs {
    #[serde(default)]
    content: Vec<WireToken>,
}

#[derive(Deserialize)]
struct WireToken {
    id: u32,
    token: String,
    /// `null` when the probability is 0 (the JSON writer has no -inf).
    logprob: Option<f32>,
    #[serde(default)]
    top_logprobs: Vec<WireTop>,
}

#[derive(Deserialize)]
struct WireTop {
    id: u32,
    token: String,
    logprob: Option<f32>,
}

fn prob(id: u32, token: String, logprob: Option<f32>) -> TokenProb {
    TokenProb {
        id,
        text: ModelText(token),
        logprob: logprob.unwrap_or(f32::NEG_INFINITY),
    }
}

/// Parses one event's data. `None` if it is not llama-server's chunk format.
pub(super) fn parse_event(data: &[u8]) -> Option<Event> {
    if data == b"[DONE]" {
        return Some(Event::Done);
    }
    let wire: WireEvent = serde_json::from_slice(data).ok()?;
    if let Some(error) = wire.error {
        return Some(Event::Error(error));
    }
    let mut chunk = Chunk::default();
    let mut stop = None;
    // One slot (`-np 1`) and no `n`: at most one choice.
    if let Some(choice) = wire.choices.into_iter().next() {
        if let Some(text) = choice.delta.content {
            chunk.text = ModelText(text);
        }
        for t in choice.logprobs.map(|l| l.content).unwrap_or_default() {
            chunk.probs.push(TokenProbs {
                top: t
                    .top_logprobs
                    .into_iter()
                    .map(|p| prob(p.id, p.token, p.logprob))
                    .collect(),
                token: prob(t.id, t.token, t.logprob),
            });
        }
        stop = match choice.finish_reason.as_deref() {
            None => None,
            Some("stop") => Some(StopReason::Stop),
            Some("length") => Some(StopReason::Length),
            Some(_) => return None,
        };
    }
    Some(Event::Chunk {
        chunk,
        stop,
        timings: wire.timings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(input: &[u8]) -> Result<Vec<String>, SseError> {
        let mut r = SseReader::new(input);
        let mut out = Vec::new();
        while let Some(d) = r.next_data()? {
            out.push(String::from_utf8_lossy(d).into_owned());
        }
        Ok(out)
    }

    #[test]
    fn events_end_at_a_blank_line() {
        let got = events(b"data: {\"a\":1}\n\ndata: [DONE]\n\n").unwrap();
        assert_eq!(got, ["{\"a\":1}", "[DONE]"]);
    }

    #[test]
    fn crlf_comments_other_fields_and_multi_line_data() {
        let got = events(b":\r\n\r\nevent: x\r\nid: 3\r\ndata:one\r\ndata: two\r\n\r\n").unwrap();
        assert_eq!(got, ["one\ntwo"]);
    }

    #[test]
    fn a_stream_cut_inside_an_event_is_an_error() {
        assert!(matches!(
            events(b"data: {\"a\""),
            Err(SseError::Framing { len: 10 })
        ));
        assert!(matches!(
            events(b"data: x\n"),
            Err(SseError::Framing { len: 1 })
        ));
    }

    #[test]
    fn an_event_over_the_limit_is_refused() {
        let mut big = b"data: ".to_vec();
        big.resize(MAX_EVENT + 10, b'a');
        big.extend_from_slice(b"\n\n");
        assert!(matches!(events(&big), Err(SseError::Framing { .. })));
    }

    #[test]
    fn an_event_of_many_short_lines_over_the_limit_is_refused() {
        // Each line adds two bytes: `x` and the joining newline.
        let mut big = b"data: x\n".repeat(MAX_EVENT / 2 + 1);
        big.push(b'\n');
        assert!(matches!(events(&big), Err(SseError::Framing { .. })));
    }

    #[test]
    fn parses_text_top_tokens_and_the_end() {
        let data = br#"{"choices":[{"finish_reason":null,"index":0,"delta":{"content":"0"},"logprobs":{"content":[{"id":15,"token":"0","bytes":[48],"logprob":-0.25,"top_logprobs":[{"id":15,"token":"0","bytes":[48],"logprob":-0.25},{"id":16,"token":"1","bytes":[49],"logprob":null}]}]}}],"object":"chat.completion.chunk"}"#;
        let Some(Event::Chunk {
            chunk,
            stop,
            timings,
        }) = parse_event(data)
        else {
            panic!("not a chunk");
        };
        assert_eq!(chunk.text.0, "0");
        assert_eq!(
            (chunk.probs[0].token.id, chunk.probs[0].token.logprob),
            (15, -0.25)
        );
        let top: Vec<_> = chunk.probs[0]
            .top
            .iter()
            .map(|p| (p.id, p.logprob))
            .collect();
        assert_eq!(top, [(15, -0.25), (16, f32::NEG_INFINITY)]);
        assert!(stop.is_none() && timings.is_none());
    }

    #[test]
    fn unknown_finish_reasons_and_bad_json_are_not_chunks() {
        assert!(
            parse_event(br#"{"choices":[{"finish_reason":"tool_calls","delta":{}}]}"#).is_none()
        );
        assert!(parse_event(b"{\"choices\":").is_none());
        assert!(matches!(parse_event(b"[DONE]"), Some(Event::Done)));
    }
}
