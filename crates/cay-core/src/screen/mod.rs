//! Working any app through its screen: read it (the page's DOM when there is one, then the
//! accessibility tree, with vision behind [`VisionSeam`]), act on one element, read it back
//! (docs/architecture.md, "Screen path"). `step` is one step toward a goal and `send` one message;
//! `exec::screen` runs the steps. Nothing here knows any app, and app notes are optional data.

mod act;
mod browse;
mod deny;
mod page;
#[cfg(test)]
mod page_tests;
mod profiles;
pub mod quick;
#[cfg(test)]
mod quick_tests;
mod send;
mod step;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Element, Integrity, PlatformError};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{TaskId, WindowId};
use cay_skill_api::notes::AppNote;
use cay_skill_api::skill::{Ctx, ReadReq, SkillError};
use cay_skill_api::text::UserText;

use crate::perception::{
    ChatRead, ListElem, MAX_ELEMS, MAX_TOKENS, PageText, ScreenRead, content_rect, name_rank,
};

pub use send::{ScreenSend, send_manifest};
pub use step::{SCREEN_LIST, ScreenStep};

/// How deep a read goes. A page's controls sit about ten levels down, and pages add their own.
const READ_DEPTH: u8 = 32;
/// What one read may take. The walk stops here and keeps what it has, nearest the window first.
const READ_BUDGET: Duration = Duration::from_millis(400);
/// The same for a planner, whose answer takes seconds: a long page on a busy PC needs more. (est.)
const WIDE_BUDGET: Duration = Duration::from_millis(1500);
/// How long Chromium needs to turn its tree on after the first query (measured about 100 ms).
const WAKE_WAIT: Duration = Duration::from_millis(150);
/// How long a browser's page may take to appear in its tree after the first query. Four public pages
/// took 0.5 to 0.9 s on a laptop.
const PAGE_WAIT: Duration = Duration::from_millis(1500);
/// How long a page that has come up may go on filling in before a planner is asked about it. (est.)
const FILL_WAIT: Duration = Duration::from_millis(1500);
/// How long it must not have grown for: longer while it shows next to nothing, as a page does that builds
/// itself with a script. (est.)
const FILLED: Duration = Duration::from_millis(150);
const FILLED_THIN: Duration = Duration::from_millis(700);
/// Fewer things than this, text too, is next to nothing. (est.)
pub(crate) const THIN: usize = 12;
/// Between two looks at a page that is on its way.
const LOOK_AGAIN: Duration = Duration::from_millis(50);
/// How long after a link the page it leads to may take to begin. (est.)
const LEAVE_WAIT: Duration = Duration::from_millis(600);
/// The same after a search, which some sites answer in the page itself, seconds later. (est.)
const SEARCH_WAIT: Duration = Duration::from_millis(2500);
/// Tasks whose reads are kept, the newest last. A task that failed before its end stays until pushed out.
const SESSIONS: usize = 8;

/// Level 5 of the ladder, for a window with nothing to read. Nothing fills it until the vision path lands.
pub trait VisionSeam: Send + Sync {
    fn read(&self, ctx: &Ctx) -> Option<ScreenRead>;
}

/// What the screen skills share, and what one task last saw.
pub struct Screens {
    notes: Vec<AppNote>,
    vision: Option<Box<dyn VisionSeam>>,
    sessions: Mutex<Vec<(TaskId, Session)>>,
    boxes: Mutex<BoxNames>,
}

/// What a step that names a control is after. A read puts what fits first, so a long page's cut list
/// still holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Want {
    phrases: Vec<String>,
    /// A search box, whatever its name.
    search: bool,
}

impl Want {
    fn named(phrases: impl IntoIterator<Item = String>) -> Want {
        Want {
            phrases: phrases.into_iter().collect(),
            search: false,
        }
    }

    fn search() -> Want {
        Want {
            search: true,
            ..Want::default()
        }
    }

    fn rank(&self, e: &ListElem) -> usize {
        if self.search && e.hints.search {
            return 0;
        }
        name_rank(e.name.as_str(), &self.phrases).unwrap_or(usize::MAX)
    }
}

