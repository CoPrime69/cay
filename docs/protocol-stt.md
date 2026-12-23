# Speech worker protocol

`cay.exe` starts the speech worker `cay-stt` as a child with two anonymous pipes: the worker's
stdin carries audio and control frames from `cay.exe`, its stdout carries events back. stderr is
for the worker's log lines, which never hold content (below).

The protocol is implemented twice, in `cay-core::speech::proto` and in `cay-stt`'s `proto`
module, so the worker depends on no workspace crate. The two copies are the same file byte for
byte, which a test checks, and both run the same tests against one fixture file,
`evals/stt-frames.jsonl`, so they cannot drift apart unnoticed. A change to the protocol changes
both copies, the fixture and this file in one PR.

## Framing

Every frame is a 1-byte type, a 3-byte little-endian payload length, then the payload.

- **Audio** payloads are exactly 640 bytes: 20 ms of 16 kHz mono signed 16-bit little-endian PCM.
- **Every other** payload is UTF-8 JSON of at most 64 KiB, in canonical form: compact (no
  whitespace), keys in the order the tables below list them, optional fields left out rather
  than `null`, strings escaped only where JSON requires it. A frame has exactly one byte form;
  a decoder rejects any other spelling of the same value, so both sides accept exactly the same
  frames.
- The length is checked against the type's limit before the payload is read, so an oversized
  frame never allocates.

Protocol version: **1**.

## Frames

Type bytes `0x0_` travel to the worker, `0x8_` come from it.

| Type | Direction | Name | Payload |
| --- | --- | --- | --- |
| `0x01` | to worker | `hello` | `{"v":1,"engine":"relay"\|"moonshine","threads":{"vad":n,"turn":n,"xlit":n,"engine":n},"aec":bool,"hotwords":["…"]}` |
| `0x02` | to worker | `audio` | 640 bytes PCM |
| `0x03` | to worker | `utt_start` | `{"utt":id,"mode":"ptt"\|"session","t0":ms}` |
| `0x04` | to worker | `utt_end` | `{"utt":id,"t":ms}` |
| `0x05` | to worker | `raw_text` | `{"window_id":id,"utt":id,"text":"…","is_final":bool}` |
| `0x06` | to worker | `xlit` | `{"id":id,"text":"…"}` |
| `0x07` | to worker | `shutdown` | `{}` |
| `0x08` | to worker | `ping` | `{}`; asks for one `heartbeat` |
| `0x81` | from worker | `hello` | `{"v":1,"engine":"relay"\|"moonshine","ready":bool,"rss_kb":n}` |
| `0x82` | from worker | `vad` | `{"state":"speech"\|"silence","t":ms}` |
| `0x83` | from worker | `eot` | `{"utt":id,"verdict":"complete"\|"incomplete","p":0..1,"t":ms}` |
| `0x84` | from worker | `window` | `{"window_id":id,"utt":id,"from_t":ms,"to_t":ms,"forced_prefix":"…","kind":"partial"\|"final"\|"cap"}` |
| `0x85` | from worker | `partial` | `{"window_id":id,"utt":id,"committed":"…","tail":"…"}` |
| `0x86` | from worker | `final` | `{"utt":id,"text":"…","words":[{"w":"…","t0":ms,"t1":ms}],"script_share":0..1}` |
| `0x87` | from worker | `xlit_result` | `{"id":id,"text":"…"}` |
| `0x88` | from worker | `heartbeat` | `{"load":0..1,"rss":kib}` |
| `0x8F` | from worker | `error` | `{"code":"engine_load"\|"ort"\|"frame"\|"version"\|"xlit","msg":"…","id":id,"utt":id}` |

Ids and times are unsigned 64-bit integers; times are milliseconds on `cay.exe`'s capture clock.
`engine` is `relay` when `cay.exe` decodes with Srota in its own `llama-server` child and relays
the raw text in `raw_text`, and `moonshine` in English-only mode, where the worker decodes on the
CPU itself.

### Field rules

Checked on decode and on encode, so neither side can send a frame the other refuses.

