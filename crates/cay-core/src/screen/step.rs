//! `t16.step`: one action on one element of the list, classified from the element as it is now, then
//! read back. The action comes from a chooser that only ever sees the list; what it may do comes from
//! the classifier and the gate, and what the element's text says decides neither who nor what.

use std::sync::{Arc, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Element as RawElement, Key, Mods, PlatformError};
use cay_skill_api::args::{ArgProvenance, ArgValue, Args};
use cay_skill_api::card::Fingerprint;
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{ElemId, ListVersion, ShortId, TabId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Element, EnterBox, ExtError, ExtErrorCode, FormInfo, LookedAt, Outcome, PageAction,
    PageOp, Precheck, Preview, PreviewLine, Skill, SkillError, TargetDesc, TypeMode, UndoRecord,
    Verified,
};
use cay_skill_api::text::UserText;

use super::act::{Check, click, entry_for, input_error, point_at, press, put_text, select_all};
use super::{SEARCH_WAIT, Screens, said, same_name};
use crate::classifier::{classify, classify_in_goal, is_navigation_role, press_name};
use crate::perception::{
    ChatRead, ListElem, ListSource, ScreenRead, filled_boxes, read_chat, same_text, shown_name,
    text_in,
};

/// The list an element argument names, as its provenance says.
pub const SCREEN_LIST: &str = "screen";
/// How long a read-back waits for the screen to change.
const READ_BACK: Duration = Duration::from_millis(1000);
const READ_BACK_POLL: Duration = Duration::from_millis(100);
/// The wait before the one extra read for an element that went missing.
const REREAD_WAIT: Duration = Duration::from_millis(100);
/// The longest text a box may hold for new words to take its place, in characters (est.).
const MAX_OVER: usize = 600;
/// Controls whose label a page sets apart from the text on them, so both count.
const SHOWS_ITS_TEXT: &[&str] = &["button", "splitbutton", "link", "tab", "menuitem"];

/// Boxes a click only puts the cursor in. A combo box may open a list or act.
const CLICKED_INTO: &[&str] = &["textbox", "searchbox", "edit"];

/// What one action is, from the step's arguments.
#[derive(Clone, PartialEq, Eq)]
enum Act {
    Click,
    /// `over`: in place of what the box holds.
    Type {
        text: String,
        over: bool,
    },
    Enter,
    Scroll(Key),
}

/// What a step's latest look found.
#[derive(Clone)]
pub(super) struct Target {
    act: Act,
    element: Option<ListElem>,
    pub(super) class: ActionClass,
    /// It is a send by its name or by Enter, not only for standing beside a draft.
    named_send: bool,
    chat: Option<ChatRead>,
    /// What every filled box holds, which is what a send from this screen could carry.
    filled: String,
    channel: String,
}

pub struct ScreenStep {
    screens: Arc<Screens>,
}

impl ScreenStep {
    pub fn new(screens: Arc<Screens>) -> ScreenStep {
        ScreenStep { screens }
    }
}

/// One message to one chat, whatever its case and punctuation.
fn sent_as(channel: &str, chat: &ChatRead, text: &str) -> (String, String, String) {
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    // A message of symbols alone has no words to go by.
    let text = if words.is_empty() {
        text.trim().to_owned()
    } else {
        words.join(" ").to_lowercase()
    };
    (channel.to_owned(), shown_name(&chat.header.name), text)
}

fn parse_act(args: &Args) -> Result<Act, SkillError> {
    let name = match args.get("act1").map(|a| a.value()) {
        Some(ArgValue::Enum(n)) => n.as_str(),
        _ => return Err(said("I don't know what to do on this screen.")),
    };
    Ok(match name {
        "click" => Act::Click,
        "type" | "retype" => Act::Type {
            text: args
                .text("text1")
                .ok_or_else(|| said("What should I type?"))?
                .to_owned(),
            over: name == "retype",
        },
        "enter" => Act::Enter,
        "scroll_up" => Act::Scroll(Key::PageUp),
        "scroll_down" => Act::Scroll(Key::PageDown),
        _ => return Err(said("I don't know what to do on this screen.")),
    })
}

