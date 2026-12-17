//! Browser and page commands from the words to the pretend app: the rules, the real executor, the gate
//! and the classifier. The pages are made up, so nothing here leans on one site.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use cay_platform::fakes::{Fakes, platform};
use cay_platform::{ElemState, Element, HeldLocks, Key, KnownFolder, Platform};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::ids::{AliasId, TaskId};
use cay_skill_api::skill::{CancelToken, Ctx, MemoryView, Skill, SkillError};

use super::browse::Open;
use super::quick_tests::{plan_for, reads, said_in};
use super::testkit::*;
use crate::exec::step::CardAnswer;
use crate::router::l0::{Context, L0Result};
use crate::sched::TaskState;

// ---- the words ----------------------------------------------------------------------------------

#[test]
fn any_site_and_any_profile_are_read() {
    for (text, want) in [
        (
            "open classroom in my college profile",
            "browser.open account=college site=classroom",
        ),
        (
            "open some obscure blog in my office profile",
            "browser.open account=office site=some obscure blog",
        ),
        (
            "college profile pe classroom kholo",
            "browser.open account=college site=classroom",
        ),
        (
            "open github.com/a/b in my a1@college.ac.in profile",
            "browser.open account=a1@college.ac.in site=github.com/a/b",
        ),
        ("open my office profile", "browser.open account=office"),
        (
            "open my college chrome profile",
            "browser.open account=college chrome",
        ),
        (
            "open reddit in edge",
            "browser.open browser=edge site=reddit",
        ),
        ("go to example.org", "browser.open address=example.org"),
        ("open github.com", "browser.open address=github.com"),
        (
            "search youtube for lofi beats",
            "browser.open query=lofi beats site=youtube",
        ),
        (
            "search for lofi beats on youtube",
            "browser.open query=lofi beats site=youtube",
        ),
        (
            "search the web for rust traits",
            "browser.open query=rust traits",
        ),
    ] {
        assert_eq!(reads(text), want, "{text}");
    }
}

#[test]
fn page_commands_are_read() {
    for (text, want) in [
        ("click comments", "page.press thing=comments"),
        ("click on Assignment 3", "page.press thing=Assignment 3"),
        ("press the next button", "page.press thing=next"),
        ("like the video", "page.press action=like what=video"),
        (
            "follow this channel",
            "page.press action=follow what=channel",
        ),
        ("pause the video", "page.media action=pause"),
        ("make it fullscreen", "page.media action=full screen"),
        ("play", "page.media action=play"),
        ("exit full screen", "page.media action=exit full screen"),
        ("find pricing on this page", "page.text find=pricing"),
        ("search for shoes here", "page.text query=shoes"),
        ("search this site for shoes", "page.text query=shoes"),
        ("copy this page", "page.text copy=copy this page"),
        ("paste it here", "app.keys action=paste"),
    ] {
        assert_eq!(reads(text), want, "{text}");
    }
    assert_eq!(reads("click here"), "screen.point how=click here");
    assert_eq!(reads("open notepad"), "app.launch app=notepad");
    assert_eq!(reads("open battle.net"), "app.launch app=battle.net");
}

#[test]
fn a_second_command_or_a_pointed_word_is_left_to_the_model() {
    for text in [
        "open youtube in my college profile and search for lofi",
        "open assignment 3 in classroom on my college profile",
        "click that",
        "open the project folder in my office profile",
    ] {
        assert_eq!(said_in(text, Context::default()), L0Result::Miss, "{text}");
    }
}

// ---- opening ------------------------------------------------------------------------------------

