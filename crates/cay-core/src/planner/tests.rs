use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use cay_platform::fakes::Fakes;
use cay_platform::{ElemState, Element, ProcInfo};
use cay_skill_api::plan::{Plan, PlanSource};

use super::*;
use crate::exec::step::WorkerCmd;
use crate::exec::testkit::{args, line, plan, transcript};
use crate::sched::{TaskKind, TaskState};
use crate::screen::testkit::{
    App, K_EXTRA, K_SEND, OTHER_WINDOW, Ran, Setup, Stage, WINDOW, drive, element,
};

/// Answers from a script, and keeps what it was asked.
#[derive(Default)]
struct Scripted {
    says: Mutex<VecDeque<Result<String, UserText>>>,
    asked: Mutex<Vec<String>>,
    readied: Mutex<Vec<String>>,
    rested: Mutex<usize>,
}

impl Scripted {
    fn new(says: &[&str]) -> Scripted {
        let says = says.iter().map(|s| Ok((*s).to_owned())).collect();
        Scripted {
            says: Mutex::new(says),
            ..Scripted::default()
        }
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }
}

impl Mind for Scripted {
    fn ready(&self, system: &str) {
        self.readied.lock().unwrap().push(system.to_owned());
    }

    fn rest(&self) {
        *self.rested.lock().unwrap() += 1;
    }

    fn ask(&self, ask: &Ask, _: &CancelToken) -> Result<String, UserText> {
        self.asked.lock().unwrap().push(ask.user.to_owned());
        let next = self.says.lock().unwrap().pop_front();
        next.unwrap_or_else(|| Err(UserText("The script is over.".into())))
    }
}

fn goal(text: &str) -> Plan {
    plan(
        PlanSource::L0,
        &transcript(text),
        vec![line("t16.step", args(vec![]))],
    )
}

fn run(text: &str, app: App, planner: &Scripted, checker: &Scripted) -> (Ran, Stage, Fakes) {
    let plan = goal(text);
    drive(&plan, Setup::new(app), TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(planner, checker, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    })
}

fn link(key: u64, name: &str) -> Element {
    let y = 100 + i32::try_from(key).unwrap() * 30;
    let mut e = element(key, "link", name, (20, y, 100, 20));
    e.value = Some("https://example.com/next".into());
    e
}

fn links(names: &[&str]) -> App {
    let keys = K_EXTRA..;
    App {
        extra: keys.clone().zip(names).map(|(k, n)| link(k, n)).collect(),
        invokable: keys.take(names.len()).chain([K_SEND]).collect(),
        on_invoke: Some(Box::new(|a, _| a.messages.push("a new page".into()))),
        page_text: Some("The bill is 42 rupees.".into()),
        ..App::default()
    }
}

fn opened(f: &Fakes) -> Vec<String> {
    let calls = f.shell.log.calls();
    calls
        .into_iter()
        .filter(|c| c.starts_with("open"))
        .collect()
}

/// The number the list gives something.
fn number(prompt: &str, name: &str) -> String {
    let line = prompt.lines().find(|l| l.contains(&format!("\"{name}\"")));
    line.unwrap().split(' ').next().unwrap().to_owned()
}

/// The answer that clicks the one link there is.
fn click_on(name: &str) -> String {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("look", links(&[name]), &look, &look);
    format!("click {}", number(&look.asked()[1], name))
}

#[test]
fn a_goal_runs_step_by_step_and_ends_with_its_answer() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("tell me the bill", links(&["Bills"]), &look, &look);
    let n = number(&look.asked()[1], "Bills");

    let click = format!("click {n}");
    let planner = Scripted::new(&["here", &click, "done \"It is 42 rupees.\""]);
    let checker = Scripted::new(&["yes"]);
    let (r, s, _) = run("tell me the bill", links(&["Bills"]), &planner, &checker);
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(r.told, ["It is 42 rupees."]);
    assert!(r.titles.is_empty(), "a link needs no card");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    let asked = planner.asked();
    assert!(
        !asked[0].contains("Bills"),
        "the first question has no screen in it"
    );
    assert!(asked[1].contains("The bill is 42 rupees."), "{}", asked[1]);
    assert!(asked[2].contains("1. Clicked Bills"), "{}", asked[2]);
    assert!(checker.asked()[0].contains("Summary: It is 42 rupees."));
}

#[test]
fn a_done_the_checker_doubts_goes_back_once() {
    let planner = Scripted::new(&["here", "done \"ok\"", "done \"ok now\""]);
    let checker = Scripted::new(&["No, the page still says draft.", "yes"]);
    let (r, ..) = run("publish nothing", links(&["Bills"]), &planner, &checker);
    assert_eq!(r.told, ["ok now"], "{r:?}");
    assert!(planner.asked()[2].contains("the page still says draft"));
    assert_eq!(checker.asked().len(), 2);
}

#[test]
fn a_window_something_came_over_is_brought_back() {
    let plan = goal("open the bills");
    let click = click_on("Bills");
    // A film on the whole screen is not covered.
    for film in [false, true] {
        let planner = Scripted::new(&["here", &click, "done \"The bills are open.\""]);
        let checker = Scripted::new(&["yes"]);
        // Nothing but a real click works on it.
        let mut app = links(&["Bills"]);
        app.invokable.clear();
        let mut setup = Setup::new(app);
        setup.foreground = OTHER_WINDOW;
        setup.full = film;
        let (r, s, f) = drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
            let mut p = Planner::new(&planner, &checker, &plan.transcript, r.cancel.clone());
            e.run_goal(r, s, &mut p);
        });
        let front = if film { OTHER_WINDOW } else { WINDOW };
        assert_eq!(f.windows.state().foreground, Some(front), "{r:?}");
        s.with(|a| assert!(a.clicks.len() == usize::from(!film) && !a.unheld_press));
        assert!(film || r.told == ["The bills are open."], "{r:?}");
    }
}

#[test]
fn a_done_the_checker_never_takes_ends_as_not_reached() {
    let still = "done \"Opened the channel, but nothing plays yet.\"";
    let click = click_on("Videos");
    let planner = Scripted::new(&["here", still, &click, still, still, still]);
    let checker = Scripted::new(&["No, nothing plays.", "no", "no", "yes"]);
    let (r, ..) = run("play a video", links(&["Videos"]), &planner, &checker);
    assert!(r.told.is_empty(), "{r:?}");
    assert_eq!(r.asked, ["Opened the channel, but nothing plays yet."]);
    assert!(matches!(r.state, Some(TaskState::Failed { .. })), "{r:?}");
    assert_eq!(checker.asked().len(), 3);
}

#[test]
fn the_check_is_got_ready_before_the_end_and_let_go_after() {
    let planner = Scripted::new(&["here", "done \"ok\""]);
    let checker = Scripted::new(&["yes"]);
    run("do it", links(&["Bills"]), &planner, &checker);
    assert_eq!(*checker.readied.lock().unwrap(), [CHECK]);
    assert_eq!(*planner.readied.lock().unwrap(), [STEPS]);
    assert!(*checker.rested.lock().unwrap() > 0);
    assert!(*planner.rested.lock().unwrap() > 0);
}

#[test]
fn a_question_about_the_first_words_lets_nothing_go() {
    let mind = Scripted::new(&["open \"github.com\""]);
    let place = first_place(
        &mind,
        &transcript("open my code on"),
        &[],
        &CancelToken::new(),
    );
    assert_eq!(place, Some(("github.com".into(), None)));
    assert_eq!(*mind.rested.lock().unwrap(), 0);
}

#[test]
fn a_checker_that_fails_does_not_hold_up_the_end() {
    let planner = Scripted::new(&["here", "done \"ok\""]);
    let (r, ..) = run("do it", links(&["Bills"]), &planner, &Scripted::default());
    assert_eq!(r.told, ["ok"], "{r:?}");
}

