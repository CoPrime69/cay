//! Arranging windows: which apps go where, read from the user's words, then done on the screens there are.

use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{Monitor, Placement, Platform, PlatformError, Rect, WindowId, WindowInfo};
use cay_skill_api::args::{ArgProvenance, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use crate::apps::{Catalogue, Found};
use crate::names;

pub const ARRANGE: &str = "window.arrange";
/// More windows than this on one screen are too small to use.
const MOST: usize = 9;
/// How long an app that had to be opened gets to show its window.
const OPENS: Duration = Duration::from_secs(12);
const LOOK_EVERY: Duration = Duration::from_millis(200);

/// A screen, as a person names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Main,
    Laptop,
    /// The one that is not the laptop's own, or not the main one on a desktop PC.
    Other,
}

/// A part of a screen, in sixths so that halves and thirds are both whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

const FULL: Part = part(0, 0, 6, 6);

const fn part(x: i32, y: i32, w: i32, h: i32) -> Part {
    Part { x, y, w, h }
}

/// One app and where it goes. With no part it shares its screen with the others that have none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    /// `None` is the window in front.
    pub app: Option<String>,
    pub part: Option<Part>,
    pub screen: Option<Screen>,
}

const SCREEN_WORDS: &[&str] = &["screen", "display", "monitor"];

/// Words that name no app and no place.
const FILLER: &[&str] = &[
    "the", "my", "a", "an", "of", "on", "in", "to", "at", "onto", "into", "put", "keep", "move",
    "place", "open", "show", "snap", "arrange", "set", "make", "send", "have", "side", "half",
    "please", "window", "windows", "app", "apps", "with", "between", "up", "them", "remains",
    "remain", "stays", "stay", "view", "two", "three", "four", "2", "3", "4", "is", "are",
    "should", "be", "for", "both", "all", "over", "there", "corner", "ko", "pe", "par", "mein",
    "karo", "rakho", "can", "you", "me", "so", "that", "also", "then", "same", "time",
];

/// The words a layout with no sharing starts with.
const VERBS: &[&str] = &[
    "put", "keep", "move", "place", "open", "show", "snap", "arrange", "set", "split", "make",
    "send",
];

/// Words of the commands that choose which screens are on, that are about a browser or a video, or that do
/// something else in the same line.
const OTHER_COMMANDS: &[&str] = &[
    "only",
    "mirror",
    "duplicate",
    "extend",
    "tab",
    "video",
    "bill",
    "go",
    "find",
    "play",
    "search",
    "watch",
    "copy",
    "paste",
    "type",
    "click",
    "tell",
];

#[derive(Debug, PartialEq)]
enum Token {
    Name(String),
    At(Part),
    On(Screen),
    /// "split screen", "side by side": the names around it share.
    Share,
    /// "and" or a comma between names.
    Join,
    /// What follows is about other windows.
    Break,
}

/// The place at the start of `w`, with how many words it takes.
fn place_at(w: &[&str]) -> Option<(Part, usize)> {
    let third = w.get(1) == Some(&"third");
    Some(match w {
        ["top" | "upper", "left", ..] => (part(0, 0, 3, 3), 2),
        ["top" | "upper", "right", ..] => (part(3, 0, 3, 3), 2),
        ["bottom" | "lower", "left", ..] => (part(0, 3, 3, 3), 2),
        ["bottom" | "lower", "right", ..] => (part(3, 3, 3, 3), 2),
        ["left", "two", "thirds", ..] => (part(0, 0, 4, 6), 3),
        ["right", "two", "thirds", ..] => (part(2, 0, 4, 6), 3),
        ["left", ..] if third => (part(0, 0, 2, 6), 2),
        ["right", ..] if third => (part(4, 0, 2, 6), 2),
        ["middle" | "center" | "centre", ..] => (part(2, 0, 2, 6), 1 + usize::from(third)),
        ["left", ..] => (part(0, 0, 3, 6), 1),
        ["right", ..] => (part(3, 0, 3, 6), 1),
        ["top", ..] => (part(0, 0, 6, 3), 1),
        ["bottom", ..] => (part(0, 3, 6, 3), 1),
        ["full", s, ..] if SCREEN_WORDS.contains(s) => (FULL, 2),
        [
            "fullscreen" | "maximised" | "maximized" | "maximise" | "maximize",
            ..,
        ] => (FULL, 1),
        _ => return None,
    })
}