| Frame | Rule |
| --- | --- |
| `hello` (both) | `v` is 1; no other field is read from a `hello` with another version |
| `hello` (to worker) | each `threads` value 1 to 16; at most 512 `hotwords`, each 1 to 64 bytes with no control characters |
| `eot` | `p` from 0 to 1 |
| `window` | `from_t` ≤ `to_t`, and the window spans at most 25 s |
| `final` | `script_share` from 0 to 1; each `words[].w` non-empty; `t0` and `t1` optional, `t0` ≤ `t1` when both are given |
| `heartbeat` | `load` from 0 to 1 (the worker's share of the machine's CPU time since the last heartbeat) |
| `error` | `msg` at most 256 bytes, written by the worker, never content; `id` only when the error answers one `xlit` request, `utt` only when it ends one utterance |
| every JSON frame | no unknown or duplicate keys; every listed field present except `words[].t0`/`t1` and `error`'s `id` and `utt` |

## Rules

- `hello` is the first frame each way. A first frame other than `hello`, or a malformed `hello`,
  stops the worker (exit code 2). A version other than 1 stops it with an `error` of code
  `version` and exit code 3.
- A frame of an undefined type is logged by its type byte and skipped.
- A known frame whose payload breaks a rule gets an `error` of code `frame` and is skipped; the
  stream goes on, since its length was valid. A frame that travels the wrong way gets the same.
- A length outside the type's limit, or a pipe closed inside a frame, stops the worker with an
  `error` of code `frame` and exit code 2: the stream cannot be resynchronised.
- `shutdown`, or `cay.exe` closing the worker's stdin, ends the worker with exit code 0. A failed
  write to stdout ends it with exit code 1.
- The worker reads `audio` only between an utterance's `utt_start` and `utt_end` and drops any
  other audio frame. It buffers nothing before `utt_start`: `cay.exe` holds the audio in its own
  ring buffer until the worker is ready, then sends `utt_start` before the utterance's first frame.
- The worker reads frames at most 16 ahead of handling them; past that it stops reading, so a
  peer that writes faster than the worker answers waits in the pipe instead of growing the
  worker's memory.
- The worker sends a `heartbeat` for each `ping`, and every second while a session-mode
  utterance is open (from `utt_start` with `mode` `session` until its `utt_end`).

## The voice

`cay-stt --voice <folder>` is another process with the same framing and frames of its own (`proto::voice`). Their payloads
are plain bytes, so they are not in the fixture. Everything else that arrives is skipped.

| Type | Direction | Payload |
| --- | --- | --- |
| `0x10` say | to the voice | One byte for the mood (0 plain, 1 happy, 2 soft), then the line as UTF-8. It ends the line before it, and an empty line only does that. |
| `0x90` ready | from the voice | Empty. Sent once, when it has loaded. |
| `0x91` sound | from the voice | The next piece of the line, 24 kHz mono signed 16-bit little-endian PCM, at most 64 KiB. |
| `0x92` said | from the voice | Empty. Sent once for each `say`, in order, also for one that was cut off or can't be said. |

It exits with 0 when its stdin closes, and with 1 when it can't load the voice or write to its stdout.

## What the worker does today

The worker loads no speech engine yet. It answers `hello` with its private commit in `rss_kb` and
`ready` true when it holds the IndicXlit model, which it loads from the folder `--xlit` names; it
sends heartbeats (with `load` 0, which is not measured yet), accepts `audio` frames and drops them
unread, and answers `utt_start` and `raw_text` with an `error` of code `engine_load` naming the
utterance. It answers `xlit` with an `xlit_result` holding the text with each Devanagari span in
Latin letters, the hand-set table first and then the model's greedy loop, Devanagari digits as
digits, a danda as a full stop and everything else unchanged. With no model, or when the model
fails, `xlit` gets an `error` of code `xlit` naming the request's `id`.

## Privacy

- The worker never opens a network connection and never writes audio or text to disk; its
  source names no networking or file-writing API, and reads only its hashed model files,
  which a test checks. The same holds for the voice.
- Text a user said or a model wrote (`hotwords`, `raw_text`, `xlit`, `window.forced_prefix`,
  `partial`, `final`, `xlit_result`) is held in a type whose `Debug` output is only its length,
  and audio's `Debug` shows no samples. Decode errors carry the frame name, an error category and
  a column, never the JSON parser's message, which can quote a value.
- Log lines name frames, type bytes and error kinds only.

## Fixture

`evals/stt-frames.jsonl` holds one line per frame type:
`{"name", "type", "dir": "to_stt"|"from_stt", "hex", "fields"}`, where `hex` is the whole frame
(header and payload) and `fields` the decoded payload (for `audio`, `{"samples": [320 values]}`).
Both implementations' tests check that the fixture covers every type exactly once, that each
`hex` decodes to its `fields`, and that the decoded frame encodes back to the same bytes.
