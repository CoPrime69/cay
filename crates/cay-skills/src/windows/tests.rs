use cay_platform::{AppInstance, InstalledApp, ProcInfo};
use cay_skill_api::args::ArgValue;
use cay_skill_api::text::{Transcript, Word};

use super::*;
use crate::test_support::{World, args};

const L: Part = part(0, 0, 3, 6);
const R: Part = part(3, 0, 3, 6);
const WIDE: Rect = Rect {
    x: 0,
    y: 0,
    w: 1920,
    h: 1040,
};
const SIDE: Rect = Rect {
    x: 1920,
    y: 0,
    w: 1201,
    h: 700,
};
const BEFORE: Rect = Rect {
    x: 5,
    y: 5,
    w: 300,
    h: 200,
};

type Want<'a> = (&'a str, Option<Part>, Option<Screen>);

fn spots(all: &[Want]) -> Option<Vec<Spot>> {
    let spot = |(app, part, screen): &Want| Spot {
        app: (*app != "this").then(|| (*app).into()),
        part: *part,
        screen: *screen,
    };
    Some(all.iter().map(spot).collect())
}

#[test]
fn layouts_are_read_from_plain_words() {
    use Screen::*;
    let cases: &[(&str, &[Want])] = &[
        (
            "Split screen between chrome and notion and keep file explorer my laptop's screen while the split view of the 2 app remains on primary display",
            &[
                ("chrome", None, Some(Main)),
                ("notion", None, Some(Main)),
                ("file explorer", None, Some(Laptop)),
            ],
        ),
        (
            "Notepad and Paint side by side",
            &[("notepad", None, None), ("paint", None, None)],
        ),
        (
            "put spotify on the left and vs code on the right",
            &[("spotify", Some(L), None), ("vs code", Some(R), None)],
        ),
        (
            "open word on the left half and excel on the right half of the second screen",
            &[
                ("word", Some(L), Some(Other)),
                ("excel", Some(R), Some(Other)),
            ],
        ),
        (
            "move this window to the other monitor",
            &[("this", None, Some(Other))],
        ),
        ("put it on the left", &[("this", Some(L), None)]),
        ("make it maximised", &[("this", Some(FULL), None)]),
        (
            "make this window full screen",
            &[("this", Some(FULL), None)],
        ),
        (
            "put slack in the top right corner",
            &[("slack", Some(part(3, 0, 3, 3)), None)],
        ),
        (
            "snap teams to the left two thirds",
            &[("teams", Some(part(0, 0, 4, 6)), None)],
        ),
        (
            "arrange word, excel, paint and notepad in a grid",
            &[
                ("word", None, None),
                ("excel", None, None),
                ("paint", None, None),
                ("notepad", None, None),
            ],
        ),
        (
            "open spotify on the second screen",
            &[("spotify", None, Some(Other))],
        ),
        (
            "put chrome full screen on the main display, put discord on the laptop",
            &[
                ("chrome", Some(FULL), Some(Main)),
                ("discord", None, Some(Laptop)),
            ],
        ),
    ];
    for (text, want) in cases {
        assert_eq!(parse(text), spots(want), "{text}");
    }
}

#[test]
fn other_commands_are_left_alone() {
    for text in [
        "second screen only",
        "open chrome",
        "extend the display",
        "mirror my screen",
        "open chrome and spotify",
        "turn right",
        "what is on my screen",
        "open the second tab",
        "split the bill with Anna",
        "split screen",
        "make it fullscreen",
        "open chrome, go to the news site, find today's match and play it fullscreen",
        "make this full screen",
        "",
    ] {
        assert_eq!(parse(text), None, "{text}");
    }
}

fn screens(laptop_is_main: bool) -> Vec<Monitor> {
    vec![
        Monitor {
            work: WIDE,
            primary: !laptop_is_main,
            built_in: false,
        },
        Monitor {
            work: SIDE,
            primary: laptop_is_main,
            built_in: true,
        },
    ]
}

#[test]
fn windows_that_share_never_overlap_or_leave_the_screen() {
    for tall in [false, true] {
        for n in 1..=MOST {
            let parts = share(n, tall);
            assert_eq!(parts.len(), n);
            let mut cells = [[0; 6]; 6];
            for p in parts {
                for row in &mut cells[p.y as usize..(p.y + p.h) as usize] {
                    for cell in &mut row[p.x as usize..(p.x + p.w) as usize] {
                        *cell += 1;
                    }
                }
            }
            assert!(cells.iter().flatten().all(|c| *c <= 1), "{n} {tall}");
            if n <= 4 {
                assert!(cells.iter().flatten().all(|c| *c == 1), "{n} {tall}");
            }
        }
    }
    let [a, b, c] = share(3, false)[..] else {
        panic!()
    };
    let (a, b, c) = (within(SIDE, a), within(SIDE, b), within(SIDE, c));
    assert_eq!((a.x + a.w, b.x + b.w), (b.x, c.x));
    assert_eq!(c.x + c.w, SIDE.x + SIDE.w);
}

