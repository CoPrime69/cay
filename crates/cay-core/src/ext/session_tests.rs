//! The session after `admit`, against a fake pipe and a scripted extension.

use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::fakes::FakeIpc;
use cay_platform::{Acl, BRIDGE_PIPE, Conn, Ipc, Listener, MAX_FRAME, read_frame, write_frame};
use cay_skill_api::ids::{ElemId, ListVersion, ProfileId, ShortId, TabId};
use cay_skill_api::skill::{
    ElemHint, ElemState, ExtError, ExtErrorCode, ExtensionApi, PageAction, PageOp, ReadReq,
    TypeMode,
};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::session::version;
use super::*;

const WAIT: Duration = Duration::from_secs(5);

struct Rig {
    ipc: FakeIpc,
    listener: Listener,
    sessions: ExtSessions,
    events: Receiver<ExtEvent>,
}

fn rig() -> Rig {
    let ipc = FakeIpc::default();
    ipc.state().client_image = "C:/Cay/cay-bridge.exe".into();
    let listener = ipc.listen(BRIDGE_PIPE, Acl::CurrentUser).unwrap();
    let (tx, events) = sync_channel(4);
    let n = Arc::new(Mutex::new(0));
    let sessions = ExtSessions::new(
        Versions {
            app: "1.0.0",
            min_ext: "1.0.0",
        },
        Box::new(move || {
            let mut n = n.lock().unwrap();
            *n += 1;
            format!("session-{n}")
        }),
        tx,
    );
    Rig {
        ipc,
        listener,
        sessions,
        events,
    }
}

fn hello(profile: &str, ext: &str, min_app: &str) -> Vec<u8> {
    json!({"v":1,"id":1,"t":"hello","ext":ext,"min_app":min_app,"profile":profile,"chrome":"142.0.0.0","caps":["read"]})
        .to_string()
        .into_bytes()
}

impl Rig {
    /// A bridge that has said this hello, with its server end being served.
    fn connect(&self, hello: &[u8]) -> Conn {
        let mut c = self.ipc.connect(BRIDGE_PIPE).unwrap();
        write_frame(&mut c.writer, hello).unwrap();
        let conn = self.listener.incoming.recv_timeout(WAIT).unwrap();
        let (s, ipc) = (self.sessions.clone(), self.ipc.clone());
        thread::spawn(move || {
            let _ = s.serve(&ipc, conn, Path::new("C:/Cay"), |p| p != "Nope");
        });
        c
    }

    /// As `connect`, and the extension has read its `hello.ok`.
    fn live(&self, profile: &str) -> (Conn, Value) {
        let mut c = self.connect(&hello(profile, "1.0.0", "1.0.0"));
        let ok = next(&mut c);
        assert_eq!(ok["t"], "hello.ok", "{ok}");
        (c, ok)
    }

    fn client(&self, profile: &str) -> ExtClient {
        self.sessions.client(&ProfileId(profile.into()))
    }

    fn is_live(&self, profile: &str) -> bool {
        self.sessions
            .live_profiles()
            .contains(&ProfileId(profile.into()))
    }
}

fn next(c: &mut Conn) -> Value {
    serde_json::from_slice(&read_frame(&mut c.reader).unwrap().unwrap()).unwrap()
}

fn send(c: &mut Conn, v: Value) {
    write_frame(&mut c.writer, v.to_string().as_bytes()).unwrap();
}

/// A fake extension that answers one request.
fn answer_one(
    mut c: Conn,
    f: impl FnOnce(&Value) -> Value + Send + 'static,
) -> thread::JoinHandle<(Conn, Value)> {
    thread::spawn(move || {
        let q = next(&mut c);
        let mut r = f(&q);
        r["id"] = q["id"].clone();
        r["v"] = json!(1);
        if r.get("t").is_none() {
            r["t"] = json!(format!("{}.ok", q["t"].as_str().unwrap()));
        }
        send(&mut c, r);
        (c, q)
    })
}

fn wait_gone(r: &Rig, profile: &str) {
    let end = Instant::now() + WAIT;
    while r.is_live(profile) {
        assert!(Instant::now() < end, "still live");
        thread::sleep(Duration::from_millis(5));
    }
}

const READ: ReadReq = ReadReq {
    max_elems: 60,
    max_tokens: 250,
};

fn e(c: char) -> ElemId {
    ElemId(ShortId::parse(c).unwrap())
}

