//! Quick commands from the words to the pretend app: the rules, the real executor, the gate and the
//! classifier.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use cay_platform::{Key, Mods, Point};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::plan::Plan;

use super::quick::{STEP, half, quick_manifests, taught};
use super::testkit::*;
use crate::exec::step::CardAnswer;
use crate::exec::testkit::transcript;
use crate::router::alias::Aliases;
use crate::router::l0::{Context, L0Result, Repeat, Rules, route};
use crate::router::normalise::Lexicon;
use crate::sched::TaskState;

const CTRL: Mods = Mods {
    ctrl: true,
    alt: false,
    shift: false,
    win: false,
};
const PLAIN: Mods = Mods {
    ctrl: false,
    ..CTRL
};
const OVER_SEND: Point = Point { x: 790, y: 660 };

/// The shipped skills and the quick ones together, as a coordinator has them.
fn rules() -> &'static Rules {
    static R: OnceLock<Rules> = OnceLock::new();
    R.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut set = ManifestSet::load_dir(&root.join("skills")).unwrap();
        for m in quick_manifests() {
            set = set.with(m).unwrap();
        }
        Rules::new(
            &set,
            Lexicon::load(&root.join("evals/lexicon.tsv")).unwrap(),
        )
    })
}

fn said_in(text: &str, ctx: Context) -> L0Result {
    let aliases = Aliases::new(Vec::new(), rules().lexicon());
    route(&transcript(text), rules(), &aliases, &ctx)
}

fn plan_for(text: &str) -> Plan {
    match said_in(text, Context::default()) {
        L0Result::Plan(p) => p,
        other => panic!("{text}: {other:?}"),
    }
}

/// The skill and its values, as `way=down what=scroll`.
fn reads(text: &str) -> String {
    let p = plan_for(text);
    let show = |v: &ArgValue| match v {
        ArgValue::Enum(s) | ArgValue::Text(s) => s.clone(),
        ArgValue::Int(n) => n.to_string(),
        other => format!("{other:?}"),
    };
    let Args(args) = &p.lines[0].args;
    let args = args
        .iter()
        .map(|(n, a)| format!(" {n}={}", show(a.value())));
    format!("{}{}", p.lines[0].skill.0, args.collect::<String>())
}

#[test]
fn steps_are_read_in_english_and_hinglish() {
    for (text, want) in [
        ("scroll down", "way=down what=scroll"),
        ("please scroll up", "way=up what=scroll"),
        ("page down", "way=down what=page"),
        (
            "scroll down half a page",
            "size=half a page way=down what=scroll",
        ),
        ("scroll down a page", "size=a page way=down what=scroll"),
        ("scroll down a little", "size=a little way=down what=scroll"),
        ("scroll down 5", "amount=5 way=down what=scroll"),
        ("volume up", "way=up what=volume"),
        ("turn the volume down", "way=down what=volume"),
        ("turn down the volume", "way=down what=volume"),
        ("increase volume by 20", "amount=20 way=up what=volume"),
        ("awaaz kam karo", "way=down what=volume"),
        ("volume badhao", "way=up what=volume"),
        ("brightness kam kar do", "way=down what=brightness"),
        ("neeche scroll karo", ""),
    ] {
        if want.is_empty() {
            assert_eq!(said_in(text, Context::default()), L0Result::Miss, "{text}");
        } else {
            assert_eq!(reads(text), format!("{STEP} {want}"), "{text}");
        }
    }
    assert_eq!(reads("volume 30 karo"), "audio.volume level=30");
}

#[test]
fn shortcuts_keys_typing_and_clicks_are_read() {
    for (text, want) in [
        ("next tab", "app.keys action=next tab"),
        ("go to the previous tab", "app.keys action=previous tab"),
        ("open a new tab", "app.keys action=new tab"),
        ("go back", "app.keys action=go back"),
        ("refresh the page", "app.keys action=reload"),
        ("zoom in", "app.keys action=zoom in"),
        ("press ctrl+t", "keys.press key=ctrl t"),
        ("press the escape key", "keys.press key=escape"),
        ("type hello world", "screen.type literal=hello world"),
        ("click here", "screen.point how=click here"),
        ("right click", "screen.point how=right click"),
    ] {
        assert_eq!(reads(text), want, "{text}");
    }
}