#[test]
fn the_main_screen_is_the_other_one_when_the_laptop_is_asked_for_too() {
    let s = parse("chrome and paint side by side on the main screen and keep notepad on my laptop")
        .unwrap();
    for laptop_is_main in [false, true] {
        let on = monitors_for(&s, &screens(laptop_is_main)).unwrap();
        assert_eq!(on, [0, 0, 1]);
    }
    let one = &screens(true)[1..];
    assert_eq!(monitors_for(&s, one).unwrap(), [0, 0, 0]);
    let far = parse("move this window to the second screen").unwrap();
    assert!(monitors_for(&far, one).is_err());
}

#[test]
fn an_app_with_no_place_takes_the_rest_of_the_screen() {
    let s = parse("put chrome on the left third and keep notepad").unwrap();
    let r = rects(&s, &screens(false)).unwrap();
    assert_eq!((r[0].w, r[1].x, r[1].w), (640, 640, 1280));
}

fn said(text: &str) -> Args {
    let word = |w: &str| Word {
        w: w.into(),
        t0: None,
        t1: None,
    };
    let t = Transcript {
        words: text.split_whitespace().map(word).collect(),
        script_share: 1.0,
        utt_id: 0,
    };
    let span = t.span(1, t.words.len() as u16).unwrap();
    args(vec![(
        "how",
        ArgValue::Text(text.into()),
        ArgProvenance::Transcript(span),
    )])
}

/// Chrome and Notepad are open; Paint is installed and closed.
fn world() -> World {
    let w = World::new();
    w.fakes.shell.state().apps = ["Google Chrome", "Notepad", "Paint"]
        .map(|n| InstalledApp {
            name: n.into(),
            id: n.into(),
            exe: None,
        })
        .to_vec();
    let mut s = w.fakes.windows.state();
    s.monitors = screens(false);
    for (pid, program) in [(1, "chrome"), (2, "notepad")] {
        let window = WindowId(pid.into());
        s.list.push(WindowInfo {
            window,
            app: AppInstance { pid, started: 1 },
            program: program.into(),
            rect: BEFORE,
            on_screen: true,
            terminal: false,
        });
        let exe = format!("C:/{program}.exe").into();
        s.processes.insert(window, ProcInfo { pid, exe });
    }
    drop(s);
    w
}

fn rect_of(w: &World, id: u64) -> Rect {
    let s = w.fakes.windows.state();
    let info = s.list.iter().find(|i| i.window == WindowId(id));
    info.unwrap().rect
}

#[test]
fn windows_go_where_they_were_sent_and_undo_puts_them_back() {
    let w = world();
    let s = Arrange::default();
    let a = said("put chrome on the left and notepad on the right");
    s.check(&a, &w.ctx()).unwrap();
    let out = s.run(&a, &w.ctx()).unwrap();
    assert_eq!(rect_of(&w, 1), Rect { w: 960, ..WIDE });
    assert_eq!(
        rect_of(&w, 2),
        Rect {
            x: 960,
            w: 960,
            ..WIDE
        }
    );
    s.undo(&out.undo.unwrap(), &w.ctx()).unwrap();
    assert_eq!((rect_of(&w, 1), rect_of(&w, 2)), (BEFORE, BEFORE));
}

#[test]
fn an_unknown_app_moves_nothing() {
    let w = world();
    let e = Arrange::default().check(&said("notepad and frobnicator side by side"), &w.ctx());
    assert!(matches!(e, Err(SkillError::Precondition(u)) if u.0.contains("frobnicator")));
    assert!(w.fakes.windows.log.calls().is_empty());
}

#[test]
fn a_closed_app_is_opened_and_one_that_never_shows_moves_nothing() {
    let w = world();
    let mut ctx = w.ctx();
    ctx.deadline = Instant::now() + Duration::from_millis(50);
    let e = Arrange::default().run(&said("notepad and paint side by side"), &ctx);
    assert!(matches!(e, Err(SkillError::Precondition(u)) if u.0.contains("hasn't come up")));
    assert_eq!(w.fakes.shell.log.calls().len(), 1);
    assert_eq!(rect_of(&w, 2), BEFORE);
}

#[test]
fn a_window_that_refuses_is_named_and_the_rest_still_move() {
    let w = world();
    let log = &w.fakes.windows.log;
    log.fail_next("place", PlatformError::Denied);
    let s = Arrange::default();
    let a = said("chrome and notepad side by side");
    let out = s.run(&a, &w.ctx()).unwrap();
    let v = s.verify(&out, &w.ctx()).unwrap();
    assert!(matches!(v, Verified::Unknown(u) if u.0.contains("chrome runs as admin")));
    assert_eq!(rect_of(&w, 2).x, 960);
}

#[test]
fn a_layout_that_is_not_the_users_own_words_is_refused() {
    let mut a = said("chrome and notepad side by side");
    let text = ArgValue::Text("chrome and notepad side by side".into());
    let page = cay_skill_api::args::Arg::new(text, ArgProvenance::Page).unwrap();
    a.0.insert("how".into(), page);
    assert!(Arrange::default().check(&a, &world().ctx()).is_err());
}