fn refuse(why: &str) -> Precheck {
    Precheck {
        ok: false,
        warnings: vec![UserText(why.into())],
        locks: Vec::new(),
        sizes: None,
        needs_foreground: false,
        target: None,
        looked_at: None,
    }
}

/// Whether a link's target leads anywhere. `#` and `javascript:` run the page's own code, which can
/// do anything, so such a link is a button that looks like a link. Chromium gives `href="#"` in full.
fn goes_somewhere(href: &str) -> bool {
    let href = href.trim().to_lowercase();
    (href.starts_with("http://") || href.starts_with("https://")) && !href.ends_with('#')
}

/// The role and the words the classifier gets for acting on `e`, beyond what a list shows. Chromium
/// shows links and buttons as leaves, so on a web page this finds a link's target and no inner text; a
/// list from the extension has neither call, so it must give a link's role only with a real `href` and
/// a name that holds both label and text.
fn as_classified(ctx: &Ctx, e: &ListElem, read: &ScreenRead) -> (String, String) {
    let (mut role, mut name) = (e.role.clone(), e.name.as_str().to_owned());
    let Some(raw) = read.raw_of(e) else {
        return (role, name);
    };
    let a11y = &ctx.platform.a11y;
    if SHOWS_ITS_TEXT.contains(&role.as_str()) {
        let inner = a11y.inner_text(raw).unwrap_or_default();
        if !inner.trim().is_empty() {
            name = format!("{name} {inner}");
        }
    }
    if role == "link" {
        let target = a11y.refresh(raw).ok().and_then(|now| now.value);
        if !target.is_some_and(|t| goes_somewhere(&t)) {
            role = "button".to_owned();
        }
    }
    (role, name)
}

/// What the classifier reads. A form is what the tree can tell of one: Enter's box from the role and
/// name, and a password anywhere on screen, except for plain navigation. A button that would be asked
/// about with a "yes", beside a box holding a draft, may be what sends it, whatever it is called or
/// if it has no name at all, and "yes" never confirms a send: so it waits for "send it".
fn looked_at(
    ctx: &Ctx,
    act: &Act,
    el: Option<&ListElem>,
    read: &ScreenRead,
    planned: bool,
) -> LookedAt {
    let (role, name) = match (act, el) {
        (Act::Scroll(_), _) | (_, None) => ("scrollbar".to_owned(), "scroll".to_owned()),
        (Act::Click | Act::Enter, Some(e)) => as_classified(ctx, e, read),
        (Act::Type { .. }, Some(e)) => (e.role.clone(), e.name.as_str().to_owned()),
    };
    let name = match act {
        Act::Click if planned => press_name(&role, &name).into_owned(),
        _ => name,
    };
    let element = Element {
        // A list numbers from the focus, so the id can move between reads; the re-check compares
        // the role and the name, and the classifier reads no id.
        id: ElemId(ShortId(0)),
        role: role.clone(),
        name,
    };
    let beside_a_draft = !matches!(act, Act::Type { .. })
        && matches!(role.as_str(), "button" | "splitbutton")
        && classify(&element, None) == ActionClass::Unknown
        && read_chat(&read.raw, None).is_some_and(|c| !c.compose_text.trim().is_empty());
    let enter_lands_in = match (act, el) {
        (Act::Enter, Some(e)) if e.hints.search => Some(EnterBox::Search),
        (Act::Enter, Some(e)) if e.hints.compose => Some(EnterBox::Compose),
        _ if beside_a_draft => Some(EnterBox::Compose),
        (Act::Click, _) if CLICKED_INTO.contains(&role.as_str()) => Some(EnterBox::Entered),
        (Act::Type { .. }, _) => Some(EnterBox::Drafted),
        _ => None,
    };
    let secret_field = read.secret_on_screen() && !is_navigation_role(&role);
    LookedAt {
        element,
        form: Some(FormInfo {
            submits: false,
            secret_field,
            enter_lands_in,
        }),
    }
}