struct Saved(Vec<(&'static str, &'static str, &'static str)>);

impl MemoryView for Saved {
    fn fact(&self, _: &str) -> Option<String> {
        None
    }
    fn aliases(&self, kind: &str) -> Vec<(AliasId, String, String, bool)> {
        self.0
            .iter()
            .filter(|(k, ..)| *k == kind)
            .map(|(_, s, t)| (AliasId(1), (*s).into(), (*t).into(), false))
            .collect()
    }
    fn place(&self, _: &str, _: Option<&str>) -> Option<String> {
        None
    }
}

/// A PC with two Chrome profiles, in a folder of its own that goes with it.
struct Pc {
    dir: PathBuf,
    platform: Platform,
    fakes: Fakes,
}

impl Pc {
    fn new() -> Pc {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cay-browse-{}-{n}", std::process::id()));
        let data = dir.join("Google/Chrome/User Data");
        std::fs::create_dir_all(data.join("Profile 1")).unwrap();
        std::fs::write(
            data.join("Local State"),
            r#"{"profile": {"last_used": "Default", "info_cache": {
                "Default": {"name": "Asha", "user_name": "asha@gmail.com"},
                "Profile 1": {"name": "Uni", "user_name": "a1@college.ac.in", "hosted_domain": "college.ac.in"},
                "Profile 2": {"name": "One", "user_name": "a@one.example", "hosted_domain": "one.example"},
                "Profile 3": {"name": "Two", "user_name": "a@two.example", "hosted_domain": "two.example"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            data.join("Profile 1/Bookmarks"),
            r#"{"roots": {"bar": {"children": [{"name": "Lab portal", "url": "https://lab.example/x"}]}}}"#,
        )
        .unwrap();
        let (platform, fakes) = platform();
        fakes
            .shell
            .state()
            .folders
            .insert(KnownFolder::LocalAppData, dir.clone());
        Pc {
            dir,
            platform,
            fakes,
        }
    }

    /// What opening it does, or why it won't.
    fn open(&self, text: &str, memory: &Saved) -> Result<Vec<String>, String> {
        self.open_args(&plan_for(text).lines[0].args, memory)
    }

    fn open_args(&self, args: &Args, memory: &Saved) -> Result<Vec<String>, String> {
        let locks = HeldLocks::none();
        let ctx = Ctx {
            task: TaskId(1),
            platform: &self.platform,
            memory,
            ext: None,
            cancel: CancelToken::new(),
            deadline: Instant::now() + Duration::from_secs(1),
            locks: &locks,
            bench: false,
            profile: None,
            target: None,
            turns: None,
        };
        let done = Open
            .check(args, &ctx)
            .and_then(|_| Open.preview(args, &ctx))
            .and_then(|_| Open.run(args, &ctx));
        match done {
            Ok(_) => Ok(self.fakes.shell.log.calls()),
            Err(SkillError::Precondition(u)) => Err(u.0),
            Err(e) => panic!("{e:?}"),
        }
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const NOTHING: Saved = Saved(Vec::new());

#[test]
fn a_site_opens_in_the_profile_that_was_named() {
    for (text, folder, url) in [
        (
            "open classroom in my college profile",
            "Profile 1",
            "https://www.google.com/search?q=classroom",
        ),
        (
            "open lab portal in my college profile",
            "Profile 1",
            "https://lab.example/x",
        ),
        (
            "open news.example.org in my personal profile",
            "Default",
            "https://news.example.org",
        ),
        (
            "open some blog in my college profile",
            "Profile 1",
            "https://www.google.com/search?q=some%20blog",
        ),
    ] {
        let calls = Pc::new().open(text, &NOTHING).unwrap();
        let [call] = &calls[..] else {
            panic!("{text}: {calls:?}")
        };
        assert!(call.contains(&format!("\"{folder}\"")), "{text}: {call}");
        assert!(call.contains(&format!("\"{url}\"")), "{text}: {call}");
    }
}

#[test]
fn two_profiles_that_fit_ask_until_one_is_saved() {
    let pc = Pc::new();
    let why = pc
        .open("open reddit in my office profile", &NOTHING)
        .unwrap_err();
    assert_eq!(why, "Which one: a@one.example, a@two.example?");
    assert!(pc.fakes.shell.log.calls().is_empty(), "nothing opened");
    let saved = Saved(vec![("email", "office", "a@two.example")]);
    let calls = pc.open("open reddit in my office profile", &saved).unwrap();
    assert!(calls[0].contains("\"Profile 3\""), "{calls:?}");
}

#[test]
fn with_no_profile_named_the_default_browser_decides() {
    let calls = Pc::new().open("go to example.org", &NOTHING).unwrap();
    assert!(calls[0].starts_with("open"), "{calls:?}");
    assert!(!calls[0].contains("profile"), "{calls:?}");
}

#[test]
fn a_page_never_chooses_what_opens() {
    let arg = Arg::new(ArgValue::Text("evil.example".into()), ArgProvenance::Page).unwrap();
    let args = Args([("address".into(), arg)].into_iter().collect());
    let pc = Pc::new();
    assert!(pc.open_args(&args, &NOTHING).is_err());
    assert!(pc.fakes.shell.log.calls().is_empty());
}

// ---- on a page ----------------------------------------------------------------------------------

fn at(n: u64, role: &str, name: &str) -> Element {
    element(K_EXTRA + n, role, name, (10, 60 + 12 * n as i32, 80, 10))
}

fn link(n: u64, name: &str, to: &str) -> Element {
    let mut e = at(n, "link", name);
    e.value = Some(to.into());
    e
}

/// A page with no message box, where every control answers to `invoke`.
fn page(extra: Vec<Element>) -> App {
    App {
        invokable: extra.iter().map(|e| e.key).collect(),
        extra,
        compose_gone: true,
        ..App::default()
    }
}

#[test]
fn a_link_is_pressed_by_its_name_without_asking() {
    let app = page(vec![
        link(0, "Home", "https://a.example/"),
        link(1, "Pricing", "https://a.example/p"),
        link(2, "Pricing for schools", "https://a.example/s"),
    ]);
    let (r, s, _) = run_plan(&plan_for("click pricing"), Setup::new(app));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert!(r.titles.is_empty(), "no card for a link");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA + 1]));
}

#[test]
fn a_control_is_found_however_long_the_page_is() {
    let mut all: Vec<Element> = (0..40)
        .map(|n| {
            let mut e = link(
                n,
                &format!("Story number {n} of many"),
                "https://a.example/",
            );
            e.rect.y = 60 + n as i32;
            e
        })
        .collect();
    all.push(link(45, "Quarterly numbers", "https://a.example/q"));
    let (r, s, _) = run_plan(&plan_for("click quarterly numbers"), Setup::new(page(all)));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA + 45]));
}