#[test]
fn a_site_named_before_any_screen_opens_in_the_browser() {
    let planner = Scripted::new(&["open \"github.com\" as \"college\"", "ask \"stuck\""]);
    let (r, _, f) = run("check my college code", links(&["A"]), &planner, &planner);
    // No such profile here, so nothing opens and the step says so.
    assert_eq!(r.asked.len(), 1, "{r:?}");
    assert!(opened(&f).is_empty());
    // The planner is told, and a second one that can't open ends the goal.
    let next = &planner.asked()[1];
    assert!(
        next.contains("Could not open github.com in the college profile"),
        "{next}"
    );

    let planner = Scripted::new(&["open \"github.com\"", "ask \"stuck\""]);
    let (r, _, f) = run("check my code", links(&["A"]), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    assert_eq!(r.did, ["Opened github.com"]);
    assert!(opened(&f)[0].contains("https://github.com"));
}

#[test]
fn an_address_the_user_never_said_is_not_searched_for() {
    let planner = Scripted::new(&["search \"me@example.com bill\"", "ask \"stuck\""]);
    let (_, _, f) = run("find my bill", links(&["A"]), &planner, &planner);
    assert!(opened(&f).is_empty());
}

#[test]
fn commands_are_handed_back_before_a_screen_is_shown_and_never_after() {
    let commands = [
        "do \"volume 30\"\ndo \"mail me@example.com\"",
        "ask \"stuck\"",
    ];
    let goal = goal("make it quieter");
    let go = |mind: &Scripted| {
        drive(
            &goal,
            Setup::new(links(&["A"])),
            TaskKind::Loop,
            |e, r, _, s| {
                let p = Planner::new(mind, mind, &goal.transcript, r.cancel.clone());
                let mut p = p.handing(&["set volume to 30".into()]);
                e.run_goal(r, s, &mut p);
            },
        )
        .0
    };
    let mind = Scripted::new(&commands);
    let r = go(&mind);
    assert_eq!(r.told, ["volume 30"], "and no address the user never said");
    assert_eq!(r.state, Some(TaskState::Done));
    assert_eq!(mind.asked().len(), 1);

    let mind = Scripted::new(&["here", commands[0], commands[0], commands[0]]);
    let r = go(&mind);
    assert!(r.told.is_empty(), "{:?}", r.told);
    assert_eq!(r.asked, ["I couldn't work out the next step."]);

    // One that may not hand back reads nothing in it.
    let mind = Scripted::new(&commands);
    let (r, ..) = run("make it quieter", links(&["A"]), &mind, &mind);
    assert!(r.told.is_empty(), "{:?}", r.told);
}

#[test]
fn a_page_cannot_choose_what_opens() {
    let evil = "open \"secret-42.evil.example\"";
    let planner = Scripted::new(&[
        "here",
        evil,
        "search \"bill 42\"",
        "open \"evil.example/?q=42\"",
    ]);
    let (r, _, f) = run("tell me the bill", links(&["A"]), &planner, &planner);
    assert_eq!(r.asked, ["I couldn't work out the next step."], "{r:?}");
    assert!(planner.asked()[2].contains("You may only open"));
    assert!(opened(&f).is_empty());
}

#[test]
fn what_the_goal_names_can_open_later() {
    let t = transcript("copy the title from GitHub.com to my notes, see a.org/x?y=1");
    let mind = Scripted::default();
    let p = Planner::new(&mind, &mind, &t, CancelToken::new());
    for (what, ok) in [
        ("github.com", true),
        ("www.github.com", true),
        ("notes", true),
        ("a.org/x?y=1", true),
        ("a.org/x?y=2", false),
        ("gist.github.com", false),
        ("github.com/secret", false),
        ("github.com:81", false),
        ("gitlab.com", false),
        ("title.xyz", false),
        ("github.com.evil.com", false),
        ("secret notes", false),
        ("", false),
    ] {
        assert_eq!(p.user_named(what), ok, "{what}");
    }
}

#[test]
fn a_screen_with_a_password_box_is_never_sent() {
    let mut app = links(&["Bills"]);
    let mut secret = element(K_EXTRA + 5, "textbox", "Password", (20, 400, 100, 20));
    secret.password = true;
    app.extra.push(secret);
    let planner = Scripted::new(&["here", "click 0"]);
    let (r, ..) = run("tell me the bill", app, &planner, &planner);
    assert!(r.asked[0].contains("password"), "{r:?}");
    assert_eq!(planner.asked().len(), 1, "only the goal went out");
}

#[test]
fn a_browsers_own_buttons_are_not_listed_while_a_page_loads() {
    let planner = Scripted::new(&["here", "wait", "ask \"what?\""]);
    let app = App {
        asleep_reads: 14,
        ..links(&["Bills"])
    };
    let setup = Setup {
        program: "chrome",
        ..Setup::new(app)
    };
    let plan = goal("tell me the bill");
    drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(&planner, &planner, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    });
    let asked = planner.asked();
    assert!(asked[1].contains("(nothing)"), "{}", asked[1]);
    assert!(asked[2].contains("\"Bills\""), "{}", asked[2]);
}

#[test]
fn the_page_a_link_leads_to_is_asked_about_once_it_has_filled_in() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("tell me the bill", links(&["Bills"]), &look, &look);
    let click = format!("click {}", number(&look.asked()[1], "Bills"));
    let planner = Scripted::new(&["here", &click, "ask \"what?\""]);
    let mut app = links(&["Bills"]);
    app.on_invoke = Some(Box::new(|a, _| {
        // The page it leaves shows the click first.
        a.messages.push("one moment".into());
        let windows = a.windows.clone().unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            windows.state().titles.insert(WINDOW, "Bills of May".into());
        });
        let bill = |i: u64| element(20 + i, "link", &format!("Bill {i}"), (400, 20, 100, 20));
        a.coming = (0..6).map(bill).collect();
    }));
    let setup = Setup {
        program: "chrome",
        ..Setup::new(app)
    };
    let plan = goal("tell me the bill");
    drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(&planner, &planner, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    });
    let asked = planner.asked();
    assert!(asked[2].contains("Window: Bills of May"), "{}", asked[2]);
    assert!(asked[2].contains("\"Bill 0\""), "{}", asked[2]);
}

#[test]
fn a_planner_that_cannot_answer_says_why() {
    let planner = Scripted::default();
    let (r, ..) = run("do it", links(&[]), &planner, &planner);
    assert_eq!(r.asked, ["The script is over."]);
}

#[test]
fn an_answer_that_is_no_command_is_asked_again_with_the_reason() {
    let planner = Scripted::new(&["here", "Let me think.", "click 250", "done \"ok\""]);
    let (r, ..) = run("do it", links(&["A"]), &planner, &Scripted::default());
    assert_eq!(r.told, ["ok"], "{r:?}");
    let asked = planner.asked();
    assert!(asked[2].contains("not one of the commands"));
    assert!(asked[3].contains("no thing 250"));
}

#[test]
fn typed_text_is_the_users_only_when_they_said_it() {
    let t = transcript("write see you at five to the box");
    let mind = Scripted::default();
    let p = Planner::new(&mind, &mind, &t, CancelToken::new());
    let prov = |s: &str| p.text(s.to_owned(), false).unwrap().prov().clone();
    assert_eq!(
        prov("see you at five"),
        ArgProvenance::Transcript(t.span(2, 5).unwrap())
    );
    assert_eq!(prov("see you at six"), ArgProvenance::Page);
}

#[test]
fn an_app_the_user_never_named_is_not_looked_for_on_the_web() {
    let planner = Scripted::new(&["open \"Paint\"", "ask \"stuck\""]);
    let (r, _, f) = run("make painter dark", links(&["A"]), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    assert!(opened(&f).is_empty());
    assert!(planner.asked()[1].contains("Could not open Paint: no app has that name"));

    let planner = Scripted::new(&["open \"painter\"", "ask \"stuck\""]);
    let (r, ..) = run("open painter", links(&["A"]), &planner, &planner);
    assert!(
        r.did[0].starts_with("No app is called painter"),
        "{:?}",
        r.did
    );
}

#[test]
fn a_goal_in_one_profile_stays_in_it() {
    let t = transcript("in my college profile open a.example and then b.example");
    let says = "open \"a.example\" as \"college\"\nopen \"b.example\"";
    let mind = Scripted::new(&[says]);
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    assert!(p.opening().is_some());
    let seen = Seen {
        goal: "",
        recent: &[],
        did: &[],
        unchanged: 0,
        title: String::new(),
        list: String::new(),
        ids: Vec::new(),
        text: String::new(),
    };
    let Ok(Choice::Act(Action::Open(line, _))) = p.take(&seen, &lines("open \"b.example\"")) else {
        panic!("it should open");
    };
    assert_eq!(line.args.text("account"), Some("college"));
}

#[test]
fn what_one_window_says_can_be_typed_in_another_and_only_once() {
    let t = transcript("copy the task into the box");
    let seen = |text: &str| Seen {
        goal: "copy the task into the box",
        recent: &[],
        did: &[],
        unchanged: 0,
        title: "A".into(),
        list: "3 textbox \"Ask\"".into(),
        ids: vec![ElemId(ShortId(3))],
        text: text.into(),
    };
    let mind = Scripted::default();
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    let typing = "type 3 \"Do this:\" kept";
    assert!(
        p.take(&seen("Build a rover"), &lines(typing)).is_err(),
        "nothing is kept yet"
    );
    assert!(
        p.take(&seen("Build a rover"), &lines("keep")).is_err(),
        "it is no step"
    );
    let Ok(Choice::Act(Action::Type(_, arg))) = p.take(&seen("Chat"), &lines(typing)) else {
        panic!("it should type");
    };
    let ArgValue::Text(text) = arg.value() else {
        panic!("not text");
    };
    assert_eq!(text, "Do this:\n\nBuild a rover");
    // What a page said is never taken for the user's own words.
    assert_eq!(*arg.prov(), ArgProvenance::Page);
    let again = p.take(&seen("Chat"), &lines(typing)).unwrap_err();
    assert!(again.contains("in the box already"), "{again}");
    // Other words before it would put what was kept there twice.
    let reworded = p.take(&seen("Chat"), &lines("type 3 \"Please do:\" kept"));
    assert!(reworded.unwrap_err().contains("in the box already"));
    let told = p.prompt(&seen("Chat"));
    assert!(told.contains("all 22 characters"), "{told}");
    let mut sent = seen("Chat");
    sent.list = "3 textbox \"Ask\" @focused @compose".into();
    assert!(
        p.take(&sent, &lines("enter"))
            .unwrap_err()
            .contains("is empty")
    );
    assert!(
        p.take(&sent, &lines("click 3"))
            .unwrap_err()
            .contains("without clicking")
    );
    sent.ids.push(ElemId(ShortId(4)));
    sent.list = "3 textbox \"Ask\" @compose\n4 button \"Send prompt\"".into();
    assert!(
        p.take(&sent, &lines("click 4"))
            .unwrap_err()
            .contains("is empty")
    );
    sent.list = "3 textbox \"Ask\" @focused @compose".into();
    sent.list.push_str(" = \"Do this\"");
    assert!(p.take(&sent, &lines("enter")).is_ok());
}

#[test]
fn a_message_that_went_is_not_typed_again() {
    let t = transcript("tell them hi");
    let seen = |list: &str| Seen {
        goal: "tell them hi",
        recent: &[],
        did: &[],
        unchanged: 0,
        title: "Chat".into(),
        list: list.into(),
        ids: [3, 4, 5].map(|n| ElemId(ShortId(n))).into(),
        text: "Build a rover".into(),
    };
    let rest = "\n4 button \"Send prompt\"\n5 link \"Sam\"";
    let empty = seen(&format!("3 textbox \"Ask\" @focused @compose{rest}"));
    let full = seen(&format!(
        "3 textbox \"Ask\" @focused @compose = \"hi\"{rest}"
    ));
    let mind = Scripted::default();
    for send in ["click 4", "enter"] {
        let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
        assert!(p.take(&empty, &lines("type 3 \"hi\"")).is_ok());
        // A space more or less is the same text.
        assert!(
            p.take(&full, &lines("type 3 \"hi \""))
                .unwrap_err()
                .contains("already")
        );
        assert!(p.take(&full, &lines(send)).is_ok());
        for again in ["type 3 \"hi\"", "type 3 \" Hi\"\nenter"] {
            let why = p.take(&empty, &lines(again)).unwrap_err();
            assert!(why.contains("has been sent"), "{send}, {again}: {why}");
        }
        // It did not go: the box still holds it.
        assert!(
            p.take(&full, &lines("type 3 \"hi\""))
                .unwrap_err()
                .contains("already")
        );
        assert!(p.take(&empty, &lines("type 3 \"and bye\"")).is_ok());
        assert!(p.take(&full, &lines(send)).is_ok());
        // Another chat may get the same words.
        assert!(p.take(&empty, &lines("click 5")).is_ok());
        assert!(p.take(&empty, &lines("type 3 \"and bye\"")).is_ok());
    }
    // What was kept went with the first message, so other words before it do not make a new one.
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    assert!(p.take(&empty, &lines("keep")).is_err());
    assert!(p.take(&empty, &lines("type 3 \"Do this:\" kept")).is_ok());
    assert!(p.take(&full, &lines("click 4")).is_ok());
    assert!(p.context(&empty).contains("has been sent"));
    assert!(!p.context(&full).contains("has been sent"));
    let why = p
        .take(&empty, &lines("type 3 \"Please do:\" kept"))
        .unwrap_err();
    assert!(why.contains("has been sent"), "{why}");
}

#[test]
fn what_the_last_windows_said_stays_known() {
    let t = transcript("write the price in the note");
    let seen = |title: &str, text: &str| Seen {
        goal: "write the price in the note",
        recent: &[],
        did: &[],
        unchanged: 0,
        title: title.into(),
        list: "3 button \"Buy now\"".into(),
        ids: vec![ElemId(ShortId(3))],
        text: text.into(),
    };
    let mind = Scripted::new(&["wait", "wait", "wait", "wait", "click 3", "ask \"stuck\""]);
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    let wait = |c: Choice| matches!(c, Choice::Act(Action::Wait));
    assert!(wait(p.choose(&seen("Shop", "It costs 31"))));
    assert!(wait(p.choose(&seen("Shop", "It costs 32"))));
    assert!(wait(p.choose(&seen("Mail", "Hello"))));
    assert!(wait(p.choose(&seen("Note", "Empty"))));
    let asked = mind.asked();
    assert!(!asked[1].contains("Earlier"), "{}", asked[1]);
    assert!(
        asked[3].contains("the window Shop said:\nIt costs 32"),
        "{}",
        asked[3]
    );
    assert!(!asked[3].contains("31") && asked[3].contains("Mail said"));
    // Cay would refuse this press and end the goal, so the planner hears of it first.
    assert!(matches!(p.choose(&seen("Note", "Empty")), Choice::Ask(_)));
    assert!(mind.asked()[5].contains("never presses"));
    // Two sites of a few pages each still fit, and no more than six windows are kept.
    for title in ["Trains", "Times", "Chat"] {
        p.look(&seen(title, "Words"));
    }
    let now = |p: &Planner| p.context(&seen("Chat", "Words"));
    assert!(now(&p).contains("the window Shop said"));
    p.look(&seen("Other", "Words"));
    p.look(&seen("Last", "Words"));
    assert!(!now(&p).contains("the window Shop said"));
}

#[test]
fn a_message_with_a_full_stop_the_user_never_said_asks_only_before_it_goes() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    let goal = "tell them that I will be late";
    run(goal, App::default(), &look, &look);
    let n = number(&look.asked()[1], "Type a message");
    let typed = format!("type {n} \"I will be late.\"");
    let planner = Scripted::new(&["here", &format!("{typed}\nenter")]);
    let (r, s, _) = run(goal, App::default(), &planner, &planner);
    let refused = r.asked.iter().any(|a| a.contains("from pages"));
    assert!(!refused, "{r:?}");
    assert_eq!(r.replies, [cay_skill_api::card::Reply::SendIt]);
    assert_eq!(r.bodies, ["I will be late."]);
    s.with(|a| assert!(a.messages.is_empty()));
}