fn click() -> PageAction {
    PageAction {
        op: PageOp::Click,
        id: e('a'),
        arg: None,
    }
}

#[test]
fn hello_ok_echoes_the_id_and_names_this_build_and_a_session() {
    let r = rig();
    let (_c, ok) = r.live("Profile 2");
    assert_eq!(ok["v"], 1);
    assert_eq!(ok["id"], 1);
    assert_eq!(ok["app"], "1.0.0");
    assert_eq!(ok["min_ext"], "1.0.0");
    assert_eq!(ok["session"], "session-1");
    assert_eq!(
        ok["want_events"],
        json!(["page.changed", "tab.closed", "perm.granted", "perm.denied"])
    );
}

#[test]
fn an_old_extension_or_a_too_new_one_is_told_and_stays_for_hello_only() {
    let r = rig();
    let mut c = r.connect(&hello("Profile 2", "0.9.9", "1.0.0"));
    let f = next(&mut c);
    assert_eq!(f["t"], "hello.fail");
    assert_eq!(f["reason"], "ext_too_old");
    assert_eq!(f["min_ext"], "1.0.0");
    let client = r.client("Profile 2");
    assert_eq!(
        client.tabs_list(None, false),
        Err(ExtError::VersionMismatch {
            min_ext: "1.0.0".into()
        })
    );
    // Anything but a hello is not answered; a good hello on the same connection is.
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"tab.closed","tab":1}),
    );
    write_frame(&mut c.writer, &hello("Nope", "1.0.0", "1.0.0")).unwrap();
    write_frame(&mut c.writer, &hello("Profile 2", "1.0.0", "2.0.0")).unwrap();
    let f = next(&mut c);
    assert_eq!(f["reason"], "app_too_old");
    assert_eq!(
        client.tabs_list(None, false),
        Err(ExtError::AppTooOld {
            min_app: "2.0.0".into()
        })
    );
    write_frame(&mut c.writer, &hello("Profile 2", "1.0.0", "1.0.0")).unwrap();
    assert_eq!(next(&mut c)["t"], "hello.ok");
    assert!(r.is_live("Profile 2"));
}

#[test]
fn a_version_that_does_not_parse_fails_the_check() {
    let r = rig();
    let mut c = r.connect(&hello("Profile 2", "banana", "1.0.0"));
    assert_eq!(next(&mut c)["reason"], "ext_too_old");
    let mut c = r.connect(&hello("Profile 3", "1.0.0", ""));
    assert_eq!(next(&mut c)["reason"], "app_too_old");
}

#[test]
fn versions_compare_as_numbers_and_the_unreleased_form_is_allowed() {
    assert!(version("1.10.0") > version("1.9.0"));
    assert_eq!(version("1.2.3"), Some([1, 2, 3, 0]));
    assert_eq!(version("0.0.0.1"), Some([0, 0, 0, 1]));
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4.5",
        "a.b.c",
        "1.2.-3",
        "1..2",
        " 1.2.3",
        "+1.2.3",
    ] {
        assert_eq!(version(bad), None, "{bad:?}");
    }
}

#[test]
fn a_request_carries_the_envelope_and_its_reply_comes_back() {
    let r = rig();
    let (c, _) = r.live("Profile 2");
    let h = answer_one(
        c,
        |_| json!({"tabs":[{"tab":7,"url":"https://a.example/","title_len":3,"title":"abc","active":true}]}),
    );
    let tabs = r
        .client("Profile 2")
        .tabs_list(Some("a.example"), true)
        .unwrap();
    let (_, q) = h.join().unwrap();
    assert_eq!(q["v"], 1);
    assert_eq!(q["t"], "tabs.list");
    assert!(q["id"].as_u64().unwrap() > 1);
    assert_eq!(q["site"], "a.example");
    assert_eq!(q["want_titles"], true);
    assert_eq!(tabs[0].tab, TabId(7));
    assert_eq!(tabs[0].title.as_deref(), Some("abc"));
    assert!(tabs[0].active);
}

type Call = Box<dyn Fn(&ExtClient) + Send>;