#[test]
fn what_only_looks_like_one_is_left_to_the_model() {
    for text in [
        "type a reply to Anna",
        "type my address in the form",
        "press the send button",
        "open the settings and turn on dark mode",
        "go back to the inbox",
        "find Manan on this page",
        "scroll down to the comments",
        "forward",
        "again",
        "a little more",
    ] {
        assert_eq!(said_in(text, Context::default()), L0Result::Miss, "{text}");
    }
}

#[test]
fn again_repeats_only_just_after_a_step() {
    let ctx = Context {
        repeatable: true,
        ..Context::default()
    };
    for text in [
        "again",
        "once more",
        "ek baar aur",
        "Phir se",
        "dobara please",
    ] {
        assert_eq!(said_in(text, ctx), L0Result::Repeat(Repeat::Same), "{text}");
    }
    for text in ["a little more", "thoda aur", "thora aur"] {
        assert_eq!(said_in(text, ctx), L0Result::Repeat(Repeat::Half), "{text}");
    }
    assert_eq!(said_in("again and again", ctx), L0Result::Miss);
}

#[test]
fn the_model_router_is_not_offered_what_it_was_never_taught() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let shipped = ManifestSet::load_dir(&root).unwrap();
    let before: Vec<_> = shipped.iter().map(|m| m.id.clone()).collect();
    let mut all = shipped;
    for m in quick_manifests() {
        all = all.with(m).unwrap();
    }
    let after: Vec<_> = taught(&all).unwrap().iter().map(|m| m.id.clone()).collect();
    assert_eq!(after, before);
}

#[test]
fn a_scroll_turns_the_wheel_under_the_pointer_or_in_the_middle() {
    let at = Point { x: 300, y: 200 };
    let over = App {
        pointer: Some(at),
        ..App::default()
    };
    let (r, s, _) = run_plan(&plan_for("scroll down"), Setup::new(over));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| {
        assert_eq!(a.scrolls, [(at, -6)]);
        assert!(!a.unheld_press);
    });

    let outside = App {
        pointer: Some(Point { x: 5000, y: 0 }),
        ..App::default()
    };
    let (_, s, _) = run_plan(&plan_for("scroll up a page"), Setup::new(outside));
    s.with(|a| assert_eq!(a.scrolls, [(Point { x: 500, y: 400 }, 7)]));
}

#[test]
fn half_a_scroll_turns_half_as_far() {
    let mut p = plan_for("scroll down");
    p.lines[0].args = half(&p.lines[0].args).unwrap();
    let (r, s, _) = run_plan(&p, Setup::new(App::default()));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.scrolls[0].1, -3));
}

#[test]
fn a_window_on_top_stops_a_scroll() {
    let mut setup = Setup::new(App::default());
    setup.over_all = Some(OTHER_WINDOW);
    let (r, s, _) = run_plan(&plan_for("scroll down"), setup);
    assert_eq!(r.failed.len(), 1);
    s.with(|a| assert!(a.scrolls.is_empty()));
}

#[test]
fn volume_and_brightness_move_and_are_read_back() {
    let (r, _, f) = run_plan(&plan_for("volume up"), Setup::new(App::default()));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(f.audio.state().volume, 60);
    let (_, _, f) = run_plan(
        &plan_for("turn brightness down a lot"),
        Setup::new(App::default()),
    );
    assert_eq!(f.display.state().brightness, 20);
}

#[test]
fn a_shortcut_is_one_key_press_and_browser_ones_need_a_browser() {
    let (r, s, _) = run_plan(&plan_for("next tab"), Setup::new(App::default()));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.keys, [(Key::Tab, CTRL)]));

    let (r, s, _) = run_plan(&plan_for("reload"), Setup::new(App::default()));
    assert!(r.failed[0].contains("browser"));
    s.with(|a| assert!(a.keys.is_empty()));

    let mut setup = Setup::new(App::default());
    setup.program = "chrome";
    let (_, s, _) = run_plan(&plan_for("reload"), setup);
    s.with(|a| assert_eq!(a.keys, [(Key::Char('r'), CTRL)]));
}