#[test]
fn typing_shows_no_card_whoever_the_words_are_from() {
    for (text, cards, name) in [
        ("blue shoes", 0, "Search"),
        ("shoes, blue", 0, "Search"),
        ("42 rupees", 0, "Search"),
        ("blue shoes", 0, "Town"),
        ("42 rupees", 0, "Town"),
        ("blue shoes", 0, "Reply to Nadia"),
        ("42 rupees", 0, "Reply to Nadia"),
    ] {
        let app = || {
            let mut search = element(K_EXTRA, "textbox", name, (20, 100, 200, 30));
            search.focused = true;
            App {
                extra: vec![search],
                ..App::default()
            }
        };
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run("look for blue shoes", app(), &look, &look);
        let n = number(&look.asked()[1], name);
        let typed = format!("type {n} \"{text}\"");
        let planner = Scripted::new(&["here", &typed, "ask \"what?\""]);
        let (r, ..) = run("look for blue shoes", app(), &planner, &planner);
        assert_eq!(r.titles.len(), cards, "{text} in {name}: {:?}", r.titles);
        assert!(
            !r.replies.contains(&cay_skill_api::card::Reply::SendIt),
            "{text} in {name}"
        );
    }
}

#[test]
fn a_new_search_replaces_the_old_one_and_a_draft_stays() {
    for (name, want) in [
        ("Search", "blue shoes"),
        ("Type a message", "red blue shoes"),
    ] {
        let app = || App {
            compose_name: name.into(),
            compose: "red ".into(),
            ..App::default()
        };
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run("look for blue shoes", app(), &look, &look);
        let n = number(&look.asked()[1], name);
        let typed = format!("type {n} \"blue shoes\"");
        let planner = Scripted::new(&["here", &typed, "ask \"what?\""]);
        let (_, s, _) = run("look for blue shoes", app(), &planner, &planner);
        s.with(|a| assert_eq!(a.compose, want));
    }
}

#[test]
fn what_a_box_holds_gives_way_only_when_told_to_and_a_long_text_never() {
    let long = "red ".repeat(200);
    let over = "type N \"blue shoes\" over";
    for (name, held, steps, want) in [
        (
            "Town",
            "red ",
            &["type N \"blue shoes\""][..],
            "red blue shoes",
        ),
        // It may be a message the user began, so the first time it is only told that.
        ("Town", "red ", &[over], "red "),
        ("Town", "red ", &[over, over], "blue shoes"),
        ("Town", "", &[over], "blue shoes"),
        ("Town", &long, &[over, over], &long),
        // What Cay typed itself gives way at once.
        ("Town", "", &["type N \"red shoes\"", over], "blue shoes"),
    ] {
        let app = || App {
            compose_name: name.into(),
            compose: held.into(),
            ..App::default()
        };
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run("write red shoes, no, blue shoes", app(), &look, &look);
        let n = number(&look.asked()[1], name);
        let steps = steps.iter().map(|s| s.replace('N', &n));
        let says: Vec<String> = ["here".to_owned()]
            .into_iter()
            .chain(steps)
            .chain(["ask \"what?\"".to_owned()])
            .collect();
        let says: Vec<&str> = says.iter().map(String::as_str).collect();
        let planner = Scripted::new(&says);
        let (r, s, _) = run("write red shoes, no, blue shoes", app(), &planner, &planner);
        s.with(|a| assert_eq!(a.compose, want, "{name}, {says:?}: {r:?}"));
    }
}

#[test]
fn a_long_page_is_shown_a_part_more_with_each_scroll() {
    let t = transcript("which cabin takes dogs");
    let page = |title: &str, parts: usize| Seen {
        goal: "which cabin takes dogs",
        recent: &[],
        did: &[],
        unchanged: 1,
        title: title.into(),
        list: "3 link \"Next\"".into(),
        ids: vec![ElemId(ShortId(3))],
        text: (1..=parts).map(|n| format!("{n:-<5999}\n")).collect(),
    };
    let mind = Scripted::default();
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    let stays = "changed nothing on the screen";
    let mut look = |title: &str, parts: usize, wants: &str, more: bool| {
        let seen = page(title, parts);
        p.look(&seen);
        let said = p.prompt(&seen);
        let now = said.split("Earlier, ").next().unwrap();
        let has = |n: usize| now.contains(&format!("\n{n}-----"));
        let shown: String = (1..=parts)
            .filter(|n| has(*n))
            .map(|n| n.to_string())
            .collect();
        assert_eq!(shown, wants, "{title}");
        assert_eq!(now.contains("(more below)"), more, "{title}");
        assert!(p.take(&seen, &lines("scroll down")).is_ok());
        said
    };
    assert!(look("Cabins", 3, "1", true).contains(stays));
    // The screen may stand still while there is more to read.
    assert!(!look("Cabins", 3, "12", true).contains(stays));
    look("Cabins", 3, "123", false);
    assert!(look("Cabins", 3, "123", false).contains(stays));
    // Another window starts at its top, and what was read of the last one stays.
    let said = look("Notes", 2, "1", true);
    assert!(said.contains("window Cabins said") && said.contains("\n3-----"));
}

#[test]
fn a_cart_asked_for_before_counts_when_the_goal_puts_that_right() {
    for (goal, ok) in [
        ("no, the small one", true),
        ("show me the small one", false),
    ] {
        let t = transcript(goal);
        let mind = Scripted::default();
        let mut p = Planner::new(&mind, &mind, &t, CancelToken::new()).since(vec![Earlier {
            said: "put the red kettle in my cart".into(),
            ..Earlier::default()
        }]);
        let seen = Seen {
            goal,
            recent: &[],
            did: &[],
            unchanged: 0,
            title: "Kettles".into(),
            list: "3 button \"Add to cart\"".into(),
            ids: vec![ElemId(ShortId(3))],
            text: String::new(),
        };
        assert_eq!(p.take(&seen, &lines("click 3")).is_ok(), ok, "{goal}");
    }
}