/// What the classifier reads about a click on `e`.
pub(super) fn element_looked_at(ctx: &Ctx, e: &ListElem, read: &ScreenRead) -> LookedAt {
    looked_at(ctx, &Act::Click, Some(e), read, false)
}

impl ScreenStep {
    /// The read to look at: the one the element was picked from on the step's first look, else a new
    /// one. The next read-back or look then needs its own.
    fn look_read(&self, ctx: &Ctx) -> Result<ScreenRead, SkillError> {
        let unused = self.screens.with(ctx.task, |s| {
            if std::mem::take(&mut s.fresh) {
                s.current.clone()
            } else {
                None
            }
        });
        match unused {
            Some(r) => Ok(r),
            None => self.screens.read(ctx),
        }
    }

    /// The element in this read: by its id on the list it was picked from, then the same role and
    /// name. If it has gone, one more read after a moment; then the caller asks.
    fn locate(
        &self,
        ctx: &Ctx,
        read: &mut ScreenRead,
        args: &Args,
        act: &Act,
    ) -> Result<Option<ListElem>, SkillError> {
        let picked = self.screens.with(ctx.task, |s| s.chosen.clone());
        let named = match args.get("elem1").map(|a| a.value()) {
            Some(ArgValue::Elem(id, version)) => Some((*id, *version)),
            _ => None,
        };
        let wanted = match (picked, named) {
            (Some(p), _) => Some(p),
            (None, Some((id, version))) if version == read.version => read.find(id).cloned(),
            (None, Some(_)) => None,
            // Enter with no element acts on what has focus.
            (None, None) if *act == Act::Enter => {
                read.list.iter().find(|e| e.hints.focused).cloned()
            }
            (None, None) => return Ok(None),
        };
        let Some(wanted) = wanted else {
            return Ok(None);
        };
        // A read kept from before the choice may hold something the page has dropped since.
        let live = |e: &ListElem, read: &ScreenRead| {
            !matches!(read.source, ListSource::Uia(_))
                || read.raw_of(e).is_none_or(|raw| {
                    !matches!(ctx.platform.a11y.refresh(raw), Err(PlatformError::NotFound))
                })
        };
        if let Some(found) = read.same_as(&wanted).filter(|e| live(e, read)) {
            return Ok(Some(found.clone()));
        }
        sleep(REREAD_WAIT);
        *read = self.screens.read(ctx)?;
        Ok(read.same_as(&wanted).cloned())
    }

    /// The tab or the window this step works in, and the locks that takes. Real input needs the
    /// `input` lock and the window in front; the extension's actions need neither.
    fn locks_for(
        &self,
        ctx: &Ctx,
        act: &Act,
        read: &ScreenRead,
    ) -> Result<(Vec<Lock>, bool), SkillError> {
        match read.source {
            ListSource::Dom(tab) => {
                let profile = ctx
                    .profile
                    .clone()
                    .ok_or_else(|| said("I can't tell which Chrome profile this is."))?;
                let real_key = matches!(act, Act::Enter | Act::Scroll(_));
                let mut locks = vec![Lock::Tab { profile, id: tab }];
                if real_key {
                    locks.push(Lock::Input);
                }
                Ok((locks, real_key))
            }
            ListSource::Uia(hwnd) => Ok((vec![Lock::Window { hwnd }, Lock::Input], true)),
            ListSource::Empty => Err(said("I can't see anything clickable here.")),
        }
    }
}