#[test]
fn each_call_sends_the_fields_the_extension_reads() {
    let r = rig();
    let v = ListVersion(9);
    let cases: Vec<(&str, Value, Call, Value)> = vec![
        (
            "tabs.open",
            json!({"url":"https://a.example/","background":true}),
            Box::new(|c| assert_eq!(c.tabs_open("https://a.example/", true), Ok(TabId(3)))),
            json!({"tab":3}),
        ),
        (
            "tabs.focus",
            json!({"tab":3}),
            Box::new(|c| c.tabs_focus(TabId(3)).unwrap()),
            json!({}),
        ),
        (
            "tabs.close",
            json!({"tab":3}),
            Box::new(|c| c.tabs_close(TabId(3)).unwrap()),
            json!({}),
        ),
        (
            "page.act",
            json!({"tab":3,"version":9,"actions":[{"op":"select","id":"a","arg":"Large"}]}),
            Box::new(move |c| {
                let a = PageAction {
                    op: PageOp::Select,
                    id: e('a'),
                    arg: Some("Large".into()),
                };
                assert_eq!(c.page_act(TabId(3), v, &[a]), Ok(ListVersion(10)));
            }),
            json!({"done":1,"version":10}),
        ),
        (
            "page.type",
            json!({"tab":3,"version":9,"elem":"b","text":"hi","mode":"insert"}),
            Box::new(move |c| {
                assert_eq!(
                    c.page_type(TabId(3), v, e('b'), "hi", TypeMode::Insert),
                    Ok(ListVersion(10))
                );
            }),
            json!({"version":10}),
        ),
        (
            "page.wait",
            json!({"tab":3,"until":{"selector":"#a","url_prefix":"https://a"},"timeout_ms":50}),
            Box::new(|c| {
                let until = cay_skill_api::skill::WaitCond {
                    selector: Some("#a".into()),
                    url_prefix: Some("https://a".into()),
                    text: None,
                };
                assert_eq!(
                    c.page_wait(TabId(3), &until, Duration::from_millis(50)),
                    Ok((true, ListVersion(4)))
                );
            }),
            json!({"matched":true,"version":4}),
        ),
        (
            "perm.request",
            json!({"origin":"https://a.example"}),
            Box::new(|c| c.perm_request("https://a.example").unwrap()),
            json!({}),
        ),
    ];
    for (t, want, call, reply) in cases {
        let (c, _) = r.live("Profile 2");
        let h = answer_one(c, move |_| reply);
        call(&r.client("Profile 2"));
        let (_, q) = h.join().unwrap();
        assert_eq!(q["t"], t);
        for (k, v) in want.as_object().unwrap() {
            assert_eq!(&q[k], v, "{t}.{k}");
        }
    }
}

#[test]
fn a_read_builds_the_list_and_treats_what_the_page_wrote_as_data() {
    let r = rig();
    let (c, _) = r.live("Profile 2");
    let mut elems = vec![
        json!({"id":"0","role":"button","name":"Send","state":"disabled","hint":"submit","rect":[1,2,3,4]}),
        json!({"id":"1","role":"evil\nrole","name":"x".repeat(100)}),
        json!({"id":"2","role":"textbox","name":"secret label","hint":"password"}),
    ];
    for i in 3..62 {
        elems.push(json!({"id":ShortId(i).symbol().to_string(),"role":"link","name":"n"}));
    }
    let h = answer_one(
        c,
        move |_| json!({"version":77,"url":"https://a.example/","elems":elems}),
    );
    let l = r.client("Profile 2").page_read(TabId(1), &READ).unwrap();
    let (_, q) = h.join().unwrap();
    assert_eq!(q["kind"], "elements");
    assert_eq!(q["max_elems"], 60);
    assert_eq!(q["max_tokens"], 250);
    assert_eq!(l.version, ListVersion(77));
    assert_eq!(l.elems[0].state, Some(ElemState::Disabled));
    assert_eq!(l.elems[0].hint, Some(ElemHint::Submit));
    assert_eq!(l.elems[1].role, "generic");
    assert_eq!(l.elems[1].name.chars().count(), 40);
    assert_eq!(l.elems[2].name, "<redacted>");
    assert!(l.elems.len() <= 60);
    assert!(cay_skill_api::skill::estimate_tokens(&l.render()) <= 250);
}

#[test]
fn a_read_with_bad_ids_is_refused_not_guessed() {
    for elems in [
        json!([{"id":"ab","role":"link","name":"x"}]),
        json!([{"id":"-","role":"link","name":"x"}]),
        json!([{"id":"a","role":"link","name":"x"},{"id":"a","role":"link","name":"y"}]),
        json!("nope"),
    ] {
        let r = rig();
        let (c, _) = r.live("Profile 2");
        let _h = answer_one(c, move |_| json!({"version":1,"url":"u","elems":elems}));
        assert_eq!(
            r.client("Profile 2").page_read(TabId(1), &READ),
            Err(ExtError::Code(ExtErrorCode::Malformed))
        );
    }
}