#[test]
fn enter_is_never_pressed_and_delete_asks() {
    let (r, s, _) = run_plan(
        &plan_for("press enter"),
        Setup::new(App::default()).saying(CardAnswer::Confirmed),
    );
    assert!(r.titles.is_empty() && r.failed.len() == 1);
    s.with(|a| assert!(a.keys.is_empty()));

    let (r, s, _) = run_plan(&plan_for("press delete"), Setup::new(App::default()));
    assert_eq!(r.titles, ["Press delete"]);
    s.with(|a| assert!(a.keys.is_empty(), "declined"));

    let (_, s, _) = run_plan(
        &plan_for("press delete"),
        Setup::new(App::default()).saying(CardAnswer::Confirmed),
    );
    s.with(|a| assert_eq!(a.keys, [(Key::Delete, PLAIN)]));
}

#[test]
fn space_on_a_focused_send_button_does_not_press_it() {
    let mut app = App::default();
    let mut b = element(K_EXTRA, "button", "Send", (10, 10, 20, 20));
    b.focused = true;
    app.extra = vec![b];
    let (r, s, _) = run_plan(
        &plan_for("press space"),
        Setup::new(app).saying(CardAnswer::Confirmed),
    );
    assert_eq!(r.failed.len(), 1, "{r:?}");
    s.with(|a| assert!(a.keys.is_empty()));
}

fn in_the_box() -> App {
    App {
        focused: true,
        ..App::default()
    }
}

#[test]
fn typing_goes_where_the_cursor_is_and_never_presses_enter() {
    let (r, s, _) = run_plan(&plan_for("type hello there"), Setup::new(in_the_box()));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| {
        assert_eq!(a.compose, "hello there");
        assert!(a.enters.is_empty() && a.messages.is_empty());
        assert_eq!((a.typed_batches, a.pastes), (0, 1));
    });
    assert_eq!(r.verified, ["Yes"]);
    let (r, s, _) = run_plan(&plan_for("type hello"), Setup::new(App::default()));
    assert_eq!(r.failed.len(), 1, "no cursor in a box");
    s.with(|a| assert_eq!(a.pastes, 0));
}

#[test]
fn typing_into_a_box_with_text_counts_only_what_is_new() {
    for (gone, sure) in [(false, true), (true, false)] {
        let mut app = in_the_box();
        app.compose = "hello there ".into();
        app.paste_lost = gone;
        let (r, _, _) = run_plan(&plan_for("type hello there"), Setup::new(app));
        assert_eq!(r.verified[0] == "Yes", sure, "{r:?}");
    }
}

#[test]
fn a_destructive_command_is_not_typed_into_a_terminal() {
    for (terminal, typed) in [(true, 0), (false, 1)] {
        let mut setup = Setup::new(in_the_box());
        setup.terminal = terminal;
        let (r, s, _) = run_plan(&plan_for("type del notes"), setup);
        s.with(|a| assert_eq!(a.pastes, typed, "{r:?}"));
    }
    // An editor's own terminal is a box in another app's window.
    let mut app = in_the_box();
    app.compose_name = "Terminal 1, pwsh".into();
    let (r, s, _) = run_plan(&plan_for("type del notes"), Setup::new(app));
    assert!(r.failed[0].contains("terminal"));
    s.with(|a| assert_eq!(a.pastes, 0));
}

#[test]
fn click_here_follows_what_is_under_the_pointer() {
    let on_link = |name: &str| {
        let mut e = element(K_EXTRA, "tab", name, (10, 10, 60, 20));
        e.enabled = true;
        App {
            pointer: Some(Point { x: 20, y: 15 }),
            extra: vec![e],
            ..App::default()
        }
    };
    let (r, s, f) = run_plan(&plan_for("click here"), Setup::new(on_link("Photos")));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    s.with(|a| assert_eq!(a.clicks, [Point { x: 20, y: 15 }]));
    let calls = f.overlay.log.calls();
    assert!(calls.iter().any(|c| c.starts_with("point(")), "{calls:?}");

    let app = App {
        pointer: Some(OVER_SEND),
        ..App::default()
    };
    let (r, s, _) = run_plan(
        &plan_for("click here"),
        Setup::new(app).saying(CardAnswer::Confirmed),
    );
    assert_eq!(r.failed.len(), 1, "a send needs its own command: {r:?}");
    s.with(|a| assert!(a.clicks.is_empty()));
}