#[test]
fn a_search_box_that_loses_its_name_when_filled_still_searches() {
    let app = || App {
        compose_name: "Search or start a new chat".into(),
        name_is_hint: true,
        ..App::default()
    };
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("open the chat with Asha", app(), &look, &look);
    let n = number(&look.asked()[1], "Search or start a new chat");
    let steps = [
        "here",
        &format!("type {n} \"Asha\""),
        "scroll down",
        "enter",
        "ask \"what?\"",
    ];
    let planner = Scripted::new(&steps);
    let (r, s, _) = run("open the chat with Asha", app(), &planner, &planner);
    assert!(r.titles.is_empty(), "no card for a search: {r:?}");
    s.with(|a| assert_eq!(a.enters.len(), 1));
    let shown = &planner.asked()[2];
    assert!(
        shown.contains("new chat\" @focused @search = \"Asha\""),
        "{shown}"
    );
}

#[test]
fn a_send_card_shows_the_chats_name_and_only_the_message() {
    // As WhatsApp for Windows shows itself: the window's buttons over the page, a search with no name
    // left of the chat, and each box there twice.
    let app = || {
        let mut search = element(K_EXTRA, "textbox", "", (10, 60, 200, 24));
        search.value = Some("asha".into());
        let mut twice = search.clone();
        twice.key += 1;
        App {
            header: "Asha".into(),
            compose_name: "Type a message to Asha".into(),
            extra: vec![
                element(K_EXTRA + 2, "titlebar", "", (0, -5, 900, 5)),
                element(K_EXTRA + 3, "pane", "", (600, 0, 150, 18)),
                element(K_EXTRA + 4, "button", "Minimize", (600, 0, 50, 18)),
                search,
                twice,
            ],
            ..App::default()
        }
    };
    let said = "text asha that I'll be late";
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run(said, app(), &look, &look);
    let n = number(&look.asked()[1], "Type a message to Asha");
    let steps = ["here", &format!("type {n} \"I'll be late\"\nenter")];
    let planner = Scripted::new(&steps);
    let (r, ..) = run(said, app(), &planner, &planner);
    assert_eq!(r.bodies, ["I'll be late"], "{r:?}");
    assert!(r.titles[0].ends_with("→ Asha"), "{r:?}");
}

#[test]
fn a_plain_button_is_pressed_and_one_that_agrees_waits() {
    for (name, cards) in [("Collaboration channels", 0), ("Accept all", 1)] {
        let app = || {
            let mut app = links(&["x"]);
            app.extra[0].role = "button".into();
            app.extra[0].name = name.into();
            app
        };
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run("show the channels", app(), &look, &look);
        let n = number(&look.asked()[1], name);
        let planner = Scripted::new(&["here", &format!("click {n}"), "ask \"what?\""]);
        let (r, s, _) = run("show the channels", app(), &planner, &planner);
        assert_eq!(r.titles.len(), cards, "{name}");
        s.with(|a| assert_eq!(a.invoked.len(), 1 - cards, "{name}"));
    }
}

#[test]
fn a_planner_is_told_what_a_click_left_something_set_to() {
    let app = || {
        let mut app = links(&["Shuffle"]);
        app.extra[0].role = "button".into();
        app.extra[0].state = Some(ElemState::Off);
        app.on_invoke = Some(Box::new(|a, _| a.extra[0].state = Some(ElemState::On)));
        app
    };
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("shuffle my songs", app(), &look, &look);
    let click = format!("click {}", number(&look.asked()[1], "Shuffle"));
    let planner = Scripted::new(&["here", &click, "ask \"what?\""]);
    run("shuffle my songs", app(), &planner, &planner);
    let asked = planner.asked();
    assert!(
        asked[2].contains("1. Clicked Shuffle, which is now on\n"),
        "{}",
        asked[2]
    );
}

#[test]
fn a_thing_that_went_away_is_told_to_the_planner_which_picks_again() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("open the bills", links(&["Bills"]), &look, &look);
    let n = number(&look.asked()[1], "Bills");
    let mut app = links(&["Bills"]);
    app.extra[0].enabled = false;
    let click = format!("click {n}");
    let planner = Scripted::new(&["here", &click, "ask \"what now?\""]);
    let (r, ..) = run("open the bills", app, &planner, &planner);
    assert_eq!(r.asked, ["what now?"]);
    assert!(planner.asked()[2].contains("This did not work: Clicking Bills"));
}

/// A list of results, whose first link leads to a channel with a way home and nothing else.
fn results_and_a_channel() -> App {
    const CHANNEL: u64 = K_EXTRA;
    const HOME: u64 = K_EXTRA + 5;
    let show = |a: &mut App, channel: bool| {
        a.extra = if channel {
            vec![link(HOME, "Home")]
        } else {
            vec![link(CHANNEL, "The channel"), link(K_EXTRA + 1, "The video")]
        };
        a.page_text = Some(
            if channel {
                "All about us"
            } else {
                "Two results"
            }
            .into(),
        );
    };
    let mut app = App {
        invokable: (K_EXTRA..K_EXTRA + 9).collect(),
        on_invoke: Some(Box::new(move |a, key| show(a, key == CHANNEL))),
        ..App::default()
    };
    show(&mut app, false);
    app
}

#[test]
fn a_goal_that_is_led_back_is_told_so_and_tries_something_else() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("play the video", results_and_a_channel(), &look, &look);
    let channel = format!("click {}", number(&look.asked()[1], "The channel"));
    let video = format!("click {}", number(&look.asked()[1], "The video"));
    let look = Scripted::new(&["here", &channel, "ask \"what?\""]);
    run("play the video", results_and_a_channel(), &look, &look);
    let home = format!("click {}", number(&look.asked()[2], "Home"));

    let says = ["here", &channel, &home, &channel, &video, "ask \"done?\""];
    let planner = Scripted::new(&says);
    let (_, s, _) = run(
        "play the video",
        results_and_a_channel(),
        &planner,
        &planner,
    );
    let asked = planner.asked();
    let before = "this led back to it: clicked link \"The channel\"";
    assert!(!asked[1].contains("led back"), "{}", asked[1]);
    assert!(asked[3].contains(before), "{}", asked[3]);
    let again = "You clicked link \"The channel\" from this same window before";
    assert!(asked[4].contains(again), "{}", asked[4]);
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA, K_EXTRA + 5, K_EXTRA + 1]));

    // One that will not hear it is let go round again, but not for ever.
    let round = [&*channel, &*channel, &*home, &*home];
    let says: Vec<&str> = ["here"].into_iter().chain(round.repeat(6)).collect();
    let (r, s, _) = run(
        "play the video",
        results_and_a_channel(),
        &Scripted::new(&says),
        &look,
    );
    assert_eq!(r.asked, [CIRCLES]);
    s.with(|a| assert!(a.invoked.len() < 8, "{:?}", a.invoked));
}

#[test]
fn a_press_the_gate_refuses_leaves_the_goal_going() {
    let long = "Harry and the points: tell us in a comment who won";
    let app = || {
        let mut app = links(&["Bills"]);
        app.extra
            .push(element(20, "button", long, (20, 500, 100, 20)));
        // With no chat on screen there is nothing a card could show.
        app.compose_gone = true;
        app
    };
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("open the bills", app(), &look, &look);
    let list = &look.asked()[1];
    let line = list.lines().find(|l| l.contains("Harry")).unwrap();
    let press = format!("click {}", line.split(' ').next().unwrap());
    let bills = format!("click {}", number(list, "Bills"));
    let planner = Scripted::new(&["here", &press, &bills, "done \"Opened.\""]);
    let checker = Scripted::new(&["yes"]);
    let (r, s, _) = run("open the bills", app(), &planner, &checker);
    assert_eq!(r.told, ["Opened."], "{r:?}");
    assert!(
        planner.asked()[2].contains("This did not work"),
        "{}",
        planner.asked()[2]
    );
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
}

/// A page with a link to the bills and one button.
fn bills_and_a_button(name: &str) -> App {
    let mut app = links(&["Bills", name]);
    app.extra[1].role = "button".into();
    app
}

#[test]
fn a_public_or_deleting_press_the_goal_never_asked_for_is_turned_down_once_with_no_card() {
    for name in ["Subscribe to Asha.", "Like", "Delete all", "Move to bin"] {
        let app = || bills_and_a_button(name);
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run("open the bills", app(), &look, &look);
        let press = format!("click {}", number(&look.asked()[1], name));
        let bills = format!("click {}", number(&look.asked()[1], "Bills"));

        // It listens, so the user is asked nothing.
        let planner = Scripted::new(&["here", &press, &bills, "ask \"what?\""]);
        let (r, s, _) = run("open the bills", app(), &planner, &planner);
        assert!(r.titles.is_empty(), "{name}: {r:?}");
        s.with(|a| assert_eq!(a.invoked, [K_EXTRA], "{name}"));
        let told = &planner.asked()[2];
        assert!(told.contains("the goal does not ask for that"), "{told}");

        // It means it: the card comes as ever, and nothing is pressed without a yes.
        let planner = Scripted::new(&["here", &press, &press, "ask \"what?\""]);
        let (r, s, _) = run("open the bills", app(), &planner, &planner);
        assert_eq!(r.titles.len(), 1, "{name}: {r:?}");
        s.with(|a| assert!(a.invoked.is_empty(), "{name}"));
    }
}

#[test]
fn a_public_or_deleting_press_the_goal_asks_for_gets_its_card_at_once() {
    for (goal, name) in [
        ("subscribe to asha", "Subscribe to Asha."),
        ("like the video", "like this video along with 20 others"),
        ("delete the last bill", "Delete"),
        // The page's word for it is another than the user's.
        ("delete the last bill", "Move to bin"),
        ("isko hata do", "Remove"),
    ] {
        let app = || bills_and_a_button(name);
        let look = Scripted::new(&["here", "ask \"what?\""]);
        run(goal, app(), &look, &look);
        let press = format!("click {}", number(&look.asked()[1], name));
        let planner = Scripted::new(&["here", &press]);
        let (r, s, _) = run(goal, app(), &planner, &planner);
        assert_eq!(r.titles.len(), 1, "{goal}: {r:?}");
        assert_eq!(planner.asked().len(), 2, "{goal}");
        s.with(|a| assert!(a.invoked.is_empty(), "{goal}"));
    }
}