#[derive(Default)]
struct Session {
    want: Option<Want>,
    /// The latest read.
    current: Option<ScreenRead>,
    /// `current` has not been used yet, so the next look may take it instead of reading again.
    fresh: bool,
    /// The first read of a window has run, and woken its tree if it had one to wake.
    woken: bool,
    /// Reads list more, for a planner.
    wide: bool,
    /// A page is on its way, so the first read that finds it waits until it has filled in.
    filling: bool,
    /// The last step put words in a search box.
    searching: bool,
    /// The element the step acts on, as it was when it was picked.
    chosen: Option<ListElem>,
    /// What the step's latest look found.
    target: Option<step::Target>,
    /// The chat a send's latest look found.
    chat: Option<ChatRead>,
    /// What the task has sent, and where: the app, the chat's name and the text's words.
    sent: Vec<(String, String, String)>,
    /// How many times the text showed in the chat before the send.
    shown_before: usize,
    /// Whether the last step's read-back saw a change.
    changed: bool,
    /// Where the pointer was at the latest look, which is where the click goes.
    point: Option<cay_platform::Point>,
    /// The box of what is under it.
    under: Option<cay_platform::Rect>,
}

impl Screens {
    pub fn new(notes: Vec<AppNote>, vision: Option<Box<dyn VisionSeam>>) -> Arc<Screens> {
        Arc::new(Screens {
            notes,
            vision,
            sessions: Mutex::default(),
            boxes: Mutex::default(),
        })
    }

    fn with<T>(&self, task: TaskId, f: impl FnOnce(&mut Session) -> T) -> T {
        let mut all = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.iter().any(|(t, _)| *t == task) {
            if all.len() >= SESSIONS {
                all.remove(0);
            }
            all.push((task, Session::default()));
        }
        let at = all.iter().position(|(t, _)| *t == task);
        let session = at.and_then(|i| all.get_mut(i));
        match session {
            Some((_, s)) => f(s),
            None => f(&mut Session::default()),
        }
    }

    /// One read down the ladder.
    pub fn read(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        let window = target_window(ctx)?;
        if let Some(r) = read_dom(ctx, window) {
            return Ok(r);
        }
        let r = self.read_uia(ctx, window)?;
        if r.list.is_empty()
            && let Some(seen) = self.vision.as_ref().and_then(|v| v.read(ctx))
        {
            return Ok(seen);
        }
        Ok(r)
    }

    /// The accessibility tree of the window, which must not run above Cay. Chromium has no tree until
    /// it is first queried, so a first read that finds no document looks once more.
    pub fn read_uia(&self, ctx: &Ctx, window: WindowId) -> Result<ScreenRead, SkillError> {
        let p = ctx.platform;
        match p.a11y.integrity(window) {
            Ok(i) if i > Integrity::Medium => {
                return Err(said("That window runs as admin; I can't control it."));
            }
            Ok(_) => {}
            Err(PlatformError::NotFound) => return Err(said("That window has gone.")),
            Err(_) => {
                return Err(said(
                    "I can't tell if I may control that window, so I won't.",
                ));
            }
        }
        let wide = self.with(ctx.task, |s| s.wide);
        let budget = if wide { WIDE_BUDGET } else { READ_BUDGET };
        let tree = || {
            p.a11y
                .tree(window, READ_DEPTH, budget)
                .map_err(|e| match e {
                    PlatformError::Busy => said("That app isn't answering."),
                    PlatformError::NotFound => said("That window has gone."),
                    other => SkillError::Platform(other),
                })
        };
        let mut raw = tree()?;
        let woken = self.with(ctx.task, |s| std::mem::replace(&mut s.woken, true));
        let page_up = |raw: &[cay_platform::Element]| content_rect(raw).is_some();
        // A step may have just opened a page, so a planner's read waits for one every time.
        if (!woken || wide) && !page_up(&raw) {
            let until = Instant::now() + PAGE_WAIT;
            let browser = quick::in_browser(ctx, window);
            loop {
                sleep(WAKE_WAIT);
                raw = tree()?;
                if page_up(&raw) || !browser || Instant::now() >= until || ctx.cancel.is_cancelled()
                {
                    break;
                }
            }
            // Still loading: what is left is the browser's own tabs and buttons, which no goal is about.
            if wide && browser && !page_up(&raw) {
                raw.clear();
            }
        }
        // With no page up yet, the next read is the one that has to wait.
        let filling = page_up(&raw) && self.with(ctx.task, |s| std::mem::take(&mut s.filling));
        if filling && wide && quick::in_browser(ctx, window) {
            let (until, mut grew) = (Instant::now() + FILL_WAIT, Instant::now());
            loop {
                let quiet = if on_page(&raw) < THIN {
                    FILLED_THIN
                } else {
                    FILLED
                };
                if grew.elapsed() >= quiet || Instant::now() >= until || ctx.cancel.is_cancelled() {
                    break;
                }
                sleep(LOOK_AGAIN);
                let next = tree()?;
                if on_page(&next) > on_page(&raw) * 11 / 10 {
                    grew = Instant::now();
                }
                raw = next;
            }
        }
        one_each(&mut raw);
        {
            let mut boxes = self.boxes.lock().unwrap_or_else(PoisonError::into_inner);
            boxes.name(window, &mut raw);
        }
        let title = p.windows.title(window).unwrap_or_default();
        let title = PageText::new(title);
        Ok(match self.with(ctx.task, |s| s.want.clone()) {
            Some(want) => ScreenRead::from_uia_by(window, title, raw, |e| want.rank(e)),
            None if wide => ScreenRead::from_uia_wide(window, title, raw),
            None => ScreenRead::from_uia(window, title, raw),
        })
    }