#[test]
fn a_double_click_is_two_and_nothing_is_clicked_outside_the_window() {
    let tab = element(K_EXTRA, "tab", "Photos", (10, 10, 60, 20));
    let app = App {
        pointer: Some(Point { x: 20, y: 15 }),
        extra: vec![tab],
        ..App::default()
    };
    let (_, s, _) = run_plan(&plan_for("double click"), Setup::new(app));
    s.with(|a| assert_eq!(a.clicks.len(), 2));

    let (r, s, _) = run_plan(&plan_for("click here"), Setup::new(App::default()));
    assert_eq!(r.failed.len(), 1, "no pointer");
    s.with(|a| assert!(a.clicks.is_empty()));
}

#[test]
fn where_is_a_button_outlines_it_and_clicks_nothing() {
    assert_eq!(
        reads("where is the Export button"),
        "screen.show thing=Export"
    );
    let app = App {
        extra: vec![
            element(K_EXTRA, "button", "Export", (10, 10, 60, 20)),
            element(K_EXTRA + 1, "button", "Export all", (10, 40, 60, 20)),
        ],
        ..App::default()
    };
    let (r, s, f) = run_plan(&plan_for("where is the export button"), Setup::new(app));
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(f.overlay.state().badges[0].rect.y, 10);
    s.with(|a| assert!(a.clicks.is_empty() && a.invoked.is_empty()));

    let (r, _, _) = run_plan(
        &plan_for("where is the rocket button"),
        Setup::new(App::default()),
    );
    assert!(r.failed[0].contains("can't see"));
}

#[test]
fn a_preview_does_nothing_and_says_what_and_where() {
    let tab = element(K_EXTRA, "tab", "Photos", (10, 10, 60, 20));
    let at = tab.rect;
    let app = || App {
        pointer: Some(Point { x: 20, y: 15 }),
        extra: vec![tab.clone()],
        focused: true,
        ..App::default()
    };
    for (text, title, asks, place) in [
        ("click here", "Click here", false, Some(at)),
        ("scroll down", "Scroll down", false, None),
        ("press delete", "Press delete", true, None),
        ("volume up", "Turn the volume up", false, None),
    ] {
        let setup = Setup::new(app()).saying(CardAnswer::Confirmed);
        setup.stage.preview.store(true, Ordering::SeqCst);
        let (r, s, f) = run_plan(&plan_for(text), setup);
        assert_eq!(r.state, Some(TaskState::Done), "{text}: {r:?}");
        assert_eq!(r.would, [(title.to_owned(), asks, place)], "{text}");
        assert!(
            r.titles.is_empty() && r.grants == 0,
            "{text}: no card, no lock"
        );
        assert_eq!(f.audio.state().volume, 50);
        s.with(|a| assert!(a.clicks.is_empty() && a.keys.is_empty() && a.scrolls.is_empty()));
    }
}

#[test]
fn a_preview_of_what_is_refused_is_still_refused() {
    let setup = Setup::new(App::default());
    setup.stage.preview.store(true, Ordering::SeqCst);
    let (r, _, _) = run_plan(&plan_for("press enter"), setup);
    assert_eq!(r.failed.len(), 1);
    assert!(r.would.is_empty());
}

#[test]
fn turning_preview_on_at_a_card_stops_the_step() {
    // The card is answered "yes", but by then nothing may act.
    let mut setup = Setup::new(App::default());
    setup.on_card = Box::new(|_, s| {
        s.preview.store(true, Ordering::SeqCst);
        CardAnswer::Confirmed
    });
    let (r, s, _) = run_plan(&plan_for("press delete"), setup);
    assert_eq!(r.state, Some(TaskState::Done), "{r:?}");
    assert_eq!(r.would.len(), 1);
    s.with(|a| assert!(a.keys.is_empty()));
}