impl Skill for ScreenStep {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        M.get_or_init(|| {
            Manifest::from_toml(include_str!("../../../../skills/t16.step.toml"))
                .expect("a built-in manifest parses")
        })
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let act = parse_act(args)?;
        let mut read = self.look_read(ctx)?;
        let needs_element = !matches!(act, Act::Scroll(_));
        let element = if needs_element {
            let Some(found) = self.locate(ctx, &mut read, args, &act)? else {
                return Ok(refuse("I can't find that on the screen any more."));
            };
            Some(found)
        } else {
            None
        };
        if let Some(e) = &element {
            if e.disabled {
                return Ok(refuse("That's greyed out, so I can't use it."));
            }
            if e.hints.password && matches!(act, Act::Type { .. }) {
                return Ok(refuse("I never type into a password field."));
            }
            // A long text is somebody's work, and its app may not bring it back.
            if matches!(act, Act::Type { over: true, .. })
                && let Some(raw) = read.raw_of(e)
                && text_in(&read.raw, raw).chars().nth(MAX_OVER).is_some()
            {
                return Ok(refuse("That box holds a long text, so I left it as it is."));
            }
        }
        let planned = self.screens.with(ctx.task, |s| s.wide);
        let mut seen = looked_at(ctx, &act, element.as_ref(), &read, planned);
        // The user's own words in a box are what they asked for, and go nowhere until an Enter or a button.
        // A page's, or a model's, are not: the box may be where another site reads them, so they are shown
        // first. So is a line break, which some boxes take as Enter.
        let own_words = args.0.iter().any(|(name, a)| {
            name.starts_with("text") && matches!(a.prov(), ArgProvenance::Transcript(_))
        });
        if let Act::Type { text, .. } = &act
            && own_words
            && !text.contains(char::is_control)
            && let Some(form) = &mut seen.form
        {
            form.enter_lands_in = Some(EnterBox::Entered);
        }
        let class = if planned {
            classify_in_goal(&seen.element, seen.form.as_ref())
        } else {
            classify(&seen.element, seen.form.as_ref())
        };
        let named_send =
            act == Act::Enter || classify(&seen.element, None) == ActionClass::ExternalSend;
        let chat = read_chat(&read.raw, None);
        // A box that says who it writes to is all a send carries: another, as a search, is not part of it.
        let filled = match &chat {
            Some(c) if c.box_says_who => c.compose_text.clone(),
            _ => filled_boxes(&read.raw),
        };
        let channel = self.screens.channel(read.title.as_str());
        // A chat whose box is empty again looks as if nothing was ever written there.
        let again = match &act {
            Act::Type { text, .. } => Some(text.as_str()),
            _ if class == ActionClass::ExternalSend => {
                chat.as_ref().map(|c| c.compose_text.as_str())
            }
            _ => None,
        };
        if let (Some(text), Some(chat)) = (again, &chat) {
            let this = sent_as(&channel, chat, text);
            if self.screens.with(ctx.task, |s| s.sent.contains(&this)) {
                return Ok(refuse(
                    "I already pressed send for that message in this chat.",
                ));
            }
        }
        let target = self.fingerprint(ctx, class, chat.as_ref(), &channel, &seen);
        let (locks, needs_foreground) = self.locks_for(ctx, &act, &read)?;
        self.screens.with(ctx.task, |s| {
            s.chosen = element.clone();
            s.current = Some(read);
            s.target = Some(Target {
                act,
                element,
                class,
                named_send,
                chat,
                filled,
                channel,
            });
        });
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            locks,
            sizes: None,
            needs_foreground,
            target,
            looked_at: Some(seen),
        })
    }

    fn preview(&self, _: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let t = self
            .screens
            .with(ctx.task, |s| s.target.clone())
            .ok_or_else(|| said("I lost sight of that."))?;
        let name = t.element.as_ref().map_or("", |e| e.name.as_str());
        let line = match &t.act {
            Act::Click => PreviewLine::Kv("Click".into(), name.to_owned()),
            Act::Type { text, over } => {
                let how = if *over {
                    "Replace what is in"
                } else {
                    "Type into"
                };
                PreviewLine::Kv(format!("{how} {name}"), text.clone())
            }
            Act::Enter => PreviewLine::Kv("Press Enter in".into(), name.to_owned()),
            Act::Scroll(_) => PreviewLine::Kv("Scroll".into(), String::new()),
        };
        let full_text = match (&t.act, &t.chat) {
            (Act::Type { text, .. }, _) => Some(UserText(text.clone())),
            (_, Some(_)) if t.class == ActionClass::ExternalSend => {
                Some(UserText(t.filled.clone()))
            }
            _ => None,
        };
        let target = t
            .chat
            .as_ref()
            .filter(|_| t.class == ActionClass::ExternalSend)
            .map(|c| TargetDesc {
                channel: t.channel.clone(),
                recipient: shown_name(&c.header.name),
                account: String::new(),
            });
        Ok(Preview {
            title: UserText(format!("{}: {name}", t.channel)),
            lines: vec![line],
            full_text,
            target,
            class: t.class,
        })
    }

    fn run(&self, _: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (t, read) = self
            .screens
            .with(ctx.task, |s| (s.target.clone(), s.current.clone()));
        let (t, read) = t.zip(read).ok_or_else(|| said("I lost sight of that."))?;
        if t.class == ActionClass::ExternalSend
            && !matches!(t.act, Act::Type { .. })
            && let Some(chat) = &t.chat
        {
            // Noted before it goes: one that failed halfway may still have gone.
            let this = sent_as(&t.channel, chat, &chat.compose_text);
            self.screens.with(ctx.task, |s| s.sent.push(this));
        }
        let summary = match read.source {
            ListSource::Dom(tab) => self.act_dom(ctx, &t, &read, tab)?,
            ListSource::Uia(_) => self.act_uia(ctx, &t, &read)?,
            ListSource::Empty => return Err(said("I can't see anything clickable here.")),
        };
        if let Some(turns) = ctx.turns {
            turns.give_back();
        }
        Ok(Outcome {
            summary: UserText(summary),
            output: None,
            undo: None,
            verify_hint: None,
        })
    }

    /// A step that sent must leave the box empty, which can take a moment after the screen first moves;
    /// with no box left to see, or no read at all, it says to check, since it may well have gone. Any
    /// other step only reports whether the screen changed: the loop's stuck rule reads that.
    fn verify(&self, _: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let found_by = Instant::now() + SEARCH_WAIT;
        // The page it was on, for a step that leads to another, and how long a search's may take.
        let left = self.screens.with(ctx.task, |s| {
            let words = s.target.as_ref().is_some_and(|t| {
                matches!(t.act, Act::Type { .. })
                    && t.element.as_ref().is_some_and(|e| e.hints.search)
            });
            let after_words = std::mem::replace(&mut s.searching, words);
            let t = s.target.as_ref().filter(|_| s.wide)?;
            let click = t.act == Act::Click;
            let link = click && t.element.as_ref().is_some_and(|e| e.role == "link");
            // Whatever is pressed right after the words is most likely what looks for them.
            let search = t.act == Act::Enter || (click && after_words);
            let leaves = t.class == ActionClass::Navigate && (link || search);
            let was = s.current.as_ref().filter(|_| leaves)?;
            Some((was.clone(), search.then_some(found_by)))
        });
        let (before, sent, named) = self.screens.with(ctx.task, |s| {
            let before = s.current.as_ref().map(|r| r.version);
            let sent = s.target.as_ref().is_some_and(|t| {
                t.class == ActionClass::ExternalSend && !matches!(t.act, Act::Type { .. })
            });
            (
                before,
                sent,
                s.target.as_ref().is_some_and(|t| t.named_send),
            )
        });
        let until = Instant::now() + READ_BACK;
        loop {
            // Judged by when a read began: a long page's can take longer than all the waiting.
            let last = Instant::now() >= until;
            let read = match self.screens.read(ctx) {
                Ok(read) => read,
                Err(_) if sent => {
                    return Ok(Verified::Unknown(UserText(
                        "I pressed it but can't read the screen back, so check it.".into(),
                    )));
                }
                Err(e) => return Err(e),
            };
            let changed = Some(read.version) != before;
            let chat = read_chat(&read.raw, None);
            let box_gone = chat.is_none();
            let in_box = chat.is_some_and(|c| !c.compose_text.trim().is_empty());
            let settled = if sent { !in_box } else { changed };
            if settled || last {
                // A slow search shows nothing at first, so it is waited for even then.
                let read = match &left {
                    Some((was, search)) if changed || search.is_some() => {
                        self.screens.arrived(ctx, was, *search, read)?
                    }
                    _ => read,
                };
                let changed = changed || Some(read.version) != before;
                self.screens.with(ctx.task, |s| {
                    s.current = Some(read);
                    s.fresh = true;
                    s.changed = changed;
                    s.chosen = None;
                });
                return Ok(match (sent, changed) {
                    // Asked about as a send only because it stood beside a draft: it did something else.
                    (true, true) if in_box && !named => Verified::Yes,
                    (true, _) if in_box => {
                        Verified::No(UserText("That wasn't sent: the box still holds it.".into()))
                    }
                    (true, _) if box_gone => Verified::Unknown(UserText(
                        "The message box has gone, so check that it went.".into(),
                    )),
                    (_, true) => Verified::Yes,
                    (_, false) => Verified::Unknown(UserText("Nothing changed on screen.".into())),
                });
            }
            if ctx.cancel.is_cancelled() {
                return Err(SkillError::Cancelled);
            }
            sleep(READ_BACK_POLL);
        }
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }

    fn place(&self, _: &Args, ctx: &Ctx) -> Option<cay_platform::Rect> {
        self.screens
            .with(ctx.task, |s| s.target.as_ref()?.element.as_ref()?.rect)
    }
}