    /// What the next step is chosen from: the last read-back if nothing has used it, else a new read.
    pub fn seen(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        let unused = self.with(ctx.task, |s| if s.fresh { s.current.clone() } else { None });
        match unused {
            Some(r) => Ok(r),
            None => self.reread(ctx),
        }
    }

    /// A new read, whatever came before.
    pub fn reread(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        let r = self.read(ctx)?;
        self.with(ctx.task, |s| {
            s.current = Some(r.clone());
            s.fresh = true;
        });
        Ok(r)
    }

    /// The task works in another window from now on, so nothing read before counts.
    pub fn moved(&self, task: TaskId, wide: bool) {
        self.with(task, |s| {
            *s = Session {
                wide,
                sent: std::mem::take(&mut s.sent),
                ..Session::default()
            };
        });
    }

    /// The same, for a page or an app it has just opened there.
    pub fn opened(&self, task: TaskId, wide: bool) {
        self.moved(task, wide);
        self.with(task, |s| s.filling = true);
    }

    /// A new read of a page that has just begun to show, once it has filled in.
    pub fn filled(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        self.with(ctx.task, |s| s.filling = true);
        self.reread(ctx)
    }

    /// The page that a link or a search leads to, once it is there, or `read` if none comes. What shows
    /// first is the page it leaves, and the next step must not be chosen from that. `search`: until when
    /// the page of a search may take to begin.
    fn arrived(
        &self,
        ctx: &Ctx,
        was: &ScreenRead,
        search: Option<Instant>,
        mut read: ScreenRead,
    ) -> Result<ScreenRead, SkillError> {
        let windows = &ctx.platform.windows;
        let Ok(window) = target_window(ctx) else {
            return Ok(read);
        };
        if !quick::in_browser(ctx, window) {
            return Ok(read);
        }
        let mut until = search.unwrap_or_else(|| Instant::now() + LEAVE_WAIT);
        let mut moved = false;
        while windows.title(window).is_ok_and(|t| t == was.title.as_str()) {
            if search.is_some() {
                // Some pages show what was found without a new title.
                if replaced(&was.raw, &read.raw) {
                    break;
                }
                // The address can change before the page does.
                if !moved && other_address(&was.raw, &read.raw) {
                    moved = true;
                    until = until.min(Instant::now() + LEAVE_WAIT);
                }
            }
            if Instant::now() >= until || ctx.cancel.is_cancelled() {
                if search.is_some() {
                    break;
                }
                // It may have changed the page in place.
                return self.read(ctx);
            }
            sleep(LOOK_AGAIN);
            // A page on its way out may not answer for a moment.
            if search.is_some()
                && let Ok(now) = self.read(ctx)
            {
                read = now;
            }
        }
        self.with(ctx.task, |s| s.filling = true);
        self.read(ctx)
    }