#[test]
fn error_codes_map_and_unknown_codes_refuse() {
    for (code, want) in [
        ("stale_version", ExtError::Code(ExtErrorCode::StaleVersion)),
        ("redacted", ExtError::Code(ExtErrorCode::Redacted)),
        ("no_permission", ExtError::Code(ExtErrorCode::NoPermission)),
        ("no_tab", ExtError::Code(ExtErrorCode::NoTab)),
        ("unknown_type", ExtError::Code(ExtErrorCode::UnknownType)),
        (
            "adapter_missing",
            ExtError::Code(ExtErrorCode::AdapterMissing),
        ),
        (
            "adapter_failed",
            ExtError::Code(ExtErrorCode::AdapterFailed),
        ),
        ("too_large", ExtError::Code(ExtErrorCode::TooLarge)),
        ("cay_down", ExtError::Code(ExtErrorCode::CayDown)),
        ("refused", ExtError::Code(ExtErrorCode::Refused)),
        ("timeout", ExtError::Timeout),
        ("something_new", ExtError::Code(ExtErrorCode::Refused)),
    ] {
        let r = rig();
        let (c, _) = r.live("P");
        let _h = answer_one(c, move |_| json!({"t":"error","code":code,"msg_len":0}));
        assert_eq!(r.client("P").tabs_focus(TabId(1)), Err(want), "{code}");
    }
}

#[test]
fn no_answer_times_out_and_a_late_reply_is_dropped() {
    let r = rig();
    let (mut c, _) = r.live("P");
    let client = r.client("P").with_deadline(Duration::from_millis(50));
    assert_eq!(client.tabs_focus(TabId(1)), Err(ExtError::Timeout));
    let late = next(&mut c);
    send(&mut c, json!({"v":1,"id":late["id"],"t":"tabs.focus.ok"}));
    let h = answer_one(c, |_| json!({}));
    assert_eq!(r.client("P").tabs_focus(TabId(1)), Ok(()));
    h.join().unwrap();
}

#[test]
fn a_reply_of_the_wrong_type_or_too_large_is_not_taken() {
    let r = rig();
    let (c, _) = r.live("P");
    let client = r.client("P").with_deadline(Duration::from_millis(100));
    let _h = answer_one(c, |_| json!({"t":"tabs.close.ok"}));
    assert_eq!(client.tabs_focus(TabId(1)), Err(ExtError::Timeout));

    let (c, _) = r.live("P");
    let _h = answer_one(c, |_| json!({"pad":"x".repeat(17 * 1024)}));
    assert_eq!(
        r.client("P").tabs_focus(TabId(1)),
        Err(ExtError::Code(ExtErrorCode::TooLarge))
    );
}

#[test]
fn a_frame_too_big_to_send_is_refused_and_leaves_the_session_up() {
    let r = rig();
    let (_c, _) = r.live("P");
    let big = "x".repeat(MAX_FRAME + 1);
    assert_eq!(
        r.client("P").tabs_open(&big, true),
        Err(ExtError::Code(ExtErrorCode::TooLarge))
    );
    assert!(r.is_live("P"));
}

#[test]
fn losing_the_pipe_fails_pending_requests_as_disconnected_and_reports_it() {
    let r = rig();
    let (mut c, _) = r.live("P");
    let client = r.client("P");
    let h = thread::spawn(move || client.tabs_focus(TabId(1)));
    let _ = next(&mut c);
    drop(c);
    assert_eq!(h.join().unwrap(), Err(ExtError::Disconnected));
    wait_gone(&r, "P");
    let got = r.events.recv_timeout(WAIT).unwrap();
    assert!(matches!(got, ExtEvent::Disconnected(p) if p == ProfileId("P".into())));
    assert_eq!(
        r.client("P").tabs_focus(TabId(1)),
        Err(ExtError::Disconnected)
    );
}

#[test]
fn a_reconnect_gets_a_new_session_and_ends_the_old_ones_requests() {
    let r = rig();
    let (mut old, ok1) = r.live("P");
    let client = r.client("P");
    let h = thread::spawn(move || client.tabs_focus(TabId(1)));
    let _ = next(&mut old);
    let (_new, ok2) = r.live("P");
    assert_ne!(ok1["session"], ok2["session"]);
    assert_eq!(h.join().unwrap(), Err(ExtError::Disconnected));
    // The old connection's end does not take down the new session.
    drop(old);
    thread::sleep(Duration::from_millis(50));
    assert!(r.is_live("P"));
}