fn screen_at(w: &[&str]) -> Option<(Screen, usize)> {
    let (which, n) = match w {
        ["built", "in", ..] => (Screen::Laptop, 2),
        ["laptop" | "laptop's" | "laptops" | "internal", ..] => (Screen::Laptop, 1),
        ["main" | "primary" | "first", ..] => (Screen::Main, 1),
        [
            "second" | "secondary" | "other" | "external" | "extended" | "bigger" | "big",
            ..,
        ] => (Screen::Other, 1),
        ["monitor", ..] => return Some((Screen::Other, 1)),
        _ => return None,
    };
    if w.get(n).is_some_and(|s| SCREEN_WORDS.contains(s)) {
        Some((which, n + 1))
    } else {
        // "the other" alone is not a screen; "my laptop" is.
        (which == Screen::Laptop).then_some((which, n))
    }
}

/// The next token, if these words make one, and how many of them it takes.
fn token(w: &[&str]) -> (Option<Token>, usize) {
    if let Some((p, n)) = place_at(w) {
        return (Some(Token::At(p)), n);
    }
    if let Some((s, n)) = screen_at(w) {
        return (Some(Token::On(s)), n);
    }
    match w {
        ["split", s, ..] if SCREEN_WORDS.contains(s) => (Some(Token::Share), 2),
        ["side", "by", "side", ..] => (Some(Token::Share), 3),
        ["split" | "grid" | "tile" | "tiled", ..] => (Some(Token::Share), 1),
        ["and" | "," | "aur", v, ..] if VERBS.contains(v) => (Some(Token::Break), 2),
        ["while" | ";", ..] => (Some(Token::Break), 1),
        ["and" | "," | "aur", ..] => (Some(Token::Join), 1),
        ["this" | "current", "window" | "app", ..] => (Some(Token::Name(String::new())), 2),
        ["it", ..] => (Some(Token::Name(String::new())), 1),
        [one, ..] if FILLER.contains(one) || SCREEN_WORDS.contains(one) => (None, 1),
        [one, ..] => (Some(Token::Name((*one).into())), 1),
        [] => (None, 1),
    }
}

fn tokens(text: &str) -> Vec<Token> {
    let spaced = text
        .to_lowercase()
        .replace('’', "'")
        .replace("side-by-side", "side by side")
        .replace(',', " , ")
        .replace(';', " ; ")
        .replace('&', " and ");
    let w: Vec<&str> = spaced
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| matches!(c, '.' | '?' | '!' | '"' | '\'')))
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < w.len() {
        let (found, n) = token(&w[i..]);
        match (found, out.last_mut()) {
            // Words in a row are one name.
            (Some(Token::Name(new)), Some(Token::Name(old)))
                if !new.is_empty() && !old.is_empty() =>
            {
                old.push(' ');
                old.push_str(&new);
            }
            (Some(t), _) => out.push(t),
            (None, _) => {}
        }
        i += n;
    }
    out
}

/// The layout a line asks for; `None` for a line that is about something else.
pub fn parse(text: &str) -> Option<Vec<Spot>> {
    let lower = text.to_lowercase();
    let first = lower.split_whitespace().next()?;
    if lower
        .split_whitespace()
        .any(|w| OTHER_COMMANDS.contains(&w))
    {
        return None;
    }
    let all = tokens(text);
    let shares = all.contains(&Token::Share);
    let placed = all.iter().any(|t| matches!(t, Token::At(_) | Token::On(_)));
    if !shares && !(placed && VERBS.contains(&first)) {
        return None;
    }
    let mut spots: Vec<Spot> = Vec::new();
    for clause in all.split(|t| *t == Token::Break) {
        read_clause(clause, &mut spots)?;
    }
    // "Make it fullscreen" is about what plays in the window; "maximise it" is about the window.
    let unnamed = |s: &Spot| s.app.as_deref().is_none_or(|a| a == "this");
    let fills = |s: &Spot| s.part == Some(FULL) && s.screen.is_none();
    let lone = matches!(&spots[..], [s] if unnamed(s) && fills(s));
    if lone && !lower.contains("window") && !lower.contains("maximi") {
        return None;
    }
    // One window cannot share by itself.
    let alone = shares && spots.len() == 1;
    (!spots.is_empty() && !alone).then_some(spots)
}

