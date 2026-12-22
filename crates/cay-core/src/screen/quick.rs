//! Small things done at once in the window the command was given in: turn the wheel, the volume or the
//! brightness, press a key, type a few words, click where the pointer is. The rules router alone
//! reaches these; their manifests are kept here, out of `skills/`, because everything in `skills/` is
//! part of what the trained router was taught.

use std::sync::{Arc, OnceLock};

use cay_platform::{Badge, Button, Key, Mods, PlatformError, Point, Rect, WindowInfo};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{ElemId, ShortId, WindowId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::{Manifest, ManifestError, ManifestSet};
use cay_skill_api::plan::Plan;
use cay_skill_api::skill::{
    Ctx, Element, LookedAt, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord,
    Verified,
};
use cay_skill_api::text::UserText;

use super::act::{press, put_text, times_in_box, wait_for_one_more};
use super::browse::Open;
use super::page::{Media, PageWords, PressNamed};
use super::step::element_looked_at;
use super::{Screens, said, target_window};
use cay_skill_api::notes::Entry;

/// The step "again" and "a little more" repeat.
pub const STEP: &str = "system.step";

const MANIFESTS: &[&str] = &[
    include_str!("quick.step.toml"),
    include_str!("quick.app.toml"),
    include_str!("quick.press.toml"),
    include_str!("quick.type.toml"),
    include_str!("quick.click.toml"),
    include_str!("quick.show.toml"),
    include_str!("browser.open.toml"),
    include_str!("page.press.toml"),
    include_str!("page.media.toml"),
    include_str!("page.text.toml"),
];

/// Every manifest of this module, for a coordinator to add to the shipped ones.
pub fn quick_manifests() -> Vec<Manifest> {
    MANIFESTS
        .iter()
        .map(|t| Manifest::from_toml(t).expect("a built-in manifest parses"))
        .collect()
}

fn manifest(i: usize) -> &'static Manifest {
    static ALL: OnceLock<Vec<Manifest>> = OnceLock::new();
    &ALL.get_or_init(quick_manifests)[i]
}

/// The manifest of one of these skills.
pub(super) fn manifest_of(id: &str) -> &'static Manifest {
    (0..MANIFESTS.len())
        .map(manifest)
        .find(|m| &*m.id.0 == id)
        .expect("a built-in skill has its manifest")
}

/// The skills the model router may name: it was never taught this module's or any marked so.
pub fn taught(set: &ManifestSet) -> Result<ManifestSet, ManifestError> {
    let quick = |m: &&Manifest| !(0..MANIFESTS.len()).any(|i| manifest(i).id == m.id);
    ManifestSet::new(
        set.iter()
            .filter(|m| m.taught)
            .filter(quick)
            .cloned()
            .collect(),
    )
}

pub fn quick_skills(screens: &Arc<Screens>) -> Vec<Arc<dyn Skill>> {
    vec![
        Arc::new(Step),
        Arc::new(Press { app: true }),
        Arc::new(Press { app: false }),
        Arc::new(TypeHere),
        Arc::new(ClickHere {
            screens: screens.clone(),
        }),
        Arc::new(Show {
            screens: screens.clone(),
        }),
        Arc::new(Open),
        Arc::new(PressNamed::new(screens)),
        Arc::new(Media::new(screens)),
        Arc::new(PageWords::new(screens)),
    ]
}

pub(super) fn word<'a>(args: &'a Args, name: &str) -> Option<&'a str> {
    match args.get(name).map(Arg::value) {
        Some(ArgValue::Enum(w)) => Some(w),
        _ => None,
    }
}

pub(super) fn ready(locks: Vec<Lock>) -> Precheck {
    Precheck {
        ok: true,
        warnings: Vec::new(),
        needs_foreground: !locks.is_empty(),
        locks,
        sizes: None,
        target: None,
        looked_at: None,
    }
}

pub(super) fn input_in(window: WindowId) -> Vec<Lock> {
    vec![Lock::Window { hwnd: window }, Lock::Input]
}

pub(super) fn shown(title: String, class: ActionClass) -> Preview {
    Preview {
        lines: vec![PreviewLine::Kv("Do".into(), title.clone())],
        title: UserText(title),
        full_text: None,
        target: None,
        class,
    }
}

