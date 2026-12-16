//! The request bodies Cay sends to `POST /v1/chat/completions`, one constructor per call type
//! (docs/architecture.md, "Model server client"). Fields are private, so every request has the
//! shape its call type needs: a route request is always greedy, a draft always samples.

use std::borrow::Cow;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::speech::Spoken;

/// Top tokens returned per generated position for the calls that read margins.
const DECISION_PROBS: u8 = 50;

/// One turn of a chat request. Its `Debug` prints the kind and length only.
pub enum Message<'a> {
    System(&'a str),
    User(&'a str),
    /// A user turn holding one WAV clip (16 kHz mono), sent as an `input_audio` part.
    UserAudio(&'a [u8]),
    /// A trailing assistant turn that the server continues (prefill). At most one, and only last.
    Assistant(Cow<'a, str>),
}

impl Message<'_> {
    fn to_json(&self) -> Value {
        match self {
            Message::System(text) => json!({"role": "system", "content": text}),
            Message::User(text) => json!({"role": "user", "content": text}),
            Message::UserAudio(wav) => json!({
                "role": "user",
                "content": [{
                    "type": "input_audio",
                    "input_audio": {"data": BASE64.encode(wav), "format": "wav"},
                }],
            }),
            Message::Assistant(text) => json!({"role": "assistant", "content": text}),
        }
    }
}

impl fmt::Debug for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, len) = match self {
            Message::System(t) => ("System", t.len()),
            Message::User(t) => ("User", t.len()),
            Message::UserAudio(wav) => ("UserAudio", wav.len()),
            Message::Assistant(t) => ("Assistant", t.len()),
        };
        f.debug_struct(kind).field("len", &len).finish()
    }
}

/// How the next tokens are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    /// `temperature 0`.
    Greedy,
    /// Qwen3's non-thinking settings: temperature 0.7, top-p 0.8, top-k 20, min-p 0.
    Draft,
    /// No sampling fields, for `n_predict 0` calls, which read the prompt and ignore the token.
    Unset,
}

/// One chat-completions request, always streamed and with `cache_prompt` on.
pub struct ChatRequest<'a> {
    messages: Vec<Message<'a>>,
    sampling: Sampling,
    n_predict: u16,
    grammar: Option<&'a str>,
    n_probs: u8,
    stop: Option<&'static str>,
}

impl<'a> ChatRequest<'a> {
    /// Routing: the cached prefix plus the suffix (context and numbered transcript); one line in
    /// the route grammar, with the top tokens at every position for the margins. Three lines can
    /// reach about 36 tokens; greedy decoding stops at the grammar's end, so the cap costs no time.
    pub fn route(prefix: &'a str, suffix: &'a str, grammar: &'a str) -> Self {
        Self::decision(prefix, suffix, grammar, 40)
    }

    /// Routing with no grammar: the same call, whose reply is parsed and, if it does not parse, decoded
    /// once more through [`Self::route`]. The lower cap bounds what a reply that is not a line costs;
    /// a longer plan comes through the retry.
    pub fn route_free(prefix: &'a str, suffix: &'a str) -> Self {
        Self {
            messages: vec![Message::System(prefix), Message::User(suffix)],
            sampling: Sampling::Greedy,
            n_predict: 24,
            grammar: None,
            n_probs: DECISION_PROBS,
            stop: Some("\n\n"),
        }
    }

    /// Routing with its cap given and the grammar optional: a line asked for unconstrained and
    /// checked by the parser, or a plan of several lines, which needs more than one line's cap.
    pub fn route_capped(
        prefix: &'a str,
        suffix: &'a str,
        grammar: Option<&'a str>,
        n_predict: u16,
    ) -> Self {
        Self {
            grammar,
            ..Self::decision(prefix, suffix, "", n_predict)
        }
    }

    /// A click by element id: the suffix holds the element list and the transcript.
    pub fn click(prefix: &'a str, suffix: &'a str, grammar: &'a str) -> Self {
        Self::decision(prefix, suffix, grammar, 8)
    }

    /// One step of a page loop: the suffix holds the goal, the last actions and the element list.
    pub fn step(prefix: &'a str, suffix: &'a str, grammar: &'a str) -> Self {
        Self::decision(prefix, suffix, grammar, 12)
    }

    /// A clarifying reply: the suffix holds the original transcript, the question and the reply.
    pub fn clarify(prefix: &'a str, suffix: &'a str, grammar: &'a str) -> Self {
        Self::decision(prefix, suffix, grammar, 16)
    }

    /// Scoring: the suffix ends in the question, and the top tokens at the next position are the
    /// answer. Nothing is generated beyond the one token the server samples to report them.
    pub fn score(prefix: &'a str, suffix: &'a str) -> Self {
        Self {
            messages: vec![Message::System(prefix), Message::User(suffix)],
            sampling: Sampling::Unset,
            n_predict: 0,
            grammar: None,
            n_probs: DECISION_PROBS,
            stop: None,
        }
    }