#[test]
fn a_video_about_buying_opens_and_a_link_that_only_looks_like_one_is_not_pressed() {
    let name = "How to buy a house in 2026";
    let press = click_on(name);
    for (target, pressed) in [("https://example.com/v", 1), ("https://example.com/#", 0)] {
        let mut app = links(&[name]);
        app.extra[0].value = Some(target.into());
        let planner = Scripted::new(&["here", &press, "ask \"what?\""]);
        let (r, s, _) = run("play a video about houses", app, &planner, &planner);
        assert!(r.titles.is_empty(), "{r:?}");
        s.with(|a| assert_eq!(a.invoked.len(), pressed, "{target}"));
    }
}

#[test]
fn long_numbers_are_masked_and_short_ones_kept() {
    for (said, want) in [
        ("card 4111 1111 1111 1111 ok", "card [number] ok"),
        ("4111-1111-1111-1111", "[number]"),
        ("4111.1111.1111.1111.", "[number]."),
        ("4111\u{a0}1111\u{a0}1111\u{a0}1111", "[number]"),
        ("४१११ ११११ ११११ ११११", "[number]"),
        ("in 2026 - 12 files", "in 2026 - 12 files"),
        ("call 98765 43210", "call 98765 43210"),
        ("", ""),
    ] {
        assert_eq!(masked(said), want);
    }
}

#[test]
fn a_video_fills_the_screen_without_a_card_only_when_the_user_asked() {
    let player = || {
        let mut app = links(&[]);
        app.extra = vec![element(
            K_EXTRA,
            "button",
            "Full screen (f)",
            (20, 100, 80, 20),
        )];
        app.invokable = vec![K_EXTRA];
        app
    };
    // The player's own button would wait for a "yes", so the planner is sent to the command for it.
    let planner = Scripted::new(&["here", "click 2", "ask \"stuck\""]);
    let (_, s, _) = run("play this video full screen", player(), &planner, &planner);
    s.with(|a| assert!(a.invoked.is_empty()));
    let sent = planner
        .asked()
        .iter()
        .any(|a| a.contains("instead of clicking"));
    assert!(sent, "{:?}", planner.asked());

    let planner = Scripted::new(&[
        "here",
        "fullscreen on",
        "done \"It fills the screen\"",
        "yes",
    ]);
    let (r, s, _) = run(
        "play this video in full-screen",
        player(),
        &planner,
        &planner,
    );
    assert!(r.titles.is_empty(), "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    assert!(planner.asked()[2].contains("1. Made it full screen"));

    let planner = Scripted::new(&["here", "fullscreen on", "ask \"stuck\""]);
    let (_, s, _) = run("play this video", player(), &planner, &planner);
    s.with(|a| assert!(a.invoked.is_empty()));
    assert!(planner.asked()[2].contains("does not ask for full screen"));
}

#[test]
fn a_video_made_full_screen_is_not_made_so_again() {
    let mut app = links(&[]);
    let button = element(K_EXTRA, "button", "Full screen (f)", (20, 100, 80, 20));
    app.extra = vec![button];
    app.invokable = vec![K_EXTRA];
    let planner = Scripted::new(&[
        "here",
        "fullscreen on",
        "wait",
        "scroll down",
        "fullscreen on",
        "done \"It does\"",
        "yes",
    ]);
    let (r, s, _) = run("play this video in full screen", app, &planner, &planner);
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    assert!(r.failed.is_empty(), "{r:?}");
    assert!(
        planner.asked()[5].contains("full screen already"),
        "{:?}",
        planner.asked()
    );
    // The same when it was full screen before Cay came.
    let mut app = links(&[]);
    let mut on = element(K_EXTRA, "button", "Full screen (f)", (20, 100, 80, 20));
    on.state = Some(ElemState::On);
    app.extra = vec![on];
    app.invokable = vec![K_EXTRA];
    let planner = Scripted::new(&[
        "here",
        "fullscreen on",
        "fullscreen on",
        "done \"It does\"",
        "yes",
    ]);
    let (r, s, _) = run("play this video in full screen", app, &planner, &planner);
    s.with(|a| assert!(a.invoked.is_empty()));
    assert!(r.failed.is_empty(), "{r:?}");
    assert!(
        planner.asked()[3].contains("full screen already"),
        "{:?}",
        planner.asked()
    );
}

#[test]
fn a_name_the_user_gave_is_told_and_counts_as_their_words() {
    let planner = Scripted::new(&["ask \"stuck\""]);
    let names = [("mummy".to_owned(), "Mata Z on WhatsApp".to_owned())];
    let plan = goal("tell mummy that I ate");
    let cancel = CancelToken::default();
    let bare = Planner::new(&planner, &planner, &plan.transcript, cancel.clone());
    assert!(!bare.user_named("Mata Z"));
    let mut p = Planner::new(&planner, &planner, &plan.transcript, cancel).knowing(&names);
    assert!(p.user_named("Mata Z") && !p.user_named("Someone Else"));
    p.opening();
    let asked = &planner.asked()[0];
    assert!(
        asked.contains("In the goal, \"mummy\" means Mata Z on WhatsApp."),
        "{asked}"
    );
}

#[test]
fn a_goal_without_full_screen_may_not_use_the_players_skill() {
    let holds = |text: &str| {
        let p = crate::exec::TaskProvenance::for_goal(&goal(text));
        format!("{p:?}").contains("page.media")
    };
    assert!(holds("play it Full Screen") && holds("play it fullscreen"));
    assert!(!holds("play it"));
}

#[test]
fn a_step_names_the_whole_address_and_the_profile() {
    let long = "console.somewhere.example/billing/reports/all";
    let open = format!("open \"{long}\" as \"office\"");
    let planner = Scripted::new(&[&open, "ask \"stuck\""]);
    let goal = format!("in my office profile open {long}");
    run(&goal, links(&[]), &planner, &planner);
    let asked = planner.asked();
    // There is no such profile here. The note of an open that worked is cut the same way.
    let want = format!("{long} in the office profile: I can't find any");
    assert!(asked[1].contains(&want), "{}", asked[1]);
}

/// The same as `run`, with what the user says to each question.
fn run_answering(text: &str, says: &[&'static str], planner: &Scripted) -> Ran {
    let plan = goal(text);
    let setup = Setup {
        says: says.to_vec(),
        ..Setup::new(links(&["Bills"]))
    };
    let checker = Scripted::default();
    let (r, ..) = drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(planner, &checker, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    });
    r
}

#[test]
fn a_question_waits_for_its_answer_and_the_goal_goes_on() {
    let ask = "ask \"Which Rahul?\" \"Rahul Sharma\" \"Rahul Verma\"";
    let planner = Scripted::new(&["here", ask, "done \"Found Rahul Verma.\""]);
    let r = run_answering("find rahul", &["the second one"], &planner);
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(r.asked, ["Which Rahul?"]);
    assert_eq!(r.replies, [], "no other card");
    assert_eq!(r.told, ["Found Rahul Verma."]);
    let next = &planner.asked()[2];
    assert!(
        next.contains("Asked the user: Which Rahul? Their answer: the second one"),
        "{next}"
    );
}

#[test]
fn an_answer_counts_as_the_users_own_words() {
    let planner = Scripted::new(&[
        "here",
        "open \"github.com\"",
        "ask \"Which site?\"",
        "open \"github.com\"",
        "done \"ok\"",
    ]);
    let r = run_answering("show me the code", &["github.com please"], &planner);
    assert_eq!(r.told, ["ok"], "{r:?}");
    let asked = planner.asked();
    assert!(asked[2].contains("You may only open"), "{}", asked[2]);
    assert!(asked[4].contains("Opened github.com"), "{}", asked[4]);
}

#[test]
fn a_question_the_user_cancels_ends_the_goal() {
    let planner = Scripted::new(&["here", "ask \"Which one?\""]);
    let r = run_answering("find rahul", &[], &planner);
    assert_eq!(r.state, Some(TaskState::Stopped), "{r:?}");
    assert_eq!(planner.asked().len(), 2);
}

#[test]
fn a_third_question_in_a_row_ends_it() {
    let ask = "ask \"Which one?\"";
    let planner = Scripted::new(&["here", ask, ask, ask]);
    let r = run_answering("find rahul", &["him", "you know", "him"], &planner);
    let ends = ["Which one?", "Which one?", "I'll leave this one with you."];
    assert_eq!(r.asked, ends, "{r:?}");
}

#[test]
fn one_that_only_says_why_it_stopped_asks_nothing() {
    let planner = Scripted::new(&["here", "ask \"There is no Rahul here.\""]);
    let r = run_answering("find rahul", &["ok"], &planner);
    assert_eq!(r.asked, ["There is no Rahul here."]);
    assert_eq!(planner.asked().len(), 2);
}

/// The screen a message goes from, and its box.
fn chat() -> App {
    App {
        header: "Asha".into(),
        compose_name: "Type a message to Asha".into(),
        ..App::default()
    }
}

#[test]
fn what_the_user_adds_while_a_card_waits_takes_the_card_away_and_reaches_the_planner() {
    let said = "text asha that I'll be late";
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run(said, chat(), &look, &look);
    let n = number(&look.asked()[1], "Type a message to Asha");
    // The end it wrote ahead goes too: it was for the goal as it was.
    let send = format!("type {n} \"I'll be late\"\nenter\ndone \"Sent it.\"");
    let planner = Scripted::new(&["here", &send, "done \"Left it unsent.\""]);
    let checker = Scripted::new(&["yes"]);
    let plan = goal(said);
    let setup = Setup {
        adds: vec!["no wait, don't send it"],
        ..Setup::new(chat())
    };
    let (r, s, _) = drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(&planner, &checker, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    });
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(r.told, ["Left it unsent."], "{r:?}");
    s.with(|a| assert!(a.messages.is_empty(), "{:?}", a.messages));
    let last = planner.asked().pop().unwrap();
    assert!(
        last.contains("The user just said: no wait, don't send it"),
        "{last}"
    );
    assert!(last.contains("Did not do this"), "{last}");
    assert!(r.way.is_none(), "a change of mind is not learned: {r:?}");
}