pub(super) fn finished(ctx: &Ctx, summary: String, hint: Option<String>) -> Outcome {
    if let Some(t) = ctx.turns {
        t.give_back();
    }
    Outcome {
        summary: UserText(summary),
        output: None,
        undo: None,
        verify_hint: hint,
    }
}

/// The target window as the desktop shows it now.
fn listed(ctx: &Ctx, window: WindowId) -> Option<WindowInfo> {
    let all = ctx.platform.windows.list().ok()?;
    all.into_iter().find(|w| w.window == window)
}

pub(super) fn in_browser(ctx: &Ctx, window: WindowId) -> bool {
    listed(ctx, window).is_some_and(|w| BROWSERS.contains(&w.program.as_str()))
}

/// Where the wheel turns or a step lands: under the pointer if it is over the window, so nothing
/// jumps, else the window's middle.
pub fn point_in(ctx: &Ctx, window: WindowId) -> Option<Point> {
    let r = listed(ctx, window)?.rect;
    let over = |p: &Point| holds(&r, *p) && ctx.platform.windows.window_at(*p) == Some(window);
    let middle = Point {
        x: r.x + r.w / 2,
        y: r.y + r.h / 2,
    };
    ctx.platform
        .input
        .pointer()
        .filter(over)
        .or_else(|| Some(middle).filter(over))
}

fn holds(r: &Rect, p: Point) -> bool {
    p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h
}

/// The least a step moves, and what each size of it means (est., by feel on one laptop).
const SCROLL: Sizes = Sizes(2, 6, 16);
const PERCENT: Sizes = Sizes(5, 10, 30);
/// A little, the usual, a lot.
struct Sizes(u32, u32, u32);
/// How much of a window a page is, so a line or two of context stays.
const PAGE: f32 = 0.85;
/// Pixels one notch of the wheel moves in most apps at their usual zoom (est.).
const NOTCH: f32 = 100.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Amount {
    Units(u32),
    Pages(f32),
}

/// How much the arguments ask for. `None`: a volume has no pages.
fn amount(args: &Args) -> Option<Amount> {
    let wheel = matches!(word(args, "what"), Some("scroll" | "page"));
    let Sizes(little, usual, lot) = if wheel { SCROLL } else { PERCENT };
    if let Some(ArgValue::Int(n)) = args.get("amount").map(Arg::value) {
        return u32::try_from(*n).ok().map(Amount::Units);
    }
    match word(args, "size") {
        Some("a little") => Some(Amount::Units(little)),
        Some("a lot") => Some(Amount::Units(lot)),
        Some("half a page") if wheel => Some(Amount::Pages(0.5)),
        Some("a page") if wheel => Some(Amount::Pages(1.0)),
        Some(_) => None,
        None if word(args, "what") == Some("page") => Some(Amount::Pages(1.0)),
        None => Some(Amount::Units(usual)),
    }
}

/// The arguments of half a step, for "a little more".
pub fn half(args: &Args) -> Option<Args> {
    let (name, value) = match amount(args)? {
        Amount::Units(n) => ("amount", ArgValue::Int(i64::from((n / 2).max(1)))),
        Amount::Pages(p) if p > 0.5 => ("size", ArgValue::Enum("half a page".into())),
        Amount::Pages(_) => ("size", ArgValue::Enum("a little".into())),
    };
    let mut out = args.clone();
    out.0.remove("amount");
    out.0.remove("size");
    out.0
        .insert(name.into(), Arg::new(value, ArgProvenance::Manifest)?);
    Some(out)
}

pub fn is_step(plan: &Plan) -> bool {
    matches!(&plan.lines[..], [l] if &*l.skill.0 == STEP)
}

/// Whether the plan is nothing but the app's own undo.
pub fn is_undo(plan: &Plan) -> bool {
    matches!(&plan.lines[..], [l] if &*l.skill.0 == "app.keys" && word(&l.args, "action") == Some("undo"))
}

/// Whether the plan only shows where something is.
pub fn is_show(plan: &Plan) -> bool {
    matches!(&plan.lines[..], [l] if &*l.skill.0 == "screen.show")
}