/// Adds what one clause says. `None` when it makes no sense as a layout.
fn read_clause(clause: &[Token], spots: &mut Vec<Spot>) -> Option<()> {
    let start = spots.len();
    let mut part_ahead = None;
    let mut screen = None;
    for t in clause {
        match t {
            Token::Name(n) => spots.push(Spot {
                app: (!n.is_empty()).then(|| n.clone()),
                part: part_ahead.take(),
                screen: None,
            }),
            // The place follows its app, or comes before it: "on the left chrome".
            Token::At(p) => match spots[start..].last_mut() {
                Some(last) if last.part.is_none() => last.part = Some(*p),
                Some(_) => return None,
                None => part_ahead = Some(*p),
            },
            Token::On(s) if spots.len() > start => {
                for spot in &mut spots[start..] {
                    spot.screen.get_or_insert(*s);
                }
            }
            Token::On(s) => screen = Some(*s),
            Token::Share | Token::Join | Token::Break => {}
        }
    }
    if let Some(s) = screen {
        // "while the split stays on the main screen" is about the windows named before it.
        let from = if spots.len() > start { start } else { 0 };
        for spot in &mut spots[from..] {
            spot.screen.get_or_insert(s);
        }
    }
    Some(())
}

/// The parts `n` windows share a screen in, in reading order.
fn share(n: usize, tall: bool) -> Vec<Part> {
    let (cols, rows) = match n {
        0 | 1 => (1, 1),
        2 => (2, 1),
        3 => (3, 1),
        4 => (2, 2),
        5 | 6 => (3, 2),
        _ => (3, 3),
    };
    let (cols, rows) = if tall { (rows, cols) } else { (cols, rows) };
    let (w, h) = (6 / cols, 6 / rows);
    (0..n as i32)
        .map(|i| {
            let x = i % cols * w;
            // The last one takes what is left of its row.
            let wide = if i == n as i32 - 1 { 6 - x } else { w };
            part(x, i / cols * h, wide, h)
        })
        .collect()
}

/// The larger part of the screen beside `p`.
fn rest_of(p: Part) -> Part {
    match p {
        Part { w: 6, y: 0, h, .. } => part(0, h, 6, 6 - h),
        Part { w: 6, y, .. } => part(0, 0, 6, y),
        Part { x: 0, w, .. } => part(w, 0, 6 - w, 6),
        Part { x, .. } => part(0, 0, x, 6),
    }
}

fn within(work: Rect, p: Part) -> Rect {
    // Both edges are rounded the same way, so neighbours meet without a gap.
    let x = |n: i32| work.x + work.w * n / 6;
    let y = |n: i32| work.y + work.h * n / 6;
    Rect {
        x: x(p.x),
        y: y(p.y),
        w: x(p.x + p.w) - x(p.x),
        h: y(p.y + p.h) - y(p.y),
    }
}

fn fail(text: impl Into<String>) -> SkillError {
    SkillError::Precondition(UserText(text.into()))
}

/// Which monitor each spot goes to.
fn monitors_for(spots: &[Spot], all: &[Monitor]) -> Result<Vec<usize>, SkillError> {
    let main = all.iter().position(|m| m.primary).unwrap_or(0);
    let laptop = all.iter().position(|m| m.built_in);
    let home = laptop.unwrap_or(main);
    let other = (0..all.len()).find(|i| *i != home);
    let asks_laptop = spots.iter().any(|s| s.screen == Some(Screen::Laptop));
    let find = |s: &Spot| match s.screen {
        Some(Screen::Laptop) => laptop.ok_or_else(|| fail("The laptop's own screen is off.")),
        Some(Screen::Other) => other.ok_or_else(|| fail("I can only see one screen.")),
        // Told apart from the laptop's screen, the main one is the other, even where Windows calls the
        // laptop's the main one.
        _ if asks_laptop && laptop == Some(main) => Ok(other.unwrap_or(main)),
        _ => Ok(main),
    };
    spots.iter().map(find).collect()
}