/// Everything the step was decided on still holds, right before it acts: the same element with the
/// same words, with the cursor if Enter is to land on it, and for a send the same chat and the same text
/// in its box. Waiting for `input` can take long enough for all of that to change.
fn still_there(ctx: &Ctx, t: &Target, raw: &RawElement) -> Result<(), SkillError> {
    let changed = || said("That changed on screen, so I stopped.");
    let a11y = &ctx.platform.a11y;
    let now = a11y.refresh(raw).map_err(|_| changed())?;
    let same =
        now.role == raw.role && same_name(&now, raw) && now.password == raw.password && now.enabled;
    if !same || (t.act == Act::Enter && !now.focused) {
        return Err(changed());
    }
    if let (ActionClass::ExternalSend, Some(chat)) = (t.class, &t.chat) {
        let header = a11y.refresh(&chat.header).map_err(|_| changed())?;
        if header.name != chat.header.name {
            return Err(changed());
        }
        if !matches!(t.act, Act::Type { .. }) {
            let compose = a11y.refresh(&chat.compose).map_err(|_| changed())?;
            if compose
                .value
                .is_some_and(|v| !same_text(&v, &chat.compose_text))
            {
                return Err(changed());
            }
        }
    }
    Ok(())
}

impl ScreenStep {
    /// What re-verify compares. A send's chat, so the card names it; anything else the element's
    /// role and name, since the list's version moves with anything on the page.
    fn fingerprint(
        &self,
        ctx: &Ctx,
        class: ActionClass,
        chat: Option<&ChatRead>,
        channel: &str,
        seen: &LookedAt,
    ) -> Option<Fingerprint> {
        let hash = |s: &str| ctx.platform.crypto.sha256(&mut s.as_bytes()).ok();
        if class == ActionClass::ExternalSend {
            let c = chat?;
            return Some(Fingerprint::Chat {
                channel: channel.to_owned(),
                recipient_hash: hash(&shown_name(&c.header.name))?,
                account_hash: hash("")?,
                // The text is shown on the card and compared itself, and a generic send's text is in
                // the box by now, so a full box is not a stranger's draft here.
                compose_empty: true,
            });
        }
        Some(Fingerprint::Element {
            id: seen.element.id,
            version: ListVersion(0),
            name_hash: hash(&format!("{}\n{}", seen.element.role, seen.element.name))?,
        })
    }

