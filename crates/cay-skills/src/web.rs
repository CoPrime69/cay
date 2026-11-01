//! Generic browser skills: open a page, read it, click by element. Nothing here is keyed to a site.
//! What a page says is data: an element's name reaches the user only on the card, and it can steer
//! nothing here but to raise the supervision a click gets.

use std::sync::OnceLock;

use cay_platform::PlatformError;
use cay_skill_api::args::{ArgProvenance, ArgValue, Args};
use cay_skill_api::card::Fingerprint;
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::{ElemId, ListVersion, TabId};
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, ElemHint, Element, ElementList, ExtError, ExtErrorCode, ExtensionApi, Outcome, PageAction,
    PageOp, Precheck, Preview, PreviewLine, ReadReq, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

const NO_CHROME: &str = "Chrome isn't connected for this profile. Open it and I'll continue.";
const NO_TAB: &str = "I can't find a tab in front in Chrome.";
const CHANGED: &str = "The page changed, so look at it again.";
const NOT_ADDRESS: &str = "That doesn't look like a web address.";
const READ: ReadReq = ReadReq {
    max_elems: 60,
    max_tokens: 250,
};

/// Words that make a click leave as the user, from the runtime classifier's list.
const SEND_VERBS: &[&str] = &[
    "send", "post", "publish", "share", "comment", "reply", "bhejo", "bhej",
];
/// Any other word that needs more than a look at the card's verb. They wait for "yes" like every
/// click here, and are named so the card's class says so.
const DESTROY_VERBS: &[&str] = &["delete", "remove", "hatao", "hata", "mitao"];
/// Never clicked.
const NEVER_VERBS: &[&str] = &[
    "pay", "buy", "checkout", "purchase", "khareedo", "kharido", "login", "signin", "password",
];

fn fail(text: &str) -> SkillError {
    SkillError::Precondition(UserText(text.into()))
}

fn ext<'a>(ctx: &Ctx<'a>) -> Result<&'a dyn ExtensionApi, SkillError> {
    ctx.ext.ok_or_else(|| fail(NO_CHROME))
}

/// The tab lock this profile's tab needs. A task with no profile cannot name one.
fn tab_lock(ctx: &Ctx, tab: TabId) -> Result<Lock, SkillError> {
    let profile = ctx.profile.clone().ok_or_else(|| fail(NO_CHROME))?;
    Ok(Lock::Tab { profile, id: tab })
}

fn must_hold(ctx: &Ctx, tab: TabId) -> Result<(), SkillError> {
    if ctx.locks.holds(&tab_lock(ctx, tab)?) {
        Ok(())
    } else {
        Err(PlatformError::NoLock.into())
    }
}

/// The tab in front in the window last in front.
fn active_tab(ext: &dyn ExtensionApi) -> Result<TabId, SkillError> {
    ext.tabs_list(None, false)?
        .iter()
        .find(|t| t.active)
        .map(|t| t.tab)
        .ok_or_else(|| fail(NO_TAB))
}

fn precheck(locks: Vec<Lock>, target: Option<Fingerprint>) -> Precheck {
    Precheck {
        ok: true,
        warnings: Vec::new(),
        locks,
        sizes: None,
        needs_foreground: false,
        target,
    }
}

/// Opens a page in a new background tab. The address must be the user's own: a page's words or an
/// earlier step's output never choose where Cay goes.
pub struct Open;

/// The address to open, or why not. A bare `github.com` means https.
fn address(args: &Args) -> Result<String, SkillError> {
    if !args.provenance_ok_for_send("url") {
        return Err(fail("I only open addresses you give me."));
    }
    let raw = args.text("url").unwrap_or_default().trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(fail(NOT_ADDRESS));
    }
    let url = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let (scheme, rest) = url.split_once("://").ok_or_else(|| fail(NOT_ADDRESS))?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(fail(NOT_ADDRESS));
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.contains('@') || !host.contains('.') || host.starts_with('.') || host.ends_with('.') {
        return Err(fail(NOT_ADDRESS));
    }
    Ok(url)
}