    /// A draft: the route call's messages plus the route line as an assistant turn, which the model
    /// continues with the text. Stops at a blank line.
    pub fn draft(prefix: &'a str, suffix: &'a str, route_line: &'a str) -> Self {
        Self {
            messages: vec![
                Message::System(prefix),
                Message::User(suffix),
                Message::Assistant(Cow::Borrowed(route_line)),
            ],
            sampling: Sampling::Draft,
            n_predict: 400,
            grammar: None,
            n_probs: 0,
            stop: Some("\n\n"),
        }
    }

    /// A transcript tail from Srota: instructions and alias names, the audio window, and an
    /// assistant turn of `language None<asr_text>`, or the language spoken, plus the committed text,
    /// so the model continues the transcript instead of restarting it. Trailing whitespace of the
    /// committed text is dropped, because the next token carries its own leading space. The stream
    /// carries only the new text.
    pub fn transcript(spoken: Spoken, wav: &'a [u8], committed: &str) -> Self {
        let prefill = format!(
            "language {}<asr_text>{}",
            spoken.name(),
            committed.trim_end()
        );
        Self {
            messages: vec![
                Message::System(spoken.system()),
                Message::UserAudio(wav),
                Message::Assistant(Cow::Owned(prefill)),
            ],
            sampling: Sampling::Greedy,
            n_predict: 64,
            grammar: None,
            n_probs: 0,
            stop: None,
        }
    }

    /// A whole utterance's transcript, in one window of up to 30 s, which holds far more words than
    /// a partial's tail. The stream carries only the text.
    pub fn final_transcript(spoken: Spoken, wav: &'a [u8]) -> Self {
        Self {
            n_predict: 256,
            ..Self::transcript(spoken, wav, "")
        }
    }

    /// Reads the prefix into the child's KV cache, to be saved as a slot file afterwards.
    pub fn slot_build(prefix: &'a str) -> Self {
        Self {
            messages: vec![Message::System(prefix)],
            sampling: Sampling::Unset,
            n_predict: 0,
            grammar: None,
            n_probs: 0,
            stop: None,
        }
    }

    fn decision(prefix: &'a str, suffix: &'a str, grammar: &'a str, n_predict: u16) -> Self {
        Self {
            messages: vec![Message::System(prefix), Message::User(suffix)],
            sampling: Sampling::Greedy,
            n_predict,
            grammar: Some(grammar),
            n_probs: DECISION_PROBS,
            stop: None,
        }
    }

    /// The JSON body.
    pub(crate) fn to_json(&self) -> Vec<u8> {
        let mut body = Map::new();
        let messages = self.messages.iter().map(Message::to_json).collect();
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), true.into());
        body.insert("cache_prompt".into(), true.into());
        body.insert("n_predict".into(), self.n_predict.into());
        match self.sampling {
            Sampling::Greedy => {
                body.insert("temperature".into(), 0.into());
            }
            Sampling::Draft => {
                body.insert("temperature".into(), 0.7.into());
                body.insert("top_p".into(), 0.8.into());
                body.insert("top_k".into(), 20.into());
                body.insert("min_p".into(), 0.into());
            }
            Sampling::Unset => {}
        }
        if let Some(grammar) = self.grammar {
            body.insert("grammar".into(), grammar.into());
        }
        if self.n_probs > 0 {
            body.insert("n_probs".into(), self.n_probs.into());
            // The distribution before sampling: after greedy sampling every top token but one is 0.
            body.insert("post_sampling_probs".into(), false.into());
        }
        if let Some(stop) = self.stop {
            body.insert("stop".into(), json!([stop]));
        }
        Value::Object(body).to_string().into_bytes()
    }
}