    fn act_uia(&self, ctx: &Ctx, t: &Target, read: &ScreenRead) -> Result<String, SkillError> {
        let raw = t.element.as_ref().and_then(|e| read.raw_of(e));
        let p = ctx.platform;
        let done = |what: &str| {
            format!(
                "{what} {}",
                t.element.as_ref().map_or("", |e| e.name.as_str())
            )
        };
        match &t.act {
            Act::Click => {
                let raw = raw.ok_or_else(|| said("I lost sight of that."))?;
                self.invoke_or_click(ctx, raw, &mut || still_there(ctx, t, raw))?;
                Ok(done("Clicked"))
            }
            Act::Type { text, over } => {
                let raw = raw.ok_or_else(|| said("I lost sight of that."))?;
                let note = self.screens.note(read.title.as_str());
                let entry = entry_for(text, note.and_then(|n| n.entry));
                let mut check = || still_there(ctx, t, raw);
                // New words for a search replace the old ones.
                let search = t.element.as_ref().is_some_and(|e| e.hints.search);
                if (search || *over) && !text_in(&read.raw, raw).trim().is_empty() {
                    select_all(ctx, raw, &mut check)?;
                }
                put_text(ctx, raw, text, entry, &mut check)?;
                Ok(done("Typed into"))
            }
            Act::Enter => {
                let raw = raw.ok_or_else(|| said("I lost sight of that."))?;
                press(
                    ctx,
                    &mut || p.input.key(ctx.locks, Key::Enter, Mods::default()),
                    &mut || still_there(ctx, t, raw),
                )?;
                Ok(done("Pressed Enter in"))
            }
            Act::Scroll(key) => {
                press(
                    ctx,
                    &mut || p.input.key(ctx.locks, *key, Mods::default()),
                    &mut || Ok(()),
                )?;
                Ok("Scrolled".into())
            }
        }
    }

