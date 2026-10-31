// The same tests run against both copies of the protocol (cay-stt and cay-core::speech::proto).

use super::*;
use proptest::prelude::*;
use serde_json::Value;

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../evals/stt-frames.jsonl"
));

fn unhex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}

fn read_one(bytes: &[u8]) -> Result<Option<Frame>, ProtoError> {
    let mut r = bytes;
    match read_raw(&mut r)? {
        Some(raw) => Frame::decode(&raw).map(Some),
        None => Ok(None),
    }
}

fn frame_bytes(ty: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len().to_le_bytes();
    let mut out = vec![ty, len[0], len[1], len[2]];
    out.extend_from_slice(payload);
    out
}

fn fixture() -> Vec<Value> {
    FIXTURE
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("fixture line is JSON"))
        .collect()
}

#[test]
fn fixture_has_one_line_per_frame_type() {
    let mut seen: Vec<u8> = fixture()
        .iter()
        .map(|l| u8::try_from(l["type"].as_u64().expect("type")).expect("u8"))
        .collect();
    seen.sort_unstable();
    let mut all = ty::ALL.to_vec();
    all.sort_unstable();
    assert_eq!(seen, all);
}

#[test]
fn fixture_lines_decode_to_their_fields_and_encode_to_their_bytes() {
    for line in fixture() {
        let name = line["name"].as_str().expect("name");
        let bytes = unhex(line["hex"].as_str().expect("hex"));
        let mut r = bytes.as_slice();
        let raw = read_raw(&mut r).expect(name).expect(name);
        assert!(r.is_empty(), "{name}: trailing bytes");
        assert_eq!(u64::from(raw.ty), line["type"].as_u64().expect("type"));
        assert_eq!(name_of(raw.ty), Some(name));
        assert_eq!(
            is_to_stt(raw.ty),
            line["dir"].as_str() == Some("to_stt"),
            "{name}"
        );

        let frame = Frame::decode(&raw).expect(name);
        assert_eq!(frame.name(), name);
        let fields = &line["fields"];
        match &frame {
            Frame::Audio(Pcm(pcm)) => {
                let samples: Vec<i64> = fields["samples"]
                    .as_array()
                    .expect("samples")
                    .iter()
                    .map(|v| v.as_i64().expect("sample"))
                    .collect();
                let decoded: Vec<i64> = pcm.iter().map(|&s| i64::from(s)).collect();
                assert_eq!(decoded, samples);
            }
            _ => {
                let payload: Value = serde_json::from_slice(&raw.payload).expect(name);
                assert_eq!(&payload, fields, "{name}");
            }
        }
        assert_eq!(frame.encode().expect(name), bytes, "{name}: re-encoding");
    }
}

#[test]
fn clean_eof_is_none_and_a_cut_frame_is_truncated() {
    assert!(matches!(read_one(&[]), Ok(None)));
    let bytes = Frame::Ping.encode().unwrap();
    for cut in 1..bytes.len() {
        assert!(
            matches!(read_one(&bytes[..cut]), Err(ProtoError::Truncated)),
            "cut at {cut}"
        );
    }
}

#[test]
fn oversized_lengths_are_rejected_before_the_payload_is_read() {
    // Only the header is present: a check after reading would report Truncated instead.
    let len = (MAX_JSON_PAYLOAD + 1).to_le_bytes();
    let header = [ty::RAW_TEXT, len[0], len[1], len[2]];
    assert!(matches!(
        read_one(&header),
        Err(ProtoError::BadLength { ty: ty::RAW_TEXT, len }) if len == MAX_JSON_PAYLOAD + 1
    ));
    assert!(matches!(
        read_one(&[0x42, 0xFF, 0xFF, 0xFF]),
        Err(ProtoError::BadLength { .. })
    ));
    for n in [0, 1, AUDIO_BYTES - 1, AUDIO_BYTES + 1] {
        let len = n.to_le_bytes();
        assert!(matches!(
            read_one(&[ty::AUDIO, len[0], len[1], len[2]]),
            Err(ProtoError::BadLength { ty: ty::AUDIO, .. })
        ));
    }
}