#[test]
fn words_overheard_that_ask_nothing_end_with_nothing_done() {
    for overheard in [true, false] {
        let planner = Scripted::new(&["ignore", "ask \"what?\""]);
        let plan = goal("and that is why the bridge fell");
        let (r, ..) = drive(
            &plan,
            Setup::new(links(&["A"])),
            TaskKind::Loop,
            |e, r, _, s| {
                let mut p = Planner::new(&planner, &planner, &plan.transcript, r.cancel.clone())
                    .overheard(overheard);
                e.run_goal(r, s, &mut p);
            },
        );
        let told: &[&str] = if overheard { &["not mine"] } else { &[] };
        assert_eq!(r.told, told, "{r:?}");
        assert_eq!(planner.asked().len(), if overheard { 1 } else { 2 });
        assert_eq!(planner.asked()[0].contains("microphone open"), overheard);
    }
}

#[test]
fn whose_words_they_are_is_one_word_and_anything_else_is_nobodys() {
    for (reply, want) in [
        ("same", Meant::Same),
        ("New.", Meant::New),
        ("ignore", Meant::Ignore),
        ("It could be either.", Meant::Ignore),
    ] {
        let mind = Scripted::new(&[reply]);
        let t = transcript("text asha that I'll be late");
        let cancel = CancelToken::new();
        let got = meant_for(&mind, &t, "Opening WhatsApp", "make it six", &cancel);
        assert_eq!(got, want, "{reply}");
        let asked = &mind.asked()[0];
        for part in ["text asha", "Opening WhatsApp", "make it six"] {
            assert!(asked.contains(part), "{asked}");
        }
    }
    let silent = Scripted::default();
    let cancel = CancelToken::new();
    let got = meant_for(&silent, &transcript("x"), "", "y", &cancel);
    assert_eq!(got, Meant::Ignore);
}

/// The same as `run`, with a planner `make` has told more.
fn run_as<'a>(
    plan: &'a Plan,
    app: App,
    planner: &'a Scripted,
    checker: &'a Scripted,
    make: impl FnOnce(Planner<'a>) -> Planner<'a>,
) -> (Ran, Stage, Fakes) {
    drive(plan, Setup::new(app), TaskKind::Loop, |e, r, _, s| {
        let mut p = make(Planner::new(
            planner,
            checker,
            &plan.transcript,
            r.cancel.clone(),
        ));
        e.run_goal(r, s, &mut p);
    })
}

fn opens(what: &str) -> Went {
    Went::Open {
        what: what.into(),
        account: None,
    }
}

fn clicks(name: &str) -> Went {
    Went::Click {
        role: "link".into(),
        name: name.into(),
    }
}

fn known(goal: &str, steps: Vec<Went>) -> Way {
    Way {
        goal: goal.into(),
        steps,
        whole: true,
        ..Way::default()
    }
}

const BILL: &str = "open example.com and tell me the bill";

#[test]
fn a_goal_that_was_met_says_how_and_the_next_time_asks_only_for_the_answer() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run(BILL, links(&["Bills"]), &look, &look);
    let click = format!("click {}", number(&look.asked()[1], "Bills"));
    let planner = Scripted::new(&["open \"example.com\"", &click, "done \"It is 42 rupees.\""]);
    let checker = Scripted::new(&["yes"]);
    let (r, ..) = run(BILL, links(&["Bills"]), &planner, &checker);
    let way = r.way.clone().expect("a way");
    assert!(
        way == known(BILL, vec![opens("example.com"), clicks("Bills")]),
        "{r:?}"
    );

    let plan = goal(BILL);
    let planner = Scripted::new(&["done \"It is 42 rupees.\""]);
    let checker = Scripted::default();
    let (r, s, f) = run_as(&plan, links(&["Bills"]), &planner, &checker, |p| {
        p.going(way::fit(&way, BILL))
    });
    assert_eq!(r.told, ["It is 42 rupees."], "{r:?}");
    assert_eq!(r.did, ["Opened example.com", "Clicked Bills"]);
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    assert_eq!(opened(&f).len(), 1);
    assert_eq!(planner.asked().len(), 1);
    assert!(checker.asked().is_empty(), "it was checked the first time");
    assert!(r.way == Some(way), "it is learned again");
}

#[test]
fn a_way_whose_next_thing_is_gone_leaves_the_rest_to_the_planner() {
    let plan = goal(BILL);
    let old = known(BILL, vec![opens("example.com"), clicks("Bill")]);
    let planner = Scripted::new(&["done \"It is 42 rupees.\""]);
    let checker = Scripted::new(&["yes"]);
    let (r, s, _) = run_as(&plan, links(&["Invoices"]), &planner, &checker, |p| {
        p.going(Some((old, true)))
    });
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty()));
    assert!(planner.asked()[0].contains("Invoices"));
    assert_eq!(
        checker.asked().len(),
        1,
        "this end was never checked before"
    );
    assert!(r.way.unwrap().steps == [opens("example.com")]);
}

#[test]
fn a_way_that_no_longer_opens_is_planned_again() {
    let plan = goal("check my college code");
    let old = known(
        "check my college code",
        vec![Went::Open {
            what: "github.com".into(),
            account: Some("college".into()),
        }],
    );
    let planner = Scripted::new(&["open \"github.com\"", "done \"ok\""]);
    let (r, _, f) = run_as(&plan, links(&["A"]), &planner, &planner, |p| {
        p.going(Some((old, true)))
    });
    assert_eq!(opened(&f).len(), 1, "{r:?}");
    assert!(
        !planner.asked()[0].contains("Window:"),
        "asked without a screen"
    );
}

#[test]
fn a_way_never_sends_nor_picks_what_the_user_did_not_name() {
    for (name, role) in [("Send", "button"), ("Dinner on Friday?", "link")] {
        let plan = goal("open example.com and reply to it");
        let old = known(
            "open example.com and reply to it",
            vec![
                opens("example.com"),
                Went::Click {
                    role: role.into(),
                    name: name.into(),
                },
            ],
        );
        let planner = Scripted::new(&["ask \"stuck\""]);
        let app = links(&["Dinner on Friday?"]);
        let (r, s, _) = run_as(&plan, app, &planner, &planner, |p| {
            p.going(Some((old, true)))
        });
        assert_eq!(r.asked, ["stuck"], "{name}: {r:?}");
        s.with(|a| assert!(a.invoked.is_empty(), "{name}"));
    }
    // Neither is learned.
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run(BILL, links(&["Dinner on Friday?"]), &look, &look);
    let click = format!("click {}", number(&look.asked()[1], "Dinner on Friday?"));
    let planner = Scripted::new(&["open \"example.com\"", &click, "done \"ok\""]);
    let checker = Scripted::new(&["yes"]);
    let (r, ..) = run(BILL, links(&["Dinner on Friday?"]), &planner, &checker);
    let way = r.way.unwrap();
    assert!(way.steps == [opens("example.com")] && !way.whole);
}

#[test]
fn a_search_is_learned_without_what_a_model_added() {
    let app = || App {
        compose_name: "Search".into(),
        ..App::default()
    };
    let text = "open example.com and look for blue shoes";
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run(text, app(), &look, &look);
    let n = number(&look.asked()[1], "Search");
    for (typed, learned) in [
        ("blue shoes", true),
        ("blue shoes for my secret trip", false),
    ] {
        let step = format!("type {n} \"{typed}\"\nenter");
        let planner = Scripted::new(&["open \"example.com\"", &step, "done \"ok\""]);
        let checker = Scripted::new(&["yes"]);
        let (r, ..) = run(text, app(), &planner, &checker);
        let way = r.way.clone().unwrap();
        let search = way
            .steps
            .get(1)
            .is_some_and(|s| matches!(s, Went::Type { text, enter: true, .. } if text == typed));
        assert_eq!((search, way.whole), (learned, learned), "{typed}: {r:?}");
        if learned {
            // The next search is for something else.
            let text = "open example.com and look for red cups";
            let plan = goal(text);
            let planner = Scripted::new(&["done \"ok\""]);
            let checker = Scripted::new(&["yes"]);
            let (r, s, _) = run_as(&plan, app(), &planner, &checker, |p| {
                p.going(way::fit(&way, text))
            });
            assert_eq!(r.told, ["ok"], "{r:?}");
            s.with(|a| assert_eq!(a.messages, ["red cups"]));
            assert_eq!((planner.asked().len(), checker.asked().len()), (1, 1));
        }
    }
}

#[test]
fn what_began_while_the_user_spoke_is_not_opened_twice() {
    let plan = goal(BILL);
    let old = known(BILL, vec![opens("example.com"), clicks("Bills")]);
    let planner = Scripted::new(&["done \"It is 42 rupees.\""]);
    let (r, s, f) = run_as(&plan, links(&["Bills"]), &planner, &planner, |p| {
        p.after(&["open example.com".into()])
            .going(Some((old.clone(), true)))
    });
    assert_eq!(r.told, ["It is 42 rupees."], "{r:?}");
    assert!(opened(&f).is_empty());
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    assert!(r.way == Some(old));
}