    /// The element's own action needs no focus, so `input` is not held for it. A `Busy` from the app
    /// may have acted, so only "it has no such action" falls through to a real click.
    fn invoke_or_click(&self, ctx: &Ctx, raw: &RawElement, check: Check) -> Result<(), SkillError> {
        if let Some(turns) = ctx.turns {
            turns.give_back();
        }
        check()?;
        point_at(ctx, raw);
        match ctx.platform.a11y.invoke(raw) {
            Ok(()) => Ok(()),
            Err(PlatformError::Unsupported) => click(ctx, raw, check),
            Err(e) => Err(input_error(e)),
        }
    }

    fn act_dom(
        &self,
        ctx: &Ctx,
        t: &Target,
        read: &ScreenRead,
        tab: TabId,
    ) -> Result<String, SkillError> {
        let ext = ctx.ext.ok_or_else(|| said("Chrome's bridge has gone."))?;
        let id = t.element.as_ref().map(|e| e.id);
        let name = t.element.as_ref().map_or("", |e| e.name.as_str());
        let stale = |e: ExtError| match e {
            ExtError::Code(ExtErrorCode::StaleVersion) => said("The page changed, so I stopped."),
            other => SkillError::Extension(other),
        };
        match (&t.act, id) {
            (Act::Click, Some(id)) => {
                let action = PageAction {
                    op: PageOp::Click,
                    id,
                    arg: None,
                };
                ext.page_act(tab, read.version, &[action]).map_err(stale)?;
                Ok(format!("Clicked {name}"))
            }
            (Act::Type { text, over }, Some(id)) => {
                let how = if *over {
                    TypeMode::Value
                } else {
                    TypeMode::Insert
                };
                ext.page_type(tab, read.version, id, text, how)
                    .map_err(stale)?;
                Ok(format!("Typed into {name}"))
            }
            (Act::Enter, _) => {
                press(
                    ctx,
                    &mut || {
                        ctx.platform
                            .input
                            .key(ctx.locks, Key::Enter, Mods::default())
                    },
                    &mut || Ok(()),
                )?;
                Ok(format!("Pressed Enter in {name}"))
            }
            (Act::Scroll(key), _) => {
                press(
                    ctx,
                    &mut || ctx.platform.input.key(ctx.locks, *key, Mods::default()),
                    &mut || Ok(()),
                )?;
                Ok("Scrolled".into())
            }
            _ => Err(said("I lost sight of that.")),
        }
    }
}