#[test]
fn profiles_have_separate_sessions() {
    let r = rig();
    let (a, _) = r.live("A");
    let (mut b, _) = r.live("B");
    let h = answer_one(a, |_| json!({}));
    r.client("A").tabs_focus(TabId(1)).unwrap();
    assert_eq!(h.join().unwrap().1["tab"], 1);
    let short = r.client("B").with_deadline(Duration::from_millis(20));
    assert_eq!(short.tabs_focus(TabId(2)), Err(ExtError::Timeout));
    assert_eq!(next(&mut b)["tab"], 2);
    assert_eq!(
        r.client("C").tabs_focus(TabId(2)),
        Err(ExtError::Disconnected)
    );
}

#[test]
fn a_read_is_retried_once_after_a_reconnect_and_an_action_never() {
    let r = rig();
    let (mut c, _) = r.live("P");
    let client = r.client("P");
    let reader = thread::spawn(move || client.page_read(TabId(1), &READ));
    let _ = next(&mut c);
    drop(c);
    let (again, _) = r.live("P");
    let h = answer_one(again, |_| json!({"version":5,"url":"u","elems":[]}));
    assert_eq!(reader.join().unwrap().unwrap().version, ListVersion(5));
    let (mut c, _) = h.join().unwrap();

    let client = r.client("P");
    let act = thread::spawn(move || client.page_act(TabId(1), ListVersion(1), &[click()]));
    let _ = next(&mut c);
    drop(c);
    assert_eq!(act.join().unwrap(), Err(ExtError::Disconnected));
    let (mut third, _) = r.live("P");
    // Nothing was sent again on the new connection: the first frame is this probe.
    let probe = r.client("P").with_deadline(Duration::from_millis(20));
    assert_eq!(probe.tabs_focus(TabId(9)), Err(ExtError::Timeout));
    assert_eq!(next(&mut third)["t"], "tabs.focus");
}

#[test]
fn a_second_act_on_a_tab_is_refused_while_one_is_out_and_other_tabs_go_on() {
    let r = rig();
    let (mut c, _) = r.live("P");
    let client = r.client("P");
    let first = {
        let client = r.client("P");
        thread::spawn(move || client.page_act(TabId(1), ListVersion(1), &[click()]))
    };
    let q = next(&mut c);
    assert_eq!(
        client.page_act(TabId(1), ListVersion(1), &[click()]),
        Err(ExtError::Code(ExtErrorCode::TabBusy))
    );
    assert_eq!(
        client.page_type(TabId(1), ListVersion(1), e('a'), "x", TypeMode::Insert),
        Err(ExtError::Code(ExtErrorCode::TabBusy))
    );
    let short = client.with_deadline(Duration::from_millis(20));
    assert_eq!(
        short.page_act(TabId(2), ListVersion(1), &[click()]),
        Err(ExtError::Timeout)
    );
    assert_eq!(next(&mut c)["tab"], 2);
    send(
        &mut c,
        json!({"v":1,"id":q["id"],"t":"page.act.ok","done":1,"version":2}),
    );
    assert_eq!(first.join().unwrap(), Ok(ListVersion(2)));
    // The tab is free again.
    let short = r.client("P").with_deadline(Duration::from_millis(20));
    assert_eq!(
        short.page_act(TabId(1), ListVersion(1), &[click()]),
        Err(ExtError::Timeout)
    );
}

#[test]
fn a_hello_on_a_live_session_ends_it_and_changes_no_profile() {
    let r = rig();
    let (mut c, _) = r.live("P");
    write_frame(&mut c.writer, &hello("Other", "1.0.0", "1.0.0")).unwrap();
    wait_gone(&r, "P");
    assert!(!r.is_live("Other"));
}

#[test]
fn a_frame_of_another_protocol_version_or_an_oversized_length_ends_the_session() {
    let r = rig();
    let (mut c, _) = r.live("P");
    send(&mut c, json!({"v":2,"id":0,"t":"event","kind":"x"}));
    wait_gone(&r, "P");
    let (mut c, _) = r.live("P");
    std::io::Write::write_all(&mut c.writer, &(MAX_FRAME as u32 + 1).to_le_bytes()).unwrap();
    wait_gone(&r, "P");
}