/// Makes a step half as big.
pub fn halve(plan: &mut Plan) {
    for l in &mut plan.lines {
        if let Some(less) = half(&l.args) {
            l.args = less;
        }
    }
}

/// Turns a step the other way.
pub fn reverse(plan: &mut Plan) {
    for l in &mut plan.lines {
        let way = match word(&l.args, "way") {
            Some("up") => "down",
            _ => "up",
        };
        if let Some(a) = Arg::new(ArgValue::Enum(way.into()), ArgProvenance::Manifest) {
            l.args.0.insert("way".into(), a);
        }
    }
}

/// Turns the wheel, the volume or the brightness one step up or down.
struct Step;

impl Step {
    fn title(args: &Args) -> Result<String, SkillError> {
        let what = word(args, "what").ok_or_else(|| said("Which one?"))?;
        let way = word(args, "way").ok_or_else(|| said("Up or down?"))?;
        Ok(match what {
            "page" | "scroll" => format!("Scroll {way}"),
            other => format!("Turn the {other} {way}"),
        })
    }
}

fn no_sound(e: PlatformError) -> SkillError {
    match e {
        PlatformError::NotFound => said("There's no speaker or headphones to turn up or down."),
        other => other.into(),
    }
}

fn no_panel(e: PlatformError) -> SkillError {
    match e {
        PlatformError::Unsupported => said("I can't change this screen's brightness."),
        other => other.into(),
    }
}

impl Skill for Step {
    fn manifest(&self) -> &Manifest {
        manifest(0)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        Step::title(args)?;
        amount(args).ok_or_else(|| said("How much?"))?;
        match word(args, "what") {
            Some("volume") => {
                ctx.platform.audio.volume().map_err(no_sound)?;
                Ok(ready(Vec::new()))
            }
            Some("brightness") => {
                ctx.platform.display.brightness().map_err(no_panel)?;
                Ok(ready(Vec::new()))
            }
            _ => Ok(ready(input_in(target_window(ctx)?))),
        }
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        Ok(shown(Step::title(args)?, ActionClass::LocalUndoable))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let up = word(args, "way") == Some("up");
        let by = amount(args).ok_or_else(|| said("How much?"))?;
        let moved = |now: u8| {
            let Amount::Units(by) = by else { return now };
            let by = by.min(100) as u8;
            if up {
                now.saturating_add(by).min(100)
            } else {
                now.saturating_sub(by)
            }
        };
        let what = word(args, "what").unwrap_or_default();
        let hint = match what {
            "volume" => {
                let to = moved(ctx.platform.audio.volume().map_err(no_sound)?);
                ctx.platform.audio.set_volume(to).map_err(no_sound)?;
                Some(format!("volume {to}"))
            }
            "brightness" => {
                let to = moved(ctx.platform.display.brightness().map_err(no_panel)?);
                ctx.platform.display.set_brightness(to).map_err(no_panel)?;
                Some(format!("brightness {to}"))
            }
            _ => {
                let window = target_window(ctx)?;
                let at = point_in(ctx, window)
                    .ok_or_else(|| said("Something is over that window, so I didn't scroll."))?;
                let notches = match by {
                    Amount::Units(n) => n as i32,
                    Amount::Pages(p) => {
                        let h = listed(ctx, window).map_or(0, |w| w.rect.h);
                        ((h as f32 * PAGE * p / NOTCH).round() as i32).max(1)
                    }
                };
                let notches = if up { notches } else { -notches };
                press(
                    ctx,
                    &mut || {
                        if ctx.platform.windows.window_at(at) != Some(window) {
                            return Err(PlatformError::Denied);
                        }
                        ctx.platform.input.scroll(ctx.locks, at, notches)
                    },
                    &mut || Ok(()),
                )?;
                None
            }
        };
        Ok(finished(ctx, Step::title(args)?, hint))
    }