/// Where each spot goes, in pixels.
fn rects(spots: &[Spot], all: &[Monitor]) -> Result<Vec<Rect>, SkillError> {
    if all.is_empty() {
        return Err(fail("I can't see any screen."));
    }
    let on = monitors_for(spots, all)?;
    let mut out = vec![Rect::default(); spots.len()];
    for (m, monitor) in all.iter().enumerate() {
        let here: Vec<usize> = (0..spots.len()).filter(|i| on[*i] == m).collect();
        let taken: Vec<Part> = here.iter().filter_map(|i| spots[*i].part).collect();
        let free = here.len() - taken.len();
        if free > MOST {
            return Err(fail("That's too many windows for one screen."));
        }
        let work = monitor.work;
        let mut shared = match taken[..] {
            // "a on the left and b": b takes the rest.
            [p] if free == 1 && p != FULL => vec![rest_of(p)],
            _ => share(free, work.h > work.w),
        }
        .into_iter();
        for i in here {
            if let Some(p) = spots[i].part.or_else(|| shared.next()) {
                out[i] = within(work, p);
            }
        }
    }
    Ok(out)
}

/// Puts the windows of the apps the user named where they said, opening an app that has none.
#[derive(Default)]
pub struct Arrange {
    apps: Arc<Catalogue>,
}

impl Arrange {
    pub fn new(apps: Arc<Catalogue>) -> Arrange {
        Arrange { apps }
    }

    fn spots(args: &Args) -> Result<Vec<Spot>, SkillError> {
        let said = |a: &cay_skill_api::args::Arg| matches!(a.prov(), ArgProvenance::Transcript(_));
        if !args.get("how").is_some_and(said) {
            return Err(fail("I only move windows you named."));
        }
        args.text("how")
            .and_then(parse)
            .ok_or_else(|| fail("Which windows should go where?"))
    }

    /// The app's topmost window that can be moved and is not taken yet.
    fn window(
        &self,
        name: &str,
        found: Option<&Found>,
        taken: &[WindowId],
        p: &Platform,
    ) -> Result<Option<WindowId>, SkillError> {
        let mut windows = p.windows.list()?;
        windows.retain(|w| !taken.contains(&w.window));
        let movable = |w: &&WindowInfo| p.windows.placement(w.window).is_ok();
        let its_own = |w: &&WindowInfo| {
            let proc = || p.windows.process(w.window);
            found.is_some_and(|f| proc().is_ok_and(|p| f.runs_as(&p)))
                || (w.program.len() > 2 && names::holds(name, &w.program))
        };
        // Else by what the window says it shows, such as a page in a browser.
        let titled = |w: &&WindowInfo| {
            let title = p.windows.title(w.window).unwrap_or_default();
            names::holds(&title, name)
        };
        let by_app = windows.iter().filter(its_own).find(movable);
        let found = by_app.or_else(|| windows.iter().filter(titled).find(movable));
        Ok(found.map(|w| w.window))
    }

    /// The one app of that name. With several, only a window already open can say which.
    fn app(&self, name: &str, p: &Platform) -> Result<Option<Found>, SkillError> {
        let mut all = self.apps.find_to_open(name, p)?;
        Ok((all.len() == 1).then(|| all.remove(0)))
    }

