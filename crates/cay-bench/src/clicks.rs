//! Where Cay's clicks land: `clicks` serves a page of targets that are easy to miss, picks each from the list
//! a planner gets, and compares what the page says was hit. `--rounds 3` does it three times, and `--still`
//! with a page that does not change by itself. It starts a Chrome of its own on a temporary profile, and takes
//! the pointer only while nobody is using it.
//!
//! `clicks --front` clicks nothing: it says how many controls of the window in front a click would reach, and
//! prints no name of any.

use std::fmt::Write as _;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_core::exec::screen::{Action, Choice, Seen, StepChooser};
use cay_platform::{A11y, Windows};
use cay_platform_windows::{WinA11y, WinWindows, set_dpi_aware, top_windows_of};
use cay_skill_api::ids::{ElemId, ShortId, WindowId};
use cay_skill_api::text::UserText;

use crate::page::{OwnShell, run_goal};
use crate::s28::{Report, find_chrome, number, own_chrome, serve};

const FIXTURE: &str = include_str!("../../../bench/fixtures/targets.html");
/// How long a planner takes to answer, in which the page goes on changing.
const THINKING: Duration = Duration::from_millis(1100);

/// How long the browser may take to put a page's new title on its window.
const TITLE_WAIT: Duration = Duration::from_millis(600);

/// What to click, as the list names it, what has to come right before it, and what the page then says.
const TARGETS: &[(&str, Option<&str>, &str)] = &[
    ("button \"Close bar\"", None, "bar"),
    ("button \"Play\"", Some("Item"), "play"),
    ("tab \"Tab two\"", None, "tab two"),
    ("button \"Play\"", Some("Item"), "play"),
    ("listitem \"Song one\"", None, "song one"),
    ("button \"More about two\"", None, "more two"),
    ("listitem \"Song two\"", None, "song two"),
    ("button \"Play\"", Some("Item"), "play"),
    ("tab \"a control that wraps\"", None, "wrapped"),
    ("checkbox \"Remember this\"", None, "agree"),
    ("button \"Slide out\"", None, "slide"),
    ("\"Large\"", None, "large"),
    ("tab \"Tab three\"", None, "tab three"),
];

struct Picks<'a> {
    windows: &'a WinWindows,
    window: WindowId,
    at: usize,
    /// It was not in the list once already.
    waited: bool,
    /// What the page should say about the click before.
    wants: Option<String>,
    began: Instant,
    out: Vec<(String, bool, String)>,
}

impl Picks<'_> {
    fn settle(&mut self) {
        let Some(want) = self.wants.take() else {
            return;
        };
        let took = self.began.elapsed().as_millis();
        let until = Instant::now() + TITLE_WAIT;
        let (title, hit) = loop {
            let title = self.windows.title(self.window).unwrap_or_default();
            let hit = title.starts_with(&format!("hit {want} "));
            if hit || Instant::now() >= until {
                break (title, hit);
            }
            sleep(Duration::from_millis(25));
        };
        let line = format!("{want}: {title:?} in {took} ms");
        self.out.push((want, hit, line));
    }
}

impl StepChooser for Picks<'_> {
    fn wide(&self) -> bool {
        true
    }

    fn choose(&mut self, seen: &Seen) -> Choice {
        self.settle();
        let Some((name, before, want)) = TARGETS.get(self.at) else {
            return Choice::Done;
        };
        let lines: Vec<&str> = seen.list.lines().collect();
        // The one after an "Item 5" is that row's, for anyone who reads the list from the top.
        let row = |i: usize| {
            let above = lines.get(i.checked_sub(1)?)?;
            above.split("Item ").nth(1)?.split('"').next()
        };
        let found = |i: &usize| {
            lines[*i].contains(name) && before.is_none_or(|_| row(*i).is_some_and(|r| r.len() < 4))
        };
        let of_name: Vec<usize> = (0..lines.len()).filter(found).collect();
        // The third row: rows come in above it meanwhile.
        let found = of_name.get(if before.is_some() { 2 } else { 0 });
        if found.is_none() && !std::mem::replace(&mut self.waited, true) {
            return Choice::Act(Action::Wait);
        }
        self.waited = false;
        self.at += 1;
        let Some(i) = found else {
            self.out.push((
                (*want).into(),
                false,
                format!("{want}: not in the list as it should be"),
            ));
            return Choice::Act(Action::Wait);
        };
        self.wants = Some(match before {
            Some(_) => format!("{want} {}", row(*i).unwrap_or_default()),
            None => (*want).into(),
        });
        sleep(THINKING);
        self.began = Instant::now();
        let id = lines[*i].split(' ').next().and_then(|n| n.parse().ok());
        id.map_or(
            Choice::Ask(UserText("a list with no numbers".into())),
            |n| Choice::Act(Action::Click(ElemId(ShortId(n)))),
        )
    }

    fn missed(&mut self) {
        if let Some(want) = self.wants.take() {
            let line = format!("{want}: Cay did not click it");
            self.out.push((want, false, line));
        }
    }
}