#[test]
fn two_that_fit_ask_unless_they_go_to_one_place() {
    let two = |second: &str| {
        page(vec![
            link(
                0,
                "Episode 9 with Ravi 12 minutes",
                "https://v.example/w?v=1&x=2",
            ),
            link(1, "Episode 9 with Ravi part two", second),
        ])
    };
    let (r, s, _) = run_plan(
        &plan_for("click episode 9 with Ravi"),
        Setup::new(two("https://v.example/w?v=2")),
    );
    assert!(r.failed[0].starts_with("Which one: Episode 9"), "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty()));
    let (_, s, _) = run_plan(
        &plan_for("click episode 9 with Ravi"),
        Setup::new(two("https://v.example/w?v=1&y=3")),
    );
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
}

#[test]
fn an_unknown_button_waits_for_yes_and_buying_is_never_pressed() {
    for (text, name, answer, pressed, cards) in [
        ("click export", "Export", CardAnswer::Declined, false, 1),
        ("click export", "Export", CardAnswer::Confirmed, true, 1),
        ("click buy now", "Buy now", CardAnswer::Confirmed, false, 0),
        ("click log in", "Log in", CardAnswer::Confirmed, false, 0),
        ("click send", "Send", CardAnswer::Confirmed, false, 0),
    ] {
        let app = page(vec![at(0, "button", name)]);
        let (r, s, _) = run_plan(&plan_for(text), Setup::new(app).saying(answer));
        assert_eq!(r.titles.len(), cards, "{name}: {r:?}");
        s.with(|a| assert_eq!(a.invoked.contains(&K_EXTRA), pressed, "{name}: {r:?}"));
    }
}

#[test]
fn a_row_around_a_link_is_the_link() {
    let link = link(1, "Talk", "https://a.example/t");
    let mut row = at(0, "listitem", "Talk");
    row.rect = link.rect;
    let (r, s, _) = run_plan(&plan_for("click talk"), Setup::new(page(vec![row, link])));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA + 1]));
}

fn watch_page(state: Option<ElemState>) -> App {
    let mut like = at(0, "button", "like this video along with 20 other people");
    like.state = state;
    page(vec![
        like,
        at(1, "button", "Dislike this video"),
        at(2, "button", "Like this comment along with 3 other people"),
        at(3, "button", "Like this comment along with 4 other people"),
    ])
}