    /// The step about to run acts on this element.
    pub fn choose(&self, task: TaskId, el: Option<ListElem>) {
        self.with(task, |s| {
            s.chosen = el;
            s.target = None;
        });
    }

    /// Whether the step under way got as far as something that leaves as the user, is deleted or is public.
    pub fn sending(&self, task: TaskId) -> bool {
        self.with(task, |s| {
            s.target.as_ref().is_some_and(|t| {
                !matches!(
                    t.class,
                    ActionClass::Navigate | ActionClass::LocalUndoable | ActionClass::Unknown
                )
            })
        })
    }

    /// Whether the last step's read-back saw the screen change.
    pub fn changed(&self, task: TaskId) -> bool {
        self.with(task, |s| s.changed)
    }

    /// Ends a task's reads; with no other task reading, the reader closes, since an open one keeps
    /// other apps' accessibility trees on.
    pub fn end(&self, ctx: &Ctx) {
        let none_left = {
            let mut all = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            all.retain(|(t, _)| *t != ctx.task);
            all.is_empty()
        };
        if none_left {
            ctx.platform.a11y.release();
        }
    }

    fn note(&self, title: &str) -> Option<&AppNote> {
        self.notes
            .iter()
            .find(|n| title.contains(&n.title_contains))
    }

    /// The name a card gives the app: a note's, else the title's first part, without an unread count.
    fn channel(&self, title: &str) -> String {
        if let Some(c) = self.note(title).and_then(|n| n.channel.clone()) {
            return c;
        }
        let first = title.split(" - ").next().unwrap_or(title);
        let plain = match first.trim_start().strip_prefix('(') {
            Some(rest) => rest.split_once(')').map_or(first, |(_, after)| after),
            None => first,
        };
        plain.trim().chars().take(40).collect()
    }
}

/// What a page shows, and then what is in the browser around it.
fn split(raw: &[Element]) -> (Vec<&Element>, Vec<&Element>) {
    let page = content_rect(raw);
    raw.iter().partition(|e| {
        let c = e.rect.centre();
        page.is_some_and(|r| (r.x..r.x + r.w).contains(&c.x) && (r.y..r.y + r.h).contains(&c.y))
    })
}

/// How much a page shows, without the browser around it.
fn on_page(raw: &[Element]) -> usize {
    split(raw).0.len()
}

/// Whether most of what the page showed has gone, or most of what it shows now is new. A list of
/// suggestions that opens or closes is less than that.
fn replaced(was: &[Element], now: &[Element]) -> bool {
    let named = |raw| -> HashSet<(&str, &str)> {
        let shown = split(raw).0.into_iter();
        let shown = shown.map(|e| (e.role.as_str(), e.name.as_str()));
        shown.filter(|(_, name)| !name.is_empty()).collect()
    };
    let (was, now) = (named(was), named(now));
    was.intersection(&now).count() * 2 < was.len().max(now.len())
}

/// Whether the browser's own box, which holds the page's address, now holds another.
fn other_address(was: &[Element], now: &[Element]) -> bool {
    let held = |raw| -> Vec<&str> {
        let around = split(raw).1.into_iter().filter(|e| is_box(e));
        around.filter_map(|e| e.value.as_deref()).collect()
    };
    // A read cut short may have left it out.
    let (was, now) = (held(was), held(now));
    !was.is_empty() && !now.is_empty() && was != now
}

fn is_box(e: &Element) -> bool {
    matches!(e.role.as_str(), "textbox" | "combobox" | "searchbox")
}