/// Roles a planner is offered to click.
const PRESSED: &[&str] = &[
    "button", "link", "tab", "listitem", "row", "gridcell", "dataitem", "checkbox", "radio",
    "menuitem", "textbox", "combobox", "treeitem",
];

fn front() -> Result<Report, String> {
    let windows = WinWindows::new().map_err(|e| format!("{e:?}"))?;
    let window = windows.foreground().ok_or("no window is in front")?;
    let a11y = WinA11y::new();
    let read = || a11y.tree(window, 32, Duration::from_millis(1500));
    read().map_err(|e| format!("{e:?}"))?;
    sleep(Duration::from_millis(300));
    let began = Instant::now();
    let all = read().map_err(|e| format!("{e:?}"))?;
    let took = began.elapsed().as_millis();
    let mut out = format!("read {} things in {took} ms\n", all.len());
    let (mut hits, mut tried) = (0, 0);
    let began = Instant::now();
    for role in PRESSED {
        let of = all.iter().filter(|e| e.role == *role && e.enabled);
        let free = of.filter(|e| windows.window_at(e.rect.centre()) == Some(window));
        let free: Vec<_> = free.take(40).collect();
        if free.is_empty() {
            continue;
        }
        let reach = |e: &&&_| a11y.reaches(e, e.rect.centre()).unwrap_or(false);
        let hit = free.iter().filter(reach).count();
        let _ = writeln!(out, "  {role}: {hit} of {}", free.len());
        hits += hit;
        tried += free.len();
    }
    let each = began.elapsed().as_millis() / (tried.max(1) as u128);
    let _ = writeln!(
        out,
        "a click at the middle would reach {hits} of {tried}, {each} ms each"
    );
    Ok(Report {
        report: out,
        pass: tried > 0,
    })
}

pub fn run(args: &[String]) -> Result<Report, String> {
    set_dpi_aware();
    if args.iter().any(|a| a == "--front") {
        return front();
    }
    let rounds = number(args, "--rounds", 1)?;
    let still = args.iter().any(|a| a == "--still");
    let port = serve(FIXTURE.to_owned())?;
    let windows = WinWindows::new().map_err(|e| format!("{e:?}"))?;
    let (mut out, mut hits, mut all) = (String::new(), 0, 0);
    for _ in 0..rounds {
        let url = format!(
            "http://127.0.0.1:{port}/{}",
            if still { "?still" } else { "" }
        );
        let chrome = find_chrome(args)?;
        let own = own_chrome(&chrome, &url)?;
        let until = Instant::now() + Duration::from_secs(30);
        let window = loop {
            let up = top_windows_of(own.pid()).into_iter();
            let page = |w: &_| windows.title(*w).is_ok_and(|t| t.starts_with("hit "));
            match up.into_iter().find(page) {
                Some(w) => break w,
                None if Instant::now() >= until => return Err("no page appeared".into()),
                None => sleep(Duration::from_millis(100)),
            }
        };
        let mut picks = Picks {
            windows: &windows,
            window,
            waited: false,
            at: 0,
            wants: None,
            began: Instant::now(),
            out: Vec::new(),
        };
        let shell = OwnShell::new(chrome, own.profile());
        let ran = run_goal("click the targets", window, &windows, shell, &mut picks)?;
        for (_, hit, line) in &picks.out {
            let _ = writeln!(out, "  {} {line}", if *hit { "hit " } else { "MISS" });
            hits += usize::from(*hit);
            all += 1;
        }
        let _ = writeln!(out, "  ended {:?} {:?}\n", ran.state, ran.failed);
    }
    let _ = writeln!(out, "{hits} of {all} clicks landed");
    Ok(Report {
        report: out,
        pass: hits == all && all >= TARGETS.len(),
    })
}