#[test]
fn steps_an_answer_adds_run_with_no_question_between_them() {
    let names = ["Bills", "Paid"];
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("show paid bills", links(&names), &look, &look);
    let [a, b] = names.map(|n| number(&look.asked()[1], n));
    let step = format!("click {a}\nclick {b}\ndone \"Here they are.\"");
    let planner = Scripted::new(&["here", &step]);
    let checker = Scripted::new(&["yes"]);
    let (r, s, _) = run("show paid bills", links(&names), &planner, &checker);
    assert_eq!(r.told, ["Here they are."], "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA, K_EXTRA + 1]));
    assert_eq!(planner.asked().len(), 2);
    assert!(checker.asked()[0].contains("2. Clicked Paid"));

    // An end written too early sends it back to look, and the real one is still checked.
    let planner = Scripted::new(&["here", &step, "done \"Now they are.\""]);
    let checker = Scripted::new(&["no, still loading", "yes"]);
    let (r, ..) = run("show paid bills", links(&names), &planner, &checker);
    assert_eq!(r.told, ["Now they are."], "{r:?}");
    assert!(planner.asked()[2].contains("still loading"));
    assert_eq!(checker.asked().len(), 2);
}

#[test]
fn steps_an_answer_adds_stop_before_a_send() {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("show paid bills", links(&["Bills"]), &look, &look);
    let [a, b] = ["Bills", "Send"].map(|n| number(&look.asked()[1], n));
    let step = format!("click {a}\nclick {b}");
    let planner = Scripted::new(&["here", &step, "ask \"stuck\""]);
    let (r, s, _) = run("show paid bills", links(&["Bills"]), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
}

#[test]
fn a_goal_handed_back_as_itself_is_asked_again_for_what_to_open() {
    let text = "open example.com and play some music";
    let plan = goal(text);
    let again = format!("do \"{text}\"");
    let planner = Scripted::new(&[&again, "open \"example.com\"", "ask \"stuck\""]);
    let (r, _, f) = run_as(&plan, links(&["A"]), &planner, &planner, |p| {
        p.handing(&["set volume to 30".into()])
    });
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    assert_eq!(opened(&f).len(), 1);
}

#[test]
fn what_was_asked_before_is_told_and_its_screens_only_after_the_opening() {
    let plan = goal("no, the other one");
    let before = Earlier {
        said: "find a cheap flight".into(),
        failed: true,
        ..Earlier::default()
    };
    let earlier = Earlier {
        said: "open my bill".into(),
        did: vec!["Opened example.com".into(), "Clicked May bill".into()],
        end: "Your May bill is open.".into(),
        failed: false,
    };
    let planner = Scripted::new(&["here", "ask \"stuck\""]);
    run_as(&plan, links(&["A"]), &planner, &planner, |p| {
        p.since(vec![before, earlier])
    });
    let asked = planner.asked();
    assert!(asked[0].contains("open my bill") && asked[0].contains("Opened example.com"));
    assert!(!asked[0].contains("May"), "{}", asked[0]);
    let first = "Earlier, the user asked: find a cheap flight (not reached)\nJust before,";
    assert!(asked[0].contains(first), "{}", asked[0]);
    assert!(asked[1].contains("Clicked May bill; ") || asked[1].contains("Clicked May bill"));
    assert!(asked[1].contains("Your May bill is open."));
}

#[test]
fn a_word_to_carry_on_opens_what_was_asked_before_and_is_no_way_of_its_own() {
    let click = click_on("Bills");
    let go_on = |said: &str, before: &str| {
        let plan = goal(said);
        let planner = Scripted::new(&["open \"example.com\"", &click, "done \"It is open.\""]);
        let checker = Scripted::new(&["yes"]);
        let earlier = Earlier {
            said: before.into(),
            failed: true,
            ..Earlier::default()
        };
        let (r, _, f) = run_as(&plan, links(&["Bills"]), &planner, &checker, |p| {
            p.since(vec![earlier])
        });
        assert!(planner.asked()[0].contains("It was not reached."));
        assert_eq!(opened(&f).len(), 1);
        assert_eq!(r.told, ["It is open."], "{r:?}");
        r.way.is_some_and(|w| !w.steps.is_empty())
    };
    assert!(!go_on("continue", "open the bills on example.com"));
    assert!(go_on("open the bills on example.com", "open the news"));
}

#[test]
fn an_answer_is_learned_with_the_goal_and_told_the_next_time() {
    let ask = "ask \"Which Rahul?\" \"Rahul Sharma\" \"Rahul Verma\"";
    let planner = Scripted::new(&["here", ask, "done \"Found him.\""]);
    let r = run_answering("find rahul", &["Rahul Verma"], &planner);
    let way = r.way.unwrap();
    assert!(way.also == ["Rahul Verma"] && way.steps.is_empty());

    let plan = goal("find rahul");
    let planner = Scripted::new(&["here", "ask \"stuck\""]);
    run_as(&plan, links(&["A"]), &planner, &planner, |p| {
        p.going(way::fit(&way, "find rahul"))
    });
    assert!(planner.asked().iter().all(|a| a.contains("Rahul Verma")));
}

#[test]
fn what_to_find_is_typed_without_asking_when_there_is_one_place_for_it() {
    let shop = || App {
        compose_name: "Search".into(),
        ..links(&["Bags"])
    };
    let goal = "find red cups on example.com";
    let says = ["open \"example.com\"\nfind \"red cups\"", "ask \"stuck\""];
    let planner = Scripted::new(&says);
    let (r, s, _) = run(goal, shop(), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    s.with(|a| assert_eq!(a.messages, ["red cups"]));
    assert_eq!(planner.asked().len(), 2);
    // A browser named before the site is no place of its own.
    let named = says[0].replacen("open", "open \"chrome\"\nopen", 1);
    let planner = Scripted::new(&[&named, says[1]]);
    let goal_named = format!("open chrome and {goal}");
    let (r, s, _) = run(&goal_named, shop(), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    s.with(|a| assert_eq!(a.messages, ["red cups"]));
    assert_eq!(planner.asked().len(), 2);
    // With no such place, the planner is shown the window.
    let planner = Scripted::new(&says);
    let (r, s, _) = run(goal, links(&["Bags"]), &planner, &planner);
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    s.with(|a| assert!(a.messages.is_empty()));
}

/// Something happens each time the planner has been asked, by how many times that is.
struct Then<'a> {
    mind: &'a Scripted,
    act: Box<dyn Fn(usize) + Send + Sync>,
}

impl Mind for Then<'_> {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        let answer = self.mind.ask(ask, cancel);
        (self.act)(self.mind.asked().len());
        answer
    }
}

/// Does something to the pretend app a while from now.
fn later(stage: &Stage, ms: u64, f: impl FnOnce(&mut App) + Send + 'static) {
    let stage = stage.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        stage.with(f);
    });
}

fn retitle(a: &mut App, title: &str) {
    let windows = a.windows.clone().unwrap();
    windows.state().titles.insert(WINDOW, title.into());
}

/// Runs a goal in a browser, and does `act` after each question, told how many there were.
fn browse(
    text: &str,
    setup: Setup,
    planner: &Scripted,
    act: impl Fn(&Stage, usize) + Send + Sync + 'static,
) -> (Ran, Stage) {
    let plan = goal(text);
    let setup = Setup {
        program: "chrome",
        ..setup
    };
    let stage = setup.stage.clone();
    let mind = Then {
        mind: planner,
        act: Box::new(move |n| act(&stage, n)),
    };
    let (r, s, _) = drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(&mind, planner, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
    });
    (r, s)
}

/// The page the first answer opens comes up in the browser.
fn page_comes(s: &Stage, asked: usize) {
    if asked == 1 {
        later(s, 200, |a| retitle(a, "Example"));
    }
}

fn rows(from: u64, n: u64) -> Vec<Element> {
    let row = |i: u64| element(20 + i, "link", &format!("Row {i}"), (400, 20, 100, 20));
    (from..from + n).map(row).collect()
}

#[test]
fn a_page_that_comes_up_after_the_first_look_is_asked_about_once_it_has_filled_in() {
    let planner = Scripted::new(&["open \"example.com\"", "wait", "ask \"what?\""]);
    let app = App {
        // The first look gives up while it still loads.
        asleep_reads: 12,
        coming: rows(0, 6),
        ..links(&["Bills"])
    };
    browse("show example.com", Setup::new(app), &planner, page_comes);
    let asked = planner.asked();
    assert!(asked[1].contains("(nothing)"), "{}", asked[1]);
    assert!(asked[2].contains("\"Row 0\""), "{}", asked[2]);
}

#[test]
fn a_planned_search_waits_for_its_box_on_a_page_that_is_half_there() {
    let planner = Scripted::new(&["open \"example.com\"\nfind \"red cups\"", "ask \"stuck\""]);
    let app = App {
        compose_name: "Search".into(),
        compose_gone: true,
        ..links(&["Bags"])
    };
    let (r, s) = browse(
        "find red cups on example.com",
        Setup::new(app),
        &planner,
        |s, n| {
            page_comes(s, n);
            if n == 1 {
                later(s, 2300, |a| a.compose_gone = false);
            }
        },
    );
    assert_eq!(r.asked, ["stuck"], "{r:?}");
    s.with(|a| assert_eq!(a.messages, ["red cups"]));
}

#[test]
fn a_search_planned_for_a_window_that_was_there_already_does_not_wait() {
    let t = transcript("find red cups here");
    let mind = Scripted::new(&["find \"red cups\"", "ask \"stuck\""]);
    let mut p = Planner::new(&mind, &mind, &t, CancelToken::new());
    assert!(p.opening().is_none());
    let seen = Seen {
        goal: "",
        recent: &[],
        did: &[],
        unchanged: 0,
        title: "Shop".into(),
        list: "3 link \"Bags\"".into(),
        ids: vec![ElemId(ShortId(3))],
        text: String::new(),
    };
    assert!(matches!(p.choose(&seen), Choice::Ask(_)));
}

/// A page with a search box and enough on it, where Enter does `after`.
fn searchable(after: impl FnMut(&mut App) + Send + 'static) -> App {
    let mut app = App {
        compose_name: "Search".into(),
        extra: rows(0, 20),
        after_enter: Some(Box::new(after)),
        ..App::default()
    };
    // The browser's own box, outside the page.
    app.extra
        .push(element(300, "textbox", "Address", (0, 705, 200, 20)));
    goes_to(&mut app, "shop.example");
    app
}

fn goes_to(a: &mut App, address: &str) {
    let mut found = a.extra.iter_mut().filter(|e| e.key == 300);
    found.next().unwrap().value = Some(address.into());
}

/// Types in the one search box and then does `next`.
fn searches(app: impl Fn() -> App, next: &str) -> Scripted {
    let look = Scripted::new(&["here", "ask \"what?\""]);
    run("find red cups", app(), &look, &look);
    let shown = &look.asked()[1];
    let next = match next {
        "enter" => next.to_owned(),
        name => format!("click {}", number(shown, name)),
    };
    let steps = format!("type {} \"red cups\"\n{next}", number(shown, "Search"));
    Scripted::new(&["here", &steps, "ask \"what?\""])
}