    /// The window for a spot, opening its app if there is none.
    fn ready(&self, spot: &Spot, taken: &[WindowId], ctx: &Ctx) -> Result<WindowId, SkillError> {
        let p = ctx.platform;
        let Some(name) = &spot.app else {
            return ctx
                .target
                .map(|w| WindowId(w.0))
                .ok_or_else(|| fail("I can't see a window in front."));
        };
        let found = self.app(name, p)?;
        if let Some(w) = self.window(name, found.as_ref(), taken, p)? {
            return Ok(w);
        }
        match &found {
            Some(Found::App(a)) => p.shell.launch_app(a)?,
            Some(Found::Title(t)) => p.launchers.start(t)?,
            None => return Err(fail(format!("I can't find {name}."))),
        }
        let end = ctx.deadline.min(Instant::now() + OPENS);
        while Instant::now() < end {
            if ctx.cancel.is_cancelled() {
                return Err(SkillError::Cancelled);
            }
            if let Some(w) = self.window(name, found.as_ref(), taken, p)? {
                return Ok(w);
            }
            thread::sleep(LOOK_EVERY);
        }
        Err(fail(format!(
            "I opened {name}, but its window hasn't come up."
        )))
    }
}

fn name_of(s: &Spot) -> &str {
    s.app.as_deref().unwrap_or("this window")
}

impl Skill for Arrange {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../window.arrange.toml"))
    }

    /// Refuses a layout that names an unknown app or a screen that is off before anything moves.
    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let spots = Self::spots(args)?;
        rects(&spots, &ctx.platform.windows.monitors()?)?;
        for name in spots.iter().filter_map(|s| s.app.as_deref()) {
            let found = self.app(name, ctx.platform)?;
            if found.is_none() && self.window(name, None, &[], ctx.platform)?.is_none() {
                return Err(fail(format!("I can't find {name}.")));
            }
        }
        Ok(Precheck {
            looked_at: None,
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: Vec::new(),
            sizes: None,
            needs_foreground: false,
        })
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let spots = Self::spots(args)?;
        let names: Vec<&str> = spots.iter().map(name_of).collect();
        let line = |n: &&str| PreviewLine::Kv("Window".into(), (*n).into());
        Ok(Preview {
            title: UserText(format!("Arrange {}", names.join(", "))),
            lines: names.iter().map(line).collect(),
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let spots = Self::spots(args)?;
        let windows = &ctx.platform.windows;
        // Every window first, so a missing one leaves the rest where they were.
        let mut found: Vec<WindowId> = Vec::new();
        for spot in &spots {
            let w = self.ready(spot, &found, ctx)?;
            found.push(w);
        }
        let to = rects(&spots, &windows.monitors()?)?;
        let (mut before, mut stuck) = (Vec::new(), Vec::new());
        for ((w, to), spot) in found.iter().zip(to).zip(&spots) {
            if ctx.cancel.is_cancelled() {
                put_back(&before, ctx);
                return Err(SkillError::Cancelled);
            }
            let moved = windows
                .placement(*w)
                .and_then(|was| windows.place(*w, to).map(|()| was));
            let name = name_of(spot);
            match moved {
                Ok(was) => before.push((w.0, was.0)),
                Err(PlatformError::Denied) => stuck.push(format!("{name} runs as administrator")),
                Err(PlatformError::Busy) => stuck.push(format!("{name} isn't answering")),
                Err(_) => stuck.push(format!("{name} can't be resized")),
            }
        }
        let stuck = stuck.join(", ");
        if before.is_empty() {
            return Err(fail(format!("I couldn't move anything: {stuck}.")));
        }
        Ok(Outcome {
            summary: UserText("Arranged".into()),
            output: None,
            undo: Some(UndoRecord::Windows(before)),
            verify_hint: (!stuck.is_empty()).then(|| format!("I moved the rest, but {stuck}.")),
        })
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(match &out.verify_hint {
            None => Verified::Yes,
            Some(why) => Verified::Unknown(UserText(why.clone())),
        })
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        let UndoRecord::Windows(all) = rec else {
            return Err(fail("There is nothing to undo."));
        };
        // A window closed since then has nowhere to go back to.
        if put_back(all, ctx) == 0 {
            return Err(fail("Those windows are gone."));
        }
        Ok(())
    }
}

/// How many went back.
fn put_back(all: &[(u64, Vec<u8>)], ctx: &Ctx) -> usize {
    let windows = &ctx.platform.windows;
    let back = |(w, was): &&(u64, Vec<u8>)| {
        windows
            .put_back(WindowId(*w), &Placement(was.clone()))
            .is_ok()
    };
    all.iter().rev().filter(back).count()
}

#[cfg(test)]
mod tests;