#[test]
fn encode_refuses_a_payload_over_the_limit() {
    let f = Frame::RawText(RawText {
        window_id: 1,
        utt: 1,
        text: Text::new("a".repeat(MAX_JSON_PAYLOAD)),
        is_final: false,
    });
    assert!(matches!(f.encode(), Err(ProtoError::BadLength { .. })));
}

#[test]
fn unknown_types_are_read_whole_and_refused_on_decode() {
    let bytes = frame_bytes(0x42, b"{}");
    let mut r = bytes.as_slice();
    let raw = read_raw(&mut r).unwrap().unwrap();
    assert!(r.is_empty());
    assert!(matches!(
        Frame::decode(&raw),
        Err(ProtoError::UnknownType(0x42))
    ));
}

#[test]
fn hello_version_mismatch_is_its_own_error() {
    let p = br#"{"v":2,"engine":"relay","future":true}"#;
    for t in [ty::HELLO, ty::HELLO_REPLY] {
        assert!(matches!(
            read_one(&frame_bytes(t, p)),
            Err(ProtoError::Version { got: 2 })
        ));
    }
}

#[test]
fn malformed_and_invalid_payloads_are_rejected() {
    let hello = |rest: &str| {
        format!(
            r#"{{"v":1,"engine":"relay","threads":{{"vad":1,"turn":1,"xlit":1,"engine":2}},"aec":true,"hotwords":{rest}}}"#
        )
    };
    let many = format!("[{}]", vec![r#""x""#; MAX_HOTWORDS + 1].join(","));
    let long = format!(r#"["{}"]"#, "x".repeat(MAX_HOTWORD_BYTES + 1));
    let cases: Vec<(u8, String)> = vec![
        (ty::UTT_START, r#"{"utt":1,"mode":"ptt"}"#.into()),
        (
            ty::UTT_START,
            r#"{"utt":1,"mode":"ptt","t0":1,"x":0}"#.into(),
        ),
        (
            ty::UTT_START,
            r#"{"utt":1,"utt":2,"mode":"ptt","t0":1}"#.into(),
        ),
        (ty::UTT_START, r#"{"utt":-1,"mode":"ptt","t0":1}"#.into()),
        (ty::UTT_START, r#"{"utt":1,"mode":"shout","t0":1}"#.into()),
        (ty::UTT_END, r#"{"utt":1,"t":1} x"#.into()),
        (ty::UTT_END, String::new()),
        (ty::SHUTDOWN, r#"{"now":true}"#.into()),
        (ty::PING, "[]".into()),
        (ty::HELLO, hello(&many)),
        (ty::HELLO, hello(&long)),
        (ty::HELLO, hello(r#"[""]"#)),
        (ty::HELLO, hello(r#"["a\nb"]"#)),
        (ty::HELLO, hello("[]").replace(r#""vad":1"#, r#""vad":0"#)),
        (
            ty::HELLO,
            hello("[]").replace(r#""engine":2"#, r#""engine":17"#),
        ),
        (ty::HELLO, hello("[]").replace("relay", "nemotron")),
        (
            ty::EOT,
            r#"{"utt":1,"verdict":"complete","p":1.5,"t":1}"#.into(),
        ),
        (
            ty::EOT,
            r#"{"utt":1,"verdict":"complete","p":-0.1,"t":1}"#.into(),
        ),
        (
            ty::WINDOW,
            r#"{"window_id":1,"utt":1,"from_t":10,"to_t":5,"forced_prefix":"","kind":"partial"}"#
                .into(),
        ),
        (
            ty::WINDOW,
            r#"{"window_id":1,"utt":1,"from_t":0,"to_t":25001,"forced_prefix":"","kind":"cap"}"#
                .into(),
        ),
        (
            ty::FINAL,
            r#"{"utt":1,"text":"a","words":[{"w":"a","t0":9,"t1":3}],"script_share":1.0}"#.into(),
        ),
        (
            ty::FINAL,
            r#"{"utt":1,"text":"a","words":[{"w":""}],"script_share":1.0}"#.into(),
        ),
        (
            ty::FINAL,
            r#"{"utt":1,"text":"a","words":[],"script_share":2.0}"#.into(),
        ),
        (ty::HEARTBEAT, r#"{"load":7.0,"rss":1}"#.into()),
        (
            ty::ERROR,
            format!(
                r#"{{"code":"ort","msg":"{}"}}"#,
                "m".repeat(MAX_ERROR_MSG_BYTES + 1)
            ),
        ),
        (ty::ERROR, r#"{"code":"teapot","msg":""}"#.into()),
        (
            ty::RAW_TEXT,
            r#"{"window_id":1,"utt":1,"text":"a","is_final":1}"#.into(),
        ),
    ];
    for (ty, payload) in cases {
        let r = read_one(&frame_bytes(ty, payload.as_bytes()));
        assert!(
            matches!(
                r,
                Err(ProtoError::Json { .. }
                    | ProtoError::Invalid { .. }
                    | ProtoError::NotCanonical { .. })
            ),
            "{ty:#04x} {payload}: {r:?}"
        );
    }
    // Valid JSON, valid values, but not the one canonical byte form.
    for (ty, payload) in [
        (ty::UTT_END, r#"{ "utt":1,"t":2}"#),
        (ty::UTT_END, r#"{"t":2,"utt":1}"#),
        (ty::UTT_END, "[1,2]"),
        (
            ty::FINAL,
            r#"{"utt":1,"text":"a","words":[{"w":"a","t0":null}],"script_share":1.0}"#,
        ),
        (
            ty::FINAL,
            r#"{"utt":1,"text":"a","words":[],"script_share":1}"#,
        ),
        (ty::XLIT, r#"{"id":1,"text":"\u0061"}"#),
    ] {
        let r = read_one(&frame_bytes(ty, payload.as_bytes()));
        assert!(
            matches!(r, Err(ProtoError::NotCanonical { .. })),
            "{payload}: {r:?}"
        );
    }
    // Invalid UTF-8 inside a JSON string.
    let bad = frame_bytes(ty::XLIT, b"{\"id\":1,\"text\":\"\xff\"}");
    assert!(matches!(read_one(&bad), Err(ProtoError::Json { .. })));
}

#[test]
fn content_never_reaches_debug_or_errors() {
    let secret = "bhai ko bhej do mera password";
    let frames = [
        Frame::RawText(RawText {
            window_id: 1,
            utt: 1,
            text: secret.into(),
            is_final: true,
        }),
        Frame::Final(Final {
            utt: 1,
            text: secret.into(),
            words: vec![Word {
                w: secret.into(),
                t0: None,
                t1: None,
            }],
            script_share: 1.0,
        }),
        Frame::Partial(Partial {
            window_id: 1,
            utt: 1,
            committed: secret.into(),
            tail: secret.into(),
        }),
    ];
    for f in &frames {
        assert!(!format!("{f:?}").contains("bhej"), "{}", f.name());
        let raw = RawFrame {
            ty: f.ty(),
            payload: f.encode().unwrap()[HEADER_LEN..].to_vec(),
        };
        assert!(!format!("{raw:?}").contains("bhej"));
    }
    let audio = Frame::Audio(Pcm(Box::new([1234; AUDIO_SAMPLES])));
    assert!(!format!("{audio:?}").contains("1234"));

    // A wrong-typed value: serde_json's own message would quote it.
    let p = format!(r#"{{"utt":"{secret}","mode":"ptt","t0":1}}"#);
    let e = read_one(&frame_bytes(ty::UTT_START, p.as_bytes())).unwrap_err();
    assert!(!e.to_string().contains("bhej") && !format!("{e:?}").contains("bhej"));
    let p = format!(r#"{{"utt":1,"mode":"{secret}","t0":1}}"#);
    let e = read_one(&frame_bytes(ty::UTT_START, p.as_bytes())).unwrap_err();
    assert!(!e.to_string().contains("bhej") && !format!("{e:?}").contains("bhej"));
}

#[test]
fn full_precision_floats_pass_the_canonical_check() {
    // A model's probability has all 17 significant digits; a best-effort float parser reads
    // some of them back one bit off, and the re-encoded bytes would then differ.
    let f = Frame::Eot(Eot {
        utt: 1,
        verdict: Verdict::Complete,
        p: 0.985_690_694_632_869_5,
        t: 1,
    });
    assert_eq!(read_one(&f.encode().unwrap()).unwrap().unwrap(), f);
}

#[test]
fn both_copies_are_the_same_code() {
    // Root-relative paths, so this identical file finds both copies from either crate.
    let copies = [
        (
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/cay-core/src/speech/proto.rs"
            )),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/cay-stt/src/proto.rs"
            )),
        ),
        (
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/cay-core/src/speech/proto/tests.rs"
            )),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/cay-stt/src/proto/tests.rs"
            )),
        ),
    ];
    for (core, stt) in copies {
        assert!(core == stt, "the two protocol copies differ");
    }
}

// Strategies.

fn text() -> impl Strategy<Value = Text> {
    proptest::collection::vec(any::<char>(), 0..24).prop_map(|c| Text::new(String::from_iter(c)))
}

fn hotword() -> impl Strategy<Value = Text> {
    proptest::collection::vec(
        prop_oneof![
            proptest::char::range('a', 'z'),
            proptest::char::range('A', 'Z'),
            proptest::char::range('\u{900}', '\u{97f}'),
            Just(' ')
        ],
        1..16,
    )
    .prop_map(|c| Text::new(String::from_iter(c)))
}

fn unit_f64() -> impl Strategy<Value = f64> {
    0.0..=1.0f64
}

fn threads() -> impl Strategy<Value = Threads> {
    let n = || 1..=MAX_THREADS;
    (n(), n(), n(), n()).prop_map(|(vad, turn, xlit, engine)| Threads {
        vad,
        turn,
        xlit,
        engine,
    })
}

fn engine() -> impl Strategy<Value = Engine> {
    prop_oneof![Just(Engine::Relay), Just(Engine::Moonshine)]
}

fn word() -> impl Strategy<Value = Word> {
    (
        text().prop_filter("non-empty", |t| !t.as_str().is_empty()),
        any::<Option<u32>>(),
        any::<Option<u32>>(),
    )
        .prop_map(|(w, a, b)| {
            let (t0, t1) = match (a, b) {
                (Some(a), Some(b)) => (Some(u64::from(a.min(b))), Some(u64::from(a.max(b)))),
                (a, b) => (a.map(u64::from), b.map(u64::from)),
            };
            Word { w, t0, t1 }
        })
}

fn frame() -> impl Strategy<Value = Frame> {
    prop_oneof![
        (
            engine(),
            threads(),
            any::<bool>(),
            proptest::collection::vec(hotword(), 0..8)
        )
            .prop_map(|(engine, threads, aec, hotwords)| Frame::Hello(Hello {
                v: VERSION,
                engine,
                threads,
                aec,
                hotwords
            })),
        proptest::collection::vec(any::<i16>(), AUDIO_SAMPLES)
            .prop_map(|s| { Frame::Audio(Pcm(Box::new(s.try_into().expect("320 samples")))) }),
        (
            any::<u64>(),
            prop_oneof![Just(Mode::Ptt), Just(Mode::Session)],
            any::<u64>()
        )
            .prop_map(|(utt, mode, t0)| Frame::UttStart(UttStart { utt, mode, t0 })),
        (any::<u64>(), any::<u64>()).prop_map(|(utt, t)| Frame::UttEnd(UttEnd { utt, t })),
        (any::<u64>(), any::<u64>(), text(), any::<bool>()).prop_map(
            |(window_id, utt, text, is_final)| Frame::RawText(RawText {
                window_id,
                utt,
                text,
                is_final
            })
        ),
        (any::<u64>(), text()).prop_map(|(id, text)| Frame::Xlit(Xlit { id, text })),
        Just(Frame::Shutdown),
        Just(Frame::Ping),
        (engine(), any::<bool>(), any::<u64>()).prop_map(|(engine, ready, rss_kb)| {
            Frame::HelloReply(HelloReply {
                v: VERSION,
                engine,
                ready,
                rss_kb,
            })
        }),
        (
            prop_oneof![Just(VadState::Speech), Just(VadState::Silence)],
            any::<u64>()
        )
            .prop_map(|(state, t)| Frame::Vad(Vad { state, t })),
        (
            any::<u64>(),
            prop_oneof![Just(Verdict::Complete), Just(Verdict::Incomplete)],
            unit_f64(),
            any::<u64>()
        )
            .prop_map(|(utt, verdict, p, t)| Frame::Eot(Eot { utt, verdict, p, t })),
        (
            any::<u64>(),
            any::<u64>(),
            0..=u64::MAX - MAX_WINDOW_MS,
            0..=MAX_WINDOW_MS,
            text(),
            prop_oneof![
                Just(WindowKind::Partial),
                Just(WindowKind::Final),
                Just(WindowKind::Cap)
            ]
        )
            .prop_map(|(window_id, utt, from_t, span, forced_prefix, kind)| {
                Frame::Window(Window {
                    window_id,
                    utt,
                    from_t,
                    to_t: from_t + span,
                    forced_prefix,
                    kind,
                })
            }),
        (any::<u64>(), any::<u64>(), text(), text()).prop_map(
            |(window_id, utt, committed, tail)| Frame::Partial(Partial {
                window_id,
                utt,
                committed,
                tail
            })
        ),
        (
            any::<u64>(),
            text(),
            proptest::collection::vec(word(), 0..6),
            unit_f64()
        )
            .prop_map(|(utt, text, words, script_share)| Frame::Final(Final {
                utt,
                text,
                words,
                script_share
            })),
        (any::<u64>(), text()).prop_map(|(id, text)| Frame::XlitResult(Xlit { id, text })),
        (unit_f64(), any::<u64>())
            .prop_map(|(load, rss)| Frame::Heartbeat(Heartbeat { load, rss })),
        (
            prop_oneof![
                Just(ErrorCode::EngineLoad),
                Just(ErrorCode::Ort),
                Just(ErrorCode::Frame),
                Just(ErrorCode::Version),
                Just(ErrorCode::Xlit)
            ],
            "[ -~]{0,40}",
            any::<Option<u64>>(),
            any::<Option<u64>>()
        )
            .prop_map(|(code, msg, id, utt)| Frame::Error(ErrorFrame {
                code,
                msg,
                id,
                utt
            })),
    ]
}

proptest! {
    #[test]
    fn a_stream_of_frames_reads_back_in_order(frames in proptest::collection::vec(frame(), 0..8)) {
        let mut bytes = Vec::new();
        for f in &frames {
            write_frame(&mut bytes, f).unwrap();
        }
        let mut r = bytes.as_slice();
        for f in &frames {
            let raw = read_raw(&mut r).unwrap().unwrap();
            prop_assert_eq!(raw.ty, f.ty());
            prop_assert_eq!(&Frame::decode(&raw).unwrap(), f);
        }
        prop_assert!(read_raw(&mut r).unwrap().is_none());
    }

    #[test]
    fn decoded_frames_re_encode_to_the_same_bytes(f in frame()) {
        let bytes = f.encode().unwrap();
        let back = read_one(&bytes).unwrap().unwrap();
        prop_assert_eq!(back.encode().unwrap(), bytes);
    }

    #[test]
    fn random_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let mut r = bytes.as_slice();
        while let Ok(Some(raw)) = read_raw(&mut r) {
            let _ = Frame::decode(&raw);
        }
    }

    #[test]
    fn corrupted_frames_never_panic(f in frame(), flips in proptest::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..6)) {
        let mut bytes = f.encode().unwrap();
        for (i, b) in flips {
            let i = i.index(bytes.len());
            bytes[i] = b;
        }
        let mut r = bytes.as_slice();
        while let Ok(Some(raw)) = read_raw(&mut r) {
            let _ = Frame::decode(&raw);
        }
    }
}