#[test]
fn a_like_waits_for_yes_and_goes_to_what_was_named() {
    let (r, s, _) = run_plan(
        &plan_for("like the video"),
        Setup::new(watch_page(Some(ElemState::Off))),
    );
    assert_eq!(r.titles.len(), 1, "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty(), "declined"));

    let setup = Setup::new(watch_page(Some(ElemState::Off))).saying(CardAnswer::Confirmed);
    let (r, s, _) = run_plan(&plan_for("like the video"), setup);
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
}

#[test]
fn a_like_that_is_there_already_is_not_taken_back() {
    let setup = Setup::new(watch_page(Some(ElemState::On))).saying(CardAnswer::Confirmed);
    let (r, s, _) = run_plan(&plan_for("like the video"), setup);
    assert!(r.failed[0].contains("already"), "{r:?}");
    assert!(r.titles.is_empty());
    s.with(|a| assert!(a.invoked.is_empty()));
}

#[test]
fn a_like_that_could_be_several_asks_which() {
    let app = page(vec![at(0, "button", "Like"), at(1, "button", "Like")]);
    let setup = Setup::new(app).saying(CardAnswer::Confirmed);
    let (r, s, _) = run_plan(&plan_for("like this post"), setup);
    assert!(r.failed[0].contains("more than one"), "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty()));
}

#[test]
fn a_filled_box_beside_a_player_does_not_make_play_a_send() {
    let mut notes = at(1, "textbox", "Code");
    notes.value = Some("half a thought".into());
    let app = page(vec![at(0, "button", "play"), notes]);
    let (r, s, _) = run_plan(&plan_for("play the video"), Setup::new(app));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert!(r.titles.is_empty(), "{r:?}");
    s.with(|a| assert_eq!(a.invoked, [K_EXTRA]));
}

#[test]
fn a_players_own_buttons_run_without_asking() {
    let app = || {
        page(vec![
            at(0, "button", "Pause (k)"),
            at(1, "button", "Full screen (f)"),
            at(2, "button", "Play next"),
        ])
    };
    for (text, key) in [("pause the video", 0), ("make it fullscreen", 1)] {
        let (r, s, _) = run_plan(&plan_for(text), Setup::new(app()));
        assert_eq!(r.state, Some(TaskState::Done), "{text}: {r:?}");
        assert!(r.titles.is_empty(), "{text}");
        s.with(|a| assert_eq!(a.invoked, [K_EXTRA + key], "{text}"));
    }
    let (r, s, _) = run_plan(&plan_for("play"), Setup::new(app()));
    assert!(r.failed[0].contains("already playing"), "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty()));
}

#[test]
fn a_video_already_full_screen_is_not_pressed_out_of_it() {
    let mut full = at(0, "button", "Full screen (f)");
    full.state = Some(ElemState::On);
    let (r, s, _) = run_plan(
        &plan_for("make it fullscreen"),
        Setup::new(page(vec![full])),
    );
    assert!(r.failed[0].contains("already full screen"), "{r:?}");
    s.with(|a| assert!(a.invoked.is_empty()));
}

fn search_page(name: &str) -> App {
    App {
        compose_name: name.into(),
        compose: "old words".into(),
        ..App::default()
    }
}

#[test]
fn a_site_search_replaces_what_the_box_held_and_presses_enter_once() {
    let (r, s, _) = run_plan(
        &plan_for("search for red shoes here"),
        Setup::new(search_page("Search products")),
    );
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| {
        assert_eq!(a.messages, ["red shoes"]);
        assert_eq!(a.enters.len(), 1);
        assert!(!a.unheld_press);
    });
}

#[test]
fn a_message_box_is_never_searched_in() {
    let (r, s, _) = run_plan(
        &plan_for("search for red shoes here"),
        Setup::new(search_page("Type a message")),
    );
    assert!(r.failed[0].contains("search box"), "{r:?}");
    s.with(|a| assert!(a.enters.is_empty() && a.pastes == 0));
}

#[test]
fn a_search_that_did_not_land_in_the_box_is_not_sent() {
    let mut app = search_page("Search");
    app.paste_lost = true;
    let (r, s, _) = run_plan(&plan_for("search for red shoes here"), Setup::new(app));
    assert_eq!(r.failed.len(), 1);
    s.with(|a| assert!(a.enters.is_empty()));
}

#[test]
fn words_are_found_with_the_browsers_own_bar() {
    let app = App {
        find_opens: true,
        ..App::default()
    };
    let mut setup = Setup::new(app);
    setup.program = "chrome";
    let (r, s, _) = run_plan(&plan_for("find late fees on this page"), setup);
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| {
        assert_eq!(a.compose, "late fees");
        assert_eq!(a.keys[0].0, Key::Char('f'));
        assert!(a.enters.is_empty());
    });
}

#[test]
fn a_page_is_copied_whole_and_an_unreadable_one_leaves_the_clipboard() {
    let app = App {
        page_text: Some("Title\r\n\r\nFar below the fold".into()),
        ..App::default()
    };
    let (r, _, f) = run_plan(&plan_for("copy this page"), Setup::new(app));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(
        f.clipboard.state().text.as_deref(),
        Some("Title\n\nFar below the fold")
    );
    let (r, _, f) = run_plan(&plan_for("copy this page"), Setup::new(App::default()));
    assert_eq!(r.failed.len(), 1);
    assert_eq!(f.clipboard.state().text, None);
}

#[test]
fn a_paste_goes_into_a_box_and_never_a_terminal() {
    for (terminal, pastes) in [(false, 1), (true, 0)] {
        let mut setup = Setup::new(App {
            focused: true,
            ..App::default()
        });
        setup.terminal = terminal;
        let (r, s, _) = run_plan(&plan_for("paste it here"), setup);
        s.with(|a| assert_eq!(a.pastes, pastes, "{r:?}"));
    }
}