#[test]
fn cay_down_with_id_zero_touches_nothing_and_an_unknown_type_is_answered() {
    let r = rig();
    let (mut c, _) = r.live("P");
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"error","code":"cay_down","msg_len":0}),
    );
    send(
        &mut c,
        json!({"v":1,"id":44,"t":"run.skill","skill":"whatsapp.send"}),
    );
    let f = next(&mut c);
    assert_eq!(f["t"], "error");
    assert_eq!(f["id"], 44);
    assert_eq!(f["code"], "unknown_type");
    assert!(r.is_live("P"));
}

#[test]
fn events_reach_the_coordinator_and_a_flood_never_blocks_the_reader() {
    let r = rig();
    let (mut c, _) = r.live("P");
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"page.changed","tab":3,"version":8}),
    );
    let got = r.events.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        got,
        ExtEvent::PageChanged {
            tab: TabId(3),
            version: ListVersion(8),
            ..
        }
    ));
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"tab.closed","tab":3}),
    );
    assert!(matches!(
        r.events.recv_timeout(WAIT).unwrap(),
        ExtEvent::TabClosed { tab: TabId(3), .. }
    ));
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"perm.granted","origin":"https://a.example"}),
    );
    let got = r.events.recv_timeout(WAIT).unwrap();
    assert!(!format!("{got:?}").contains("a.example"));
    assert!(matches!(got, ExtEvent::PermGranted { .. }));
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"perm.denied","origin":"https://a.example"}),
    );
    assert!(matches!(
        r.events.recv_timeout(WAIT).unwrap(),
        ExtEvent::PermDenied { .. }
    ));
    send(&mut c, json!({"v":1,"id":0,"t":"event","kind":"made.up"}));
    send(
        &mut c,
        json!({"v":1,"id":0,"t":"event","kind":"page.changed","tab":"x"}),
    );
    for i in 0..100 {
        send(
            &mut c,
            json!({"v":1,"id":0,"t":"event","kind":"page.changed","tab":3,"version":i}),
        );
    }
    let h = answer_one(c, |_| json!({}));
    r.client("P").tabs_focus(TabId(1)).unwrap();
    h.join().unwrap();
}

#[test]
fn a_refused_connection_returns_why_and_makes_no_session() {
    let r = rig();
    let mut c = r.ipc.connect(BRIDGE_PIPE).unwrap();
    write_frame(&mut c.writer, &hello("Nope", "1.0.0", "1.0.0")).unwrap();
    let conn = r.listener.incoming.recv_timeout(WAIT).unwrap();
    let got = r
        .sessions
        .serve(&r.ipc, conn, Path::new("C:/Cay"), |p| p != "Nope");
    assert_eq!(got, Err(Refused::UnknownProfile));
    assert!(!r.is_live("Nope"));
}

#[test]
fn local_state_maps_folders_and_emails_and_tolerates_gaps() {
    let m = ProfileMap::parse(
        br#"{"profile":{"info_cache":{"Default":{"user_name":"a@x.example"},"Profile 2":{},"Profile 3":{"user_name":""}}}}"#,
    );
    assert!(m.exists("Default") && m.exists("Profile 2") && !m.exists("Profile 9"));
    assert_eq!(m.folder_of_email("A@X.example"), Some("Default"));
    assert_eq!(m.folder_of_email(""), None);
    for bad in [&b"nope"[..], b"{}", br#"{"profile":3}"#] {
        assert!(!ProfileMap::parse(bad).exists("Default"));
    }
}

proptest! {
    /// Any frames at all on a live session: no panic, no second session, no other profile.
    #[test]
    fn arbitrary_frames_never_panic_or_invent_a_profile(
        frames in prop::collection::vec(prop::collection::vec(any::<u8>(), 1..80), 0..12),
    ) {
        let r = rig();
        let (mut c, _) = r.live("P");
        for f in &frames {
            let _ = write_frame(&mut c.writer, f);
        }
        drop(c);
        wait_gone(&r, "P");
        prop_assert!(r.sessions.live_profiles().is_empty());
    }

    #[test]
    fn version_order_is_the_order_of_the_numbers(a in any::<[u16; 3]>(), b in any::<[u16; 3]>()) {
        let s = |v: [u16; 3]| format!("{}.{}.{}", v[0], v[1], v[2]);
        prop_assert_eq!(version(&s(a)).cmp(&version(&s(b))), a.cmp(&b));
    }
}