/// Some apps report a box two or three times over. One is enough: the one with the cursor, if any. Two that
/// say different things are two.
fn one_each(raw: &mut Vec<Element>) {
    let mut kept: Vec<Element> = Vec::with_capacity(raw.len());
    for e in raw.drain(..) {
        let agree = |a: &str, b: &str| a == b || a.is_empty() || b.is_empty();
        let held = |e: &Element| e.value.clone().unwrap_or_default();
        let twin = kept.iter().position(|k| {
            is_box(&e)
                && k.role == e.role
                && k.rect == e.rect
                && k.password == e.password
                && agree(&k.name, &e.name)
                && agree(&held(k), &held(&e))
        });
        let Some(i) = twin else {
            kept.push(e);
            continue;
        };
        let (mut one, other) = if e.focused && !kept[i].focused {
            (e, kept[i].clone())
        } else {
            (kept[i].clone(), e)
        };
        if one.name.is_empty() {
            one.name = other.name;
        }
        if one.value.as_ref().is_none_or(String::is_empty) && other.value.is_some() {
            one.value = other.value;
        }
        kept[i] = one;
    }
    *raw = kept;
}

/// The same box, though it is named only by the hint it shows while it is empty.
fn same_name(now: &Element, was: &Element) -> bool {
    now.name == was.name || (is_box(now) && now.name.is_empty() && now.rect == was.rect)
}

/// What boxes were called while they were empty. WhatsApp's search box is "Search or start a new chat"
/// until something is in it and has no name after, when it would pass for a box to write a message in.
#[derive(Default)]
struct BoxNames(Vec<(WindowId, Element)>);

impl BoxNames {
    /// Windows' worth of boxes remembered, the newest (est.).
    const KEPT: usize = 64;
    /// How far a box may sit from where it was, in pixels (est.).
    const NEAR: i32 = 4;

    /// Remembers the named boxes, and gives a filled one with no name the name it had.
    fn name(&mut self, window: WindowId, raw: &mut [Element]) {
        for e in raw.iter_mut().filter(|e| is_box(e) && !e.password) {
            // Its right end moves when a button to clear it shows.
            let same = |(w, b): &(WindowId, Element)| {
                let near = |a: i32, b: i32| (a - b).abs() <= Self::NEAR;
                *w == window
                    && b.role == e.role
                    && near(b.rect.x, e.rect.x)
                    && near(b.rect.y, e.rect.y)
                    && near(b.rect.h, e.rect.h)
            };
            let known = self.0.iter().position(same);
            if !e.name.trim().is_empty() {
                if let Some(i) = known {
                    self.0.remove(i);
                }
                if self.0.len() >= Self::KEPT {
                    self.0.remove(0);
                }
                let mut named = e.clone();
                // Only the name is wanted later, so what was in it is not kept.
                named.value = None;
                self.0.push((window, named));
            } else if let Some(i) = known
                && e.value.as_ref().is_some_and(|v| !v.trim().is_empty())
            {
                e.name = self.0[i].1.name.clone();
            }
        }
    }
}

/// The window the task was given in, else the one in front.
fn target_window(ctx: &Ctx) -> Result<WindowId, SkillError> {
    ctx.target
        .or_else(|| ctx.platform.windows.foreground())
        .ok_or_else(|| said("I can't tell which window you mean."))
}

/// The page's own list, when the extension is connected and the tab it has active is the one this
/// window shows. Any failure just falls through to the accessibility tree.
fn read_dom(ctx: &Ctx, window: WindowId) -> Option<ScreenRead> {
    let ext = ctx.ext?;
    ctx.profile.as_ref()?;
    let title = ctx.platform.windows.title(window).ok()?;
    let tabs = ext.tabs_list(None, true).ok()?;
    let tab = tabs
        .iter()
        .find(|t| t.active && t.title.as_ref().is_some_and(|tt| shows_tab(&title, tt)))?;
    let req = ReadReq {
        max_elems: MAX_ELEMS as u32,
        max_tokens: MAX_TOKENS,
    };
    let list = ext.page_read(tab.tab, &req).ok()?;
    (!list.elems.is_empty()).then(|| ScreenRead::from_dom(tab.tab, list))
}

/// Whether a browser window's title is this tab's: its whole title, then the browser's own name. Any
/// word of a window's title would let another window's active tab, or a page choosing its title, pass.
fn shows_tab(window: &str, tab: &str) -> bool {
    !tab.is_empty()
        && (window == tab
            || window
                .strip_prefix(tab)
                .is_some_and(|rest| rest.starts_with(" - ")))
}

fn said(s: &str) -> SkillError {
    SkillError::Precondition(UserText(s.into()))
}