impl Skill for Open {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/web.open.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        address(args)?;
        ext(ctx)?;
        // A new background tab touches no page and no input (docs/protocol.md).
        Ok(precheck(Vec::new(), None))
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let url = address(args)?;
        Ok(Preview {
            title: UserText(format!("Open {url}")),
            lines: vec![PreviewLine::Kv("Page".into(), url)],
            full_text: None,
            target: None,
            class: ActionClass::Navigate,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let url = address(args)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let tab = ext(ctx)?.tabs_open(&url, true)?;
        Ok(Outcome {
            summary: UserText(format!("Opened {url} in a background tab")),
            output: Some(tab.0.to_string()),
            undo: None,
            verify_hint: Some(tab.0.to_string()),
        })
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let want = out.verify_hint.as_deref().and_then(|t| t.parse().ok());
        let there = ext(ctx)?
            .tabs_list(None, false)?
            .iter()
            .any(|t| Some(t.tab.0) == want);
        Ok(if there {
            Verified::Yes
        } else {
            Verified::No(UserText("The tab didn't open.".into()))
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

/// Reads a page's element list: the tab an earlier step opened, else the one in front. Its output
/// reaches later steps labelled as that line's, so it never passes as the user's words.
pub struct PageRead;

fn read_target(args: &Args, ctx: &Ctx) -> Result<TabId, SkillError> {
    let ext = ext(ctx)?;
    match args.get("tab") {
        None => active_tab(ext),
        Some(a) => match (a.value(), a.prov()) {
            (ArgValue::Text(t), ArgProvenance::Ref { .. }) => {
                t.parse().map(TabId).map_err(|_| fail(NO_TAB))
            }
            _ => Err(fail(NO_TAB)),
        },
    }
}

impl Skill for PageRead {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/page.read.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let tab = read_target(args, ctx)?;
        Ok(precheck(vec![tab_lock(ctx, tab)?], None))
    }

    fn preview(&self, _: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        Ok(Preview {
            title: UserText("Read this page".into()),
            lines: Vec::new(),
            full_text: None,
            target: None,
            class: ActionClass::Navigate,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let tab = read_target(args, ctx)?;
        must_hold(ctx, tab)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let list = read_list(ext(ctx)?, tab)?;
        Ok(Outcome {
            summary: UserText(format!("Read {} controls on the page", list.elems.len())),
            output: Some(list.render()),
            undo: None,
            verify_hint: None,
        })
    }

    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(Verified::Yes)
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

/// One re-read with half as many elements if the reply was too large.
fn read_list(ext: &dyn ExtensionApi, tab: TabId) -> Result<ElementList, SkillError> {
    match ext.page_read(tab, &READ) {
        Err(ExtError::Code(ExtErrorCode::TooLarge)) => Ok(ext.page_read(
            tab,
            &ReadReq {
                max_elems: READ.max_elems / 2,
                ..READ
            },
        )?),
        other => Ok(other?),
    }
}

/// Clicks an element of the tab in front, by its id in the list the command was given against.
/// Never run with the list changed; a side effect, so never retried.
pub struct PageClick;

/// The element argument: one the router took from a list, whose names the page wrote.
fn target(args: &Args) -> Result<(ElemId, ListVersion), SkillError> {
    match args.get("target").map(|a| (a.value(), a.prov())) {
        Some((ArgValue::Elem(id, v), ArgProvenance::AppList { .. })) => Ok((*id, *v)),
        _ => Err(fail("Which one?")),
    }
}

/// The element as the page shows it now, at the version the command saw.
fn live_element(args: &Args, ctx: &Ctx) -> Result<(TabId, ListVersion, Element), SkillError> {
    let (id, version) = target(args)?;
    let ext = ext(ctx)?;
    let tab = active_tab(ext)?;
    let list = read_list(ext, tab)?;
    if list.version != version {
        return Err(fail(CHANGED));
    }
    let elem = list.elems.into_iter().find(|e| e.id == id);
    Ok((tab, version, elem.ok_or_else(|| fail(CHANGED))?))
}

/// The class a click needs at least. The executor's own class for this skill starts at `Unknown`,
/// so every click waits for "yes"; a send verb is raised to a send, which this skill's card cannot
/// satisfy, so it is refused, and pay, buy and login are handed back. A word that appears in the
/// page's name can only raise this.
fn click_class(e: &Element) -> ActionClass {
    let name = e.name.to_lowercase();
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let joined = words.join("");
    if matches!(e.hint, Some(ElemHint::Pay | ElemHint::Password))
        || has(NEVER_VERBS)
        || joined.contains("login")
        || joined.contains("signin")
    {
        ActionClass::Forbidden
    } else if matches!(e.hint, Some(ElemHint::Submit | ElemHint::Compose)) || has(SEND_VERBS) {
        ActionClass::ExternalSend
    } else if has(DESTROY_VERBS) {
        ActionClass::Destructive
    } else {
        ActionClass::Unknown
    }
}

impl Skill for PageClick {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/click.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let (tab, version, elem) = live_element(args, ctx)?;
        let name_hash = ctx.platform.crypto.sha256(&mut elem.name.as_bytes())?;
        let live = Fingerprint::Element {
            id: elem.id,
            version,
            name_hash,
        };
        Ok(precheck(vec![tab_lock(ctx, tab)?], Some(live)))
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let (_, _, elem) = live_element(args, ctx)?;
        Ok(Preview {
            title: UserText(format!("Click this {} on the page", elem.role)),
            lines: vec![PreviewLine::Kv("Name".into(), elem.name.clone())],
            full_text: None,
            target: None,
            class: click_class(&elem),
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (id, version) = target(args)?;
        let ext = ext(ctx)?;
        let tab = active_tab(ext)?;
        must_hold(ctx, tab)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let action = PageAction {
            op: PageOp::Click,
            id,
            arg: None,
        };
        ext.page_act(tab, version, &[action]).map_err(|e| match e {
            ExtError::Code(ExtErrorCode::StaleVersion) => fail(CHANGED),
            other => other.into(),
        })?;
        Ok(Outcome {
            summary: UserText("Clicked it".into()),
            output: None,
            undo: None,
            verify_hint: Some(format!("{} {}", tab.0, version.0)),
        })
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let mut parts = out.verify_hint.as_deref().unwrap_or("").split(' ');
        let tab = parts.next().and_then(|t| t.parse().ok()).map(TabId);
        let before = parts.next().and_then(|v| v.parse().ok()).map(ListVersion);
        let (Some(tab), Some(before)) = (tab, before) else {
            return Err(fail(CHANGED));
        };
        let unsure = || {
            Verified::Unknown(UserText(
                "I clicked, but nothing on the page changed.".into(),
            ))
        };
        match ext(ctx)?.page_read(tab, &READ) {
            Ok(list) if list.version != before => Ok(Verified::Yes),
            Ok(_) => Ok(unsure()),
            // A click that navigated or closed the tab did something.
            Err(ExtError::Code(ExtErrorCode::NoTab | ExtErrorCode::NoPermission)) => {
                Ok(Verified::Yes)
            }
            Err(e) => Err(e.into()),
        }
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