    /// A wheel turn has nothing to read back: Windows took it, or `run` said so.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let Some((what, want)) = out.verify_hint.as_deref().and_then(|h| h.split_once(' ')) else {
            return Ok(Verified::Yes);
        };
        let now = if what == "volume" {
            ctx.platform.audio.volume()
        } else {
            ctx.platform.display.brightness()
        }?;
        // Panels and sound cards have steps of their own, coarser than one percent.
        Ok(match want.parse::<u8>() {
            Ok(want) if now.abs_diff(want) <= 5 => Verified::Yes,
            _ => Verified::No(UserText(format!("The {what} didn't change."))),
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

/// Where a key is pressed without asking.
#[derive(Clone, Copy, PartialEq)]
enum When {
    Always,
    /// Means something else in other apps: Ctrl+R replies in mail and runs code in editors.
    InBrowser,
    /// Can remove files or mail, so it waits for a "yes".
    Asks,
    /// Pastes, so it needs a text box, and not a terminal, where a pasted line runs.
    IntoBox,
    /// Space presses whatever has the focus, which may be a button.
    AsClick,
    Never,
}

const NONE: Mods = Mods {
    ctrl: false,
    alt: false,
    shift: false,
    win: false,
};
const CTRL: Mods = Mods { ctrl: true, ..NONE };
const ALT: Mods = Mods { alt: true, ..NONE };
const SHIFT: Mods = Mods {
    shift: true,
    ..NONE
};
const CTRL_SHIFT: Mods = Mods {
    shift: true,
    ..CTRL
};

/// Everything `app.keys` does, by its argument's value.
const APP: &[(&str, Key, Mods, When)] = &[
    ("go back", Key::Left, ALT, When::InBrowser),
    ("go forward", Key::Right, ALT, When::InBrowser),
    ("reload", Key::Char('r'), CTRL, When::InBrowser),
    ("new tab", Key::Char('t'), CTRL, When::InBrowser),
    ("find on page", Key::Char('f'), CTRL, When::InBrowser),
    ("next tab", Key::Tab, CTRL, When::Always),
    ("previous tab", Key::Tab, CTRL_SHIFT, When::Always),
    ("zoom in", Key::Char('='), CTRL, When::Always),
    ("zoom out", Key::Char('-'), CTRL, When::Always),
    ("undo", Key::Char('z'), CTRL, When::Always),
    ("paste", Key::Char('v'), CTRL, When::IntoBox),
];

/// Everything `keys.press` does.
const KEYS: &[(&str, Key, Mods, When)] = &[
    ("enter", Key::Enter, NONE, When::Never),
    ("ctrl enter", Key::Enter, CTRL, When::Never),
    ("space", Key::Space, NONE, When::AsClick),
    ("escape", Key::Escape, NONE, When::Always),
    ("tab", Key::Tab, NONE, When::Always),
    ("shift tab", Key::Tab, SHIFT, When::Always),
    ("up", Key::Up, NONE, When::Always),
    ("down", Key::Down, NONE, When::Always),
    ("left", Key::Left, NONE, When::Always),
    ("right", Key::Right, NONE, When::Always),
    ("home", Key::Home, NONE, When::Always),
    ("end", Key::End, NONE, When::Always),
    ("page up", Key::PageUp, NONE, When::Always),
    ("page down", Key::PageDown, NONE, When::Always),
    ("backspace", Key::Backspace, NONE, When::Always),
    ("delete", Key::Delete, NONE, When::Asks),
    ("f5", Key::F(5), NONE, When::Always),
    ("f11", Key::F(11), NONE, When::Always),
    ("alt left", Key::Left, ALT, When::Always),
    ("alt right", Key::Right, ALT, When::Always),
    ("ctrl tab", Key::Tab, CTRL, When::Always),
    ("ctrl shift tab", Key::Tab, CTRL_SHIFT, When::Always),
    ("ctrl a", Key::Char('a'), CTRL, When::Always),
    ("ctrl c", Key::Char('c'), CTRL, When::Always),
    ("ctrl f", Key::Char('f'), CTRL, When::Always),
    ("ctrl l", Key::Char('l'), CTRL, When::Always),
    ("ctrl n", Key::Char('n'), CTRL, When::Always),
    ("ctrl s", Key::Char('s'), CTRL, When::Always),
    ("ctrl t", Key::Char('t'), CTRL, When::Always),
    ("ctrl y", Key::Char('y'), CTRL, When::Always),
    ("ctrl z", Key::Char('z'), CTRL, When::Always),
    ("ctrl shift t", Key::Char('t'), CTRL_SHIFT, When::Always),
    ("ctrl x", Key::Char('x'), CTRL, When::Always),
    ("ctrl w", Key::Char('w'), CTRL, When::Always),
    ("alt f4", Key::F(4), ALT, When::Always),
];

/// The browsers' program files, lower case and without `.exe`.
pub const BROWSERS: &[&str] = &[
    "chrome",
    "msedge",
    "firefox",
    "brave",
    "opera",
    "vivaldi",
    "arc",
    "zen",
    "chromium",
    "librewolf",
    "waterfox",
    "duckduckgo",
    "floorp",
    "thorium",
    "comet",
    "dia",
];

/// Presses one key or chord from a closed list.
struct Press {
    /// The app shortcuts people name by what they do, rather than by their keys.
    app: bool,
}

impl Press {
    fn chord(&self, args: &Args) -> Result<&'static (&'static str, Key, Mods, When), SkillError> {
        let (table, arg) = if self.app {
            (APP, "action")
        } else {
            (KEYS, "key")
        };
        let name = word(args, arg).unwrap_or_default();
        table
            .iter()
            .find(|(n, ..)| *n == name)
            .ok_or_else(|| said("I don't know that key."))
    }

    fn title(name: &str, app: bool) -> String {
        if app {
            let mut c = name.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        } else {
            format!("Press {name}")
        }
    }
}

impl Skill for Press {
    fn manifest(&self) -> &Manifest {
        manifest(if self.app { 1 } else { 2 })
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let &(_, _, _, when) = self.chord(args)?;
        let window = target_window(ctx)?;
        let mut pre = ready(input_in(window));
        match when {
            When::Never => {
                return Err(said(
                    "Enter can send or submit something, so press that one yourself.",
                ));
            }
            When::InBrowser if !in_browser(ctx, window) => {
                return Err(said("That works in a browser window. Click on one first."));
            }
            When::IntoBox => {
                let on = cursor_box(ctx)?;
                let terminal = listed(ctx, window).is_none_or(|w| w.terminal);
                if terminal || on.name.to_lowercase().contains("terminal") {
                    return Err(said(
                        "Pasting into a terminal can run things, so do that yourself.",
                    ));
                }
            }
            When::AsClick => {
                let on = ctx.platform.a11y.focused().map_err(|_| {
                    said("I can't see what space would press, so press it yourself.")
                })?;
                // In a text box space is a letter, and on a page it scrolls.
                if !matches!(on.role.as_str(), "textbox" | "document") {
                    pre.looked_at = Some(LookedAt {
                        element: Element {
                            id: ElemId(ShortId(0)),
                            role: on.role,
                            name: on.name,
                        },
                        form: None,
                    });
                }
            }
            _ => {}
        }
        Ok(pre)
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let &(name, _, _, when) = self.chord(args)?;
        let class = if when == When::Asks {
            ActionClass::Unknown
        } else {
            ActionClass::LocalUndoable
        };
        Ok(shown(Press::title(name, self.app), class))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let &(name, key, mods, _) = self.chord(args)?;
        press(
            ctx,
            &mut || ctx.platform.input.key(ctx.locks, key, mods),
            &mut || Ok(()),
        )?;
        Ok(finished(ctx, Press::title(name, self.app), None))
    }

    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(Verified::Yes)
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

/// Types the user's own words where the cursor is. It never presses Enter.
struct TypeHere;

fn cursor_box(ctx: &Ctx) -> Result<cay_platform::Element, SkillError> {
    let on = ctx
        .platform
        .a11y
        .focused()
        .map_err(|_| said("Click in a text box first, then say what to type."))?;
    if on.password {
        return Err(said("That's a password box, so type in it yourself."));
    }
    if !on.enabled
        || !matches!(
            on.role.as_str(),
            "textbox" | "searchbox" | "combobox" | "document"
        )
    {
        return Err(said("Click in a text box first, then say what to type."));
    }
    Ok(on)
}

/// The hint that the text was read back from the box.
const SEEN: &str = "seen";

impl Skill for TypeHere {
    fn manifest(&self) -> &Manifest {
        manifest(3)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        if args.text("literal").is_none_or(|t| t.trim().is_empty()) {
            return Err(said("What should I type?"));
        }
        let window = target_window(ctx)?;
        cursor_box(ctx)?;
        Ok(ready(input_in(window)))
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let text = args.text("literal").unwrap_or_default();
        let mut p = shown("Type this".into(), ActionClass::LocalUndoable);
        p.lines = vec![PreviewLine::Kv("Text".into(), text.into())];
        Ok(p)
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let text = args.text("literal").unwrap_or_default();
        let on = cursor_box(ctx)?;
        let before = times_in_box(ctx, &on, text);
        // Pasted, however short: some apps, Windows 11's Notepad among them, mix up typed characters.
        put_text(ctx, &on, text, Entry::Paste, &mut || Ok(()))?;
        let seen = wait_for_one_more(ctx, &on, text, before);
        Ok(finished(ctx, "Typed".into(), seen.then(|| SEEN.to_owned())))
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(if out.verify_hint.as_deref() == Some(SEEN) {
            Verified::Yes
        } else {
            Verified::Unknown(UserText(
                "I put the text in but can't see it there, so check it.".into(),
            ))
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, _: &Args, ctx: &Ctx) -> Option<Rect> {
        cursor_box(ctx).ok().map(|e| e.rect)
    }
}

/// Clicks where the pointer is. What is there decides, as for any click, whether it asks first.
struct ClickHere {
    screens: Arc<Screens>,
}

const NOT_OVER: &str = "Point at what to click in the window you were using, then say it again.";

impl Skill for ClickHere {
    fn manifest(&self) -> &Manifest {
        manifest(4)
    }

    fn check(&self, _: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let window = target_window(ctx)?;
        let at = ctx
            .platform
            .input
            .pointer()
            .filter(|p| ctx.platform.windows.window_at(*p) == Some(window))
            .ok_or_else(|| said(NOT_OVER))?;
        let read = self.screens.read_uia(ctx, window)?;
        let area = |r: &Rect| i64::from(r.w) * i64::from(r.h);
        let under = read
            .list
            .iter()
            .filter(|e| e.rect.as_ref().is_some_and(|r| holds(r, at)))
            .min_by_key(|e| e.rect.as_ref().map_or(i64::MAX, area));
        let mut pre = ready(input_in(window));
        pre.looked_at = under.map(|e| element_looked_at(ctx, e, &read));
        let at_rect = under.and_then(|e| e.rect);
        self.screens.with(ctx.task, |s| {
            s.point = Some(at);
            s.under = at_rect;
        });
        Ok(pre)
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let how = word(args, "how").unwrap_or("click");
        // `Navigate` adds nothing: the classifier's answer for the element stands.
        Ok(shown(Press::title(how, true), ActionClass::Navigate))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let window = target_window(ctx)?;
        let at = self
            .screens
            .with(ctx.task, |s| s.point)
            .ok_or_else(|| said(NOT_OVER))?;
        let how = word(args, "how").unwrap_or_default();
        let (button, times) = match how {
            _ if how.starts_with("right") => (Button::Right, 1),
            _ if how.starts_with("double") => (Button::Left, 2),
            _ => (Button::Left, 1),
        };
        press(
            ctx,
            &mut || {
                for n in 0..times {
                    if ctx.platform.windows.window_at(at) != Some(window) {
                        return Err(PlatformError::Denied);
                    }
                    match ctx.platform.input.click(ctx.locks, at, button) {
                        // The first click went out, so this must not go round again.
                        Err(PlatformError::Busy) if n > 0 => break,
                        other => other?,
                    }
                }
                Ok(())
            },
            &mut || Ok(()),
        )?;
        self.screens.end(ctx);
        Ok(finished(ctx, "Clicked".into(), None))
    }

    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(Verified::Yes)
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, _: &Args, ctx: &Ctx) -> Option<Rect> {
        self.screens.with(ctx.task, |s| s.under)
    }
}

/// Shows where something is and leaves the clicking to the user.
struct Show {
    screens: Arc<Screens>,
}

impl Show {
    /// The one thing on screen with that name: an exact match over a partial one.
    fn find(&self, args: &Args, ctx: &Ctx) -> Result<Rect, SkillError> {
        let want = args.text("thing").unwrap_or_default().trim().to_lowercase();
        if want.is_empty() {
            return Err(said("What should I look for?"));
        }
        let read = self.screens.read_uia(ctx, target_window(ctx)?)?;
        let named = |same: &dyn Fn(&str) -> bool| -> Vec<Rect> {
            read.list
                .iter()
                .filter(|e| same(&e.name.as_str().to_lowercase()))
                .filter_map(|e| e.rect.filter(|r| r.w > 0 && r.h > 0))
                .collect()
        };
        let mut hits = named(&|n| n.trim() == want);
        if hits.is_empty() {
            hits = named(&|n| n.contains(&want));
        }
        match hits[..] {
            [one] => Ok(one),
            [] => Err(said("I can't see that in this window.")),
            [..] => Err(said(
                "I can see more than one of those. Say more of its name.",
            )),
        }
    }
}

impl Skill for Show {
    fn manifest(&self) -> &Manifest {
        manifest(5)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let at = self.find(args, ctx)?;
        self.screens.with(ctx.task, |s| s.under = Some(at));
        Ok(ready(Vec::new()))
    }

    fn preview(&self, _: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        Ok(shown("Show where it is".into(), ActionClass::Navigate))
    }

    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let at = self.screens.with(ctx.task, |s| s.under);
        let rect = at.ok_or_else(|| said("I can't see that in this window."))?;
        ctx.platform.overlay.badges(&[Badge {
            label: String::new(),
            rect,
        }])?;
        self.screens.end(ctx);
        Ok(finished(ctx, "There".into(), None))
    }

    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(Verified::Yes)
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, _: &Args, ctx: &Ctx) -> Option<Rect> {
        self.screens.with(ctx.task, |s| s.under)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(what: &str, extra: &[(&str, ArgValue)]) -> Args {
        let all = [
            ("what", ArgValue::Enum(what.into())),
            ("way", ArgValue::Enum("down".into())),
        ];
        Args(
            all.iter()
                .chain(extra)
                .map(|(n, v)| {
                    let arg = Arg::new(v.clone(), ArgProvenance::Manifest).unwrap();
                    ((*n).into(), arg)
                })
                .collect(),
        )
    }

    fn size(s: &str) -> ArgValue {
        ArgValue::Enum(s.into())
    }

    #[test]
    fn half_a_step_is_half_of_what_was_asked() {
        for (args, want) in [
            (step("scroll", &[]), Amount::Units(3)),
            (step("volume", &[]), Amount::Units(5)),
            (
                step("volume", &[("amount", ArgValue::Int(1))]),
                Amount::Units(1),
            ),
            (step("page", &[]), Amount::Pages(0.5)),
            (
                step("scroll", &[("size", size("a page"))]),
                Amount::Pages(0.5),
            ),
            (
                step("scroll", &[("size", size("half a page"))]),
                Amount::Units(2),
            ),
        ] {
            assert_eq!(amount(&half(&args).unwrap()), Some(want));
        }
    }

    #[test]
    fn a_volume_has_no_pages() {
        assert_eq!(amount(&step("volume", &[("size", size("a page"))])), None);
    }

    #[test]
    fn every_value_a_manifest_lists_is_a_known_key_and_the_other_way_round() {
        for (i, arg, table) in [(1, "action", APP), (2, "key", KEYS)] {
            let listed = manifest(i).arg(arg).unwrap().values.clone().unwrap();
            let known: Vec<String> = table.iter().map(|k| k.0.to_owned()).collect();
            assert_eq!(listed, known);
        }
    }

    #[test]
    fn a_key_that_closes_runs_and_one_that_deletes_asks() {
        let when = |name| KEYS.iter().find(|k| k.0 == name).unwrap().3;
        for name in ["ctrl w", "alt f4", "ctrl x"] {
            assert!(when(name) == When::Always, "{name}");
        }
        assert!(when("delete") == When::Asks);
    }
}