impl fmt::Debug for ChatRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChatRequest")
            .field("messages", &self.messages)
            .field("sampling", &self.sampling)
            .field("n_predict", &self.n_predict)
            .field("grammar_len", &self.grammar.map(str::len))
            .field("n_probs", &self.n_probs)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(req: &ChatRequest) -> Value {
        serde_json::from_slice(&req.to_json()).expect("the body is JSON")
    }

    #[test]
    fn a_capped_route_is_greedy_with_the_cap_and_only_the_grammar_it_was_given() {
        let free = body(&ChatRequest::route_capped("p", "s", None, 40));
        assert_eq!(free["n_predict"], 40);
        assert_eq!(free["temperature"], 0);
        assert_eq!(free["n_probs"], 50);
        assert!(free.get("grammar").is_none());
        let held = body(&ChatRequest::route_capped("p", "s", Some("g"), 24));
        assert_eq!(held["grammar"], "g");
        assert_eq!(held["n_predict"], 24);
    }

    #[test]
    fn every_request_streams_with_the_prompt_cache() {
        for req in [
            ChatRequest::route("p", "s", "g"),
            ChatRequest::score("p", "s"),
            ChatRequest::draft("p", "s", "7|2|3>"),
            ChatRequest::transcript(Spoken::default(), b"RIFF", ""),
            ChatRequest::slot_build("p"),
        ] {
            let b = body(&req);
            assert_eq!(b["stream"], true, "{req:?}");
            assert_eq!(b["cache_prompt"], true, "{req:?}");
        }
    }

    #[test]
    fn decision_calls_are_greedy_with_grammar_and_top_tokens() {
        for (req, n_predict) in [
            (ChatRequest::route("prefix", "suffix", "root ::= \"-\""), 40),
            (ChatRequest::click("prefix", "suffix", "root ::= \"-\""), 8),
            (ChatRequest::step("prefix", "suffix", "root ::= \"-\""), 12),
            (
                ChatRequest::clarify("prefix", "suffix", "root ::= \"-\""),
                16,
            ),
        ] {
            let b = body(&req);
            assert_eq!(b["temperature"], 0);
            assert_eq!(b["n_predict"], n_predict);
            assert_eq!(b["n_probs"], 50);
            assert_eq!(b["post_sampling_probs"], false);
            assert_eq!(b["grammar"], "root ::= \"-\"");
            assert_eq!(
                b["messages"],
                json!([
                    {"role": "system", "content": "prefix"},
                    {"role": "user", "content": "suffix"},
                ])
            );
            assert!(b.get("top_p").is_none() && b.get("stop").is_none());
        }
    }

    #[test]
    fn score_reads_the_next_position_without_generating() {
        let b = body(&ChatRequest::score("prefix", "question?"));
        assert_eq!(b["n_predict"], 0);
        assert_eq!(b["n_probs"], 50);
        assert!(b.get("temperature").is_none() && b.get("grammar").is_none());
    }

    #[test]
    fn draft_continues_the_route_line_with_sampling() {
        let b = body(&ChatRequest::draft("prefix", "suffix", "7|2|5-7>"));
        assert_eq!(
            b["messages"][2],
            json!({"role": "assistant", "content": "7|2|5-7>"})
        );
        assert_eq!(b["temperature"], 0.7);
        assert_eq!(b["top_p"], 0.8);
        assert_eq!(b["top_k"], 20);
        assert_eq!(b["min_p"], 0);
        assert_eq!(b["n_predict"], 400);
        assert_eq!(b["stop"], json!(["\n\n"]));
        assert!(b.get("n_probs").is_none() && b.get("grammar").is_none());
    }

    #[test]
    fn transcript_sends_the_audio_and_the_prefill() {
        let wav = b"RIFF\x00\x01wav";
        let b = body(&ChatRequest::transcript(
            Spoken::HinglishAndEnglish,
            wav,
            "volume kam karo ",
        ));
        assert_eq!(
            b["messages"][0],
            json!({"role": "system", "content": Spoken::HinglishAndEnglish.system()})
        );
        assert_eq!(
            b["messages"][1],
            json!({"role": "user", "content": [{
                "type": "input_audio",
                "input_audio": {"data": "UklGRgABd2F2", "format": "wav"},
            }]})
        );
        // No trailing space: it would make the next token start with a double space.
        assert_eq!(
            b["messages"][2],
            json!({"role": "assistant", "content": "language None<asr_text>volume kam karo"})
        );
        assert_eq!(b["temperature"], 0);
        assert_eq!(b["n_predict"], 64);
        assert_eq!(b["messages"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn transcript_with_nothing_committed_is_the_bare_prefill() {
        for (spoken, prefill) in [
            (Spoken::HinglishAndEnglish, "language None<asr_text>"),
            (Spoken::English, "language English<asr_text>"),
        ] {
            let b = body(&ChatRequest::transcript(spoken, b"", ""));
            assert_eq!(b["messages"][2]["content"], prefill);
        }
    }

    #[test]
    fn slot_build_is_the_prefix_alone() {
        let b = body(&ChatRequest::slot_build("prefix"));
        assert_eq!(
            b["messages"],
            json!([{"role": "system", "content": "prefix"}])
        );
        assert_eq!(b["n_predict"], 0);
        assert!(b.get("n_probs").is_none() && b.get("temperature").is_none());
    }

    #[test]
    fn debug_prints_lengths_not_text() {
        let req = ChatRequest::draft("secret prefix", "tell Manan", "7|2|3>");
        let shown = format!("{req:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("Manan"),
            "{shown}"
        );
        assert!(shown.contains("len: 10"), "{shown}");
    }
}