#[test]
fn the_page_a_search_leads_to_may_take_its_time_and_the_old_one_is_not_asked_about() {
    let app = |stage: Option<Stage>| {
        searchable(move |a| {
            // The old page answers with its suggestions first.
            a.extra.extend(rows(50, 5));
            if let Some(s) = &stage {
                later(s, 1700, |a| {
                    retitle(a, "Red cups");
                    a.extra = rows(100, 20);
                });
            }
        })
    };
    let planner = searches(|| app(None), "enter");
    let mut setup = Setup::new(App::default());
    let stage = setup.stage.clone();
    stage.with(|a| *a = app(Some(stage.clone())));
    setup.title = "Shop".into();
    browse("find red cups", setup, &planner, |_, _| ());
    let asked = planner.asked();
    assert!(asked[2].contains("Window: Red cups"), "{}", asked[2]);
    assert!(asked[2].contains("\"Row 100\""), "{}", asked[2]);
}

#[test]
fn a_button_pressed_right_after_the_words_leads_to_a_page_too() {
    let app = |stage: Option<Stage>| {
        let mut app = searchable(|_| ());
        app.extra
            .push(element(200, "button", "Go", (780, 20, 60, 20)));
        app.invokable.push(200);
        app.on_invoke = Some(Box::new(move |a, _| {
            a.extra.extend(rows(50, 5));
            if let Some(s) = &stage {
                later(s, 1700, |a| {
                    retitle(a, "Red cups");
                    a.extra = rows(100, 20);
                });
            }
        }));
        app
    };
    let planner = searches(|| app(None), "Go");
    let setup = Setup::new(App::default());
    let stage = setup.stage.clone();
    stage.with(|a| *a = app(Some(stage.clone())));
    browse("find red cups", setup, &planner, |_, _| ());
    let asked = planner.asked();
    assert!(asked[2].contains("Window: Red cups"), "{}", asked[2]);
    assert!(asked[2].contains("\"Row 100\""), "{}", asked[2]);
}

/// How long after Enter the goal ended.
fn since_enter(
    after: impl Fn(&mut App) + Send + Copy + 'static,
    cancel_after: Option<u64>,
) -> Duration {
    let entered = Arc::new(Mutex::new(None));
    let planner = searches(|| searchable(move |a| after(a)), "enter");
    let at = entered.clone();
    let app = searchable(move |a| {
        *at.lock().unwrap() = Some(Instant::now());
        after(a);
    });
    let plan = goal("find red cups");
    let setup = Setup {
        program: "chrome",
        ..Setup::new(app)
    };
    drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let cancel = r.cancel.clone();
        let begun = entered.clone();
        let stopper = cancel_after.map(|ms| {
            std::thread::spawn(move || {
                while begun.lock().unwrap().is_none() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(ms));
                cancel.cancel();
            })
        });
        let mut p = Planner::new(&planner, &planner, &plan.transcript, r.cancel.clone());
        e.run_goal(r, s, &mut p);
        if let Some(t) = stopper {
            t.join().unwrap();
        }
    });
    let entered = entered.lock().unwrap().unwrap();
    entered.elapsed()
}

#[test]
fn a_page_that_filters_in_place_or_a_task_that_is_stopped_does_not_wait_it_out() {
    let filtered = since_enter(|a| a.extra = rows(100, 20), None);
    assert!(filtered < Duration::from_millis(1500), "{filtered:?}");
    let same = |a: &mut App| a.extra.extend(rows(50, 5));
    let stopped = since_enter(same, Some(700));
    assert!(stopped < Duration::from_millis(1500), "{stopped:?}");
    // The address moved on, and the page hardly did.
    let moved = |a: &mut App| {
        a.extra.extend(rows(50, 5));
        goes_to(a, "shop.example/?q=red");
    };
    let moved = since_enter(moved, None);
    assert!(moved < Duration::from_millis(2000), "{moved:?}");
    let old = since_enter(same, None);
    assert!(old < Duration::from_millis(4500), "{old:?}");
}

/// A goal whose page could not be seen opening, over a window with nothing in it. Another comes up during
/// a wait.
fn comes_up_late(own: bool) -> Vec<String> {
    let planner = Scripted::new(&["open \"example.com\"", "wait", "ask \"what?\""]);
    let app = App {
        blank: Some(OTHER_WINDOW),
        ..links(&["Bills"])
    };
    let setup = Setup {
        foreground: OTHER_WINDOW,
        target: Some(OTHER_WINDOW),
        ..Setup::new(app)
    };
    browse("show example.com", setup, &planner, move |s, n| {
        if n != 2 {
            return;
        }
        later(s, 300, move |a| {
            let windows = a.windows.clone().unwrap();
            let mut w = windows.state();
            let pid = if own { std::process::id() } else { 7 };
            let exe = "a.exe".into();
            w.processes.insert(WINDOW, ProcInfo { pid, exe });
            w.foreground = Some(WINDOW);
        });
    });
    planner.asked()
}

#[test]
fn a_window_that_comes_up_late_is_the_one_worked_in_but_never_cays_own() {
    let asked = comes_up_late(false);
    assert!(asked[1].contains("(nothing)"), "{}", asked[1]);
    assert!(asked[2].contains("\"Bills\""), "{}", asked[2]);
    let asked = comes_up_late(true);
    assert!(asked[2].contains("(nothing)"), "{}", asked[2]);
}

#[test]
fn a_window_the_user_switches_to_is_not_worked_in_once_the_page_was_seen() {
    let planner = Scripted::new(&["open \"example.com\"", "wait", "ask \"what?\""]);
    let app = App {
        blank: Some(OTHER_WINDOW),
        ..links(&["Bills"])
    };
    browse("show example.com", Setup::new(app), &planner, |s, n| {
        page_comes(s, n);
        if n == 2 {
            later(s, 300, |a| {
                a.windows.clone().unwrap().state().foreground = Some(OTHER_WINDOW);
            });
        }
    });
    let asked = planner.asked();
    assert!(asked[2].contains("\"Bills\""), "{}", asked[2]);
}

#[test]
fn a_window_that_does_not_answer_for_a_moment_does_not_end_a_wait() {
    let planner = Scripted::new(&["here", "wait", "ask \"what?\""]);
    let setup = Setup::new(links(&["Bills"]));
    let (r, _) = browse("show the bills", setup, &planner, |s, n| {
        if n == 2 {
            s.with(|a| a.hung_reads = true);
            later(s, 500, |a| a.hung_reads = false);
        }
    });
    assert_eq!(r.asked, ["what?"], "{r:?}");
}

/// Answers from a script, except that the user says more during its question `at`, which it then answers only
/// when nobody waits any more.
struct Interrupted {
    script: Scripted,
    at: usize,
    to_worker: Arc<OnceLock<Sender<WorkerCmd>>>,
    unheard: Unheard,
    let_go: Mutex<bool>,
}

impl Interrupted {
    fn new(says: &[&str], at: usize) -> Interrupted {
        Interrupted {
            script: Scripted::new(says),
            at,
            to_worker: Arc::default(),
            unheard: Unheard::default(),
            let_go: Mutex::default(),
        }
    }
}

const MORE: &str = "no, the one from October";

impl Mind for Interrupted {
    fn ask(&self, ask: &Ask, cancel: &CancelToken) -> Result<String, UserText> {
        if self.script.asked().len() != self.at {
            return self.script.ask(ask, cancel);
        }
        self.script.asked.lock().unwrap().push(ask.user.to_owned());
        let worker = self.to_worker.get().unwrap();
        worker
            .send(WorkerCmd::Added(UserText(MORE.into())))
            .unwrap();
        self.unheard.more();
        let end = Instant::now() + Duration::from_secs(10);
        while !cancel.is_cancelled() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        *self.let_go.lock().unwrap() = cancel.is_cancelled();
        Err(UserText("Nobody waited.".into()))
    }
}

/// Runs a goal whose user says more during a question of `cut`.
fn interrupted(planner: &dyn Mind, checker: &dyn Mind, cut: &Interrupted) -> (Ran, Stage) {
    let plan = goal("tell me the bill");
    let setup = Setup {
        to_worker: cut.to_worker.clone(),
        ..Setup::new(links(&["Bills"]))
    };
    let (r, s, _) = drive(&plan, setup, TaskKind::Loop, |e, r, _, s| {
        let mut p = Planner::new(planner, checker, &plan.transcript, r.cancel.clone())
            .hearing(&cut.unheard);
        e.run_goal(r, s, &mut p);
    });
    assert!(*cut.let_go.lock().unwrap(), "the question was let go");
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert!(r.asked.is_empty() && r.failed.is_empty(), "{r:?}");
    (r, s)
}

#[test]
fn what_the_user_adds_ends_the_question_under_way_and_no_step_is_done_twice() {
    let click = click_on("Bills");
    let planner = Interrupted::new(&["here", &click, "done \"It is 42 rupees.\""], 2);
    let checker = Scripted::new(&["yes"]);
    let (r, s) = interrupted(&planner, &checker, &planner);
    assert_eq!(r.told, ["It is 42 rupees."]);
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
    let asked = planner.script.asked();
    assert_eq!(asked.len(), 4, "{asked:?}");
    assert!(!asked[2].contains(MORE), "{}", asked[2]);
    assert!(asked[3].contains(MORE), "{}", asked[3]);
    assert!(asked[3].contains("1. Clicked Bills"), "{}", asked[3]);
}

#[test]
fn what_the_user_adds_before_anything_opened_has_that_question_asked_again() {
    let planner = Interrupted::new(&["here", "done \"It is 42 rupees.\""], 0);
    let checker = Scripted::new(&["yes"]);
    let (r, _) = interrupted(&planner, &checker, &planner);
    assert_eq!(r.told, ["It is 42 rupees."]);
    let asked = planner.script.asked();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(asked[1].contains(MORE), "{}", asked[1]);
    assert!(
        !asked[1].contains("The bill is"),
        "it has no screen in it: {}",
        asked[1]
    );
}

#[test]
fn a_goal_the_user_adds_to_is_not_done_before_it_is_looked_at_again() {
    let planner = Scripted::new(&["here", "done \"It is 7.\"", "done \"It is 42 rupees.\""]);
    let checker = Interrupted::new(&["yes"], 0);
    let (r, _) = interrupted(&planner, &checker, &checker);
    assert_eq!(r.told, ["It is 42 rupees."]);
    let asked = planner.asked();
    assert!(asked[2].contains(MORE), "{}", asked[2]);
}
