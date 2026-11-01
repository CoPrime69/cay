//! `t16.step`: one action on one element of the list, classified from the element as it is now, then
//! read back. The action comes from a chooser that only ever sees the list; what it may do comes from
//! the classifier and the gate, and what the element's text says decides neither who nor what.

use std::sync::{Arc, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Element as RawElement, Key, Mods, PlatformError};
use cay_skill_api::args::{ArgValue, Args};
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

use super::act::{click, entry_for, input_error, press, put_text};
use super::{Screens, said};
use crate::classifier::{classify, is_navigation_role};
use crate::perception::{ChatRead, ListElem, ListSource, ScreenRead, read_chat};

/// The list an element argument names, as its provenance says.
pub const SCREEN_LIST: &str = "screen";
/// How long a read-back waits for the screen to change.
const READ_BACK: Duration = Duration::from_millis(1000);
const READ_BACK_POLL: Duration = Duration::from_millis(100);
/// The wait before the one extra read for an element that went missing.
const REREAD_WAIT: Duration = Duration::from_millis(100);

/// What one action is, from the step's arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Act {
    Click,
    Type(String),
    Enter,
    Scroll(Key),
}

/// What a step's latest look found.
#[derive(Clone)]
pub(super) struct Target {
    act: Act,
    element: Option<ListElem>,
    class: ActionClass,
    chat: Option<ChatRead>,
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

fn parse_act(args: &Args) -> Result<Act, SkillError> {
    let name = match args.get("act1").map(|a| a.value()) {
        Some(ArgValue::Enum(n)) => n.as_str(),
        _ => return Err(said("I don't know what to do on this screen.")),
    };
    Ok(match name {
        "click" => Act::Click,
        "type" => Act::Type(
            args.text("text1")
                .ok_or_else(|| said("What should I type?"))?
                .to_owned(),
        ),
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

/// What the classifier reads. A form is what the tree can tell of one: Enter's box from the role and
/// name, and a password anywhere on screen, except for plain navigation.
fn looked_at(act: &Act, el: Option<&ListElem>, read: &ScreenRead) -> LookedAt {
    let (role, name) = match (act, el) {
        (Act::Scroll(_), _) | (_, None) => ("scrollbar", "scroll"),
        (_, Some(e)) => (e.role.as_str(), e.name.as_str()),
    };
    let enter_lands_in = match (act, el) {
        (Act::Enter, Some(e)) if e.hints.search => Some(EnterBox::Search),
        (Act::Enter, Some(e)) if e.hints.compose => Some(EnterBox::Compose),
        _ => None,
    };
    let secret_field = read.secret_on_screen() && !is_navigation_role(role);
    LookedAt {
        element: Element {
            // A list numbers from the focus, so the id can move between reads; the re-check compares
            // the role and the name, and the classifier reads no id.
            id: ElemId(ShortId(0)),
            role: role.to_owned(),
            name: name.to_owned(),
        },
        form: Some(FormInfo {
            submits: false,
            secret_field,
            enter_lands_in,
        }),
    }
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
        if let Some(found) = read.same_as(&wanted) {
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
            if e.hints.password && matches!(act, Act::Type(_)) {
                return Ok(refuse("I never type into a password field."));
            }
        }
        let seen = looked_at(&act, element.as_ref(), &read);
        let class = classify(&seen.element, seen.form.as_ref());
        let chat = read_chat(&read.raw, None);
        let channel = self.screens.channel(read.title.as_str());
        let target = self.fingerprint(ctx, class, chat.as_ref(), &channel, &seen);
        let (locks, needs_foreground) = self.locks_for(ctx, &act, &read)?;
        self.screens.with(ctx.task, |s| {
            s.chosen = element.clone();
            s.current = Some(read);
            s.target = Some(Target {
                act,
                element,
                class,
                chat,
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
            Act::Type(text) => PreviewLine::Kv(format!("Type into {name}"), text.clone()),
            Act::Enter => PreviewLine::Kv("Press Enter in".into(), name.to_owned()),
            Act::Scroll(_) => PreviewLine::Kv("Scroll".into(), String::new()),
        };
        let full_text = match (&t.act, &t.chat) {
            (Act::Type(text), _) => Some(UserText(text.clone())),
            (_, Some(c)) if t.class == ActionClass::ExternalSend => {
                Some(UserText(c.compose_text.clone()))
            }
            _ => None,
        };
        let target = t
            .chat
            .as_ref()
            .filter(|_| t.class == ActionClass::ExternalSend)
            .map(|c| TargetDesc {
                channel: t.channel.clone(),
                recipient: c.header.name.trim().to_owned(),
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

    /// A step that sent must leave the box empty. Any other step only reports whether the screen
    /// changed: the loop's stuck rule reads that.
    fn verify(&self, _: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let (before, sent) = self.screens.with(ctx.task, |s| {
            let before = s.current.as_ref().map(|r| r.version);
            let sent = s.target.as_ref().is_some_and(|t| {
                t.class == ActionClass::ExternalSend && !matches!(t.act, Act::Type(_))
            });
            (before, sent)
        });
        let until = Instant::now() + READ_BACK;
        loop {
            let read = self.screens.read(ctx)?;
            let changed = Some(read.version) != before;
            if changed || Instant::now() >= until {
                let emptied =
                    read_chat(&read.raw, None).is_some_and(|c| c.compose_text.trim().is_empty());
                self.screens.with(ctx.task, |s| {
                    s.current = Some(read);
                    s.fresh = true;
                    s.changed = changed;
                    s.chosen = None;
                });
                return Ok(match (sent, changed) {
                    (true, _) if !emptied => {
                        Verified::No(UserText("That wasn't sent: the box still holds it.".into()))
                    }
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
                recipient_hash: hash(c.header.name.trim())?,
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
                self.invoke_or_click(ctx, raw)?;
                Ok(done("Clicked"))
            }
            Act::Type(text) => {
                let raw = raw.ok_or_else(|| said("I lost sight of that."))?;
                let note = self.screens.note(read.title.as_str());
                let entry = entry_for(text, note.and_then(|n| n.entry));
                put_text(ctx, raw, text, entry, &mut || Ok(()))?;
                Ok(done("Typed into"))
            }
            Act::Enter => {
                press(
                    ctx,
                    &mut || p.input.key(ctx.locks, Key::Enter, Mods::default()),
                    &mut || Ok(()),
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
    fn invoke_or_click(&self, ctx: &Ctx, raw: &RawElement) -> Result<(), SkillError> {
        if let Some(turns) = ctx.turns {
            turns.give_back();
        }
        match ctx.platform.a11y.invoke(raw) {
            Ok(()) => Ok(()),
            Err(PlatformError::Unsupported) => click(ctx, raw, &mut || Ok(())),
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
            (Act::Type(text), Some(id)) => {
                ext.page_type(tab, read.version, id, text, TypeMode::Insert)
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
