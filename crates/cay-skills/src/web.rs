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
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use cay_skill_api::ids::{ProfileId, ShortId};
    use cay_skill_api::lock::HeldLocks;
    use cay_skill_api::skill::{TabInfo, TypeMode, VerifyCheck, WaitCond};
    use cay_skill_api::text::{Transcript, Word};

    use super::*;
    use crate::test_support::{World, args, said};

    const TAB: TabId = TabId(5);
    const V: ListVersion = ListVersion(70);

    #[derive(Default)]
    struct FakeExt {
        calls: Mutex<Vec<String>>,
        no_active: bool,
        version: Mutex<u64>,
        elems: Vec<Element>,
        act_error: Option<ExtError>,
        read_error_once: Mutex<Option<ExtError>>,
    }

    impl FakeExt {
        fn with(elems: Vec<Element>) -> FakeExt {
            FakeExt {
                elems,
                version: Mutex::new(V.0),
                ..FakeExt::default()
            }
        }
        fn log(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
        fn acted(&self) -> Vec<String> {
            let calls = self.calls.lock().unwrap();
            calls
                .iter()
                .filter(|c| c.starts_with("act"))
                .cloned()
                .collect()
        }
    }

    impl ExtensionApi for FakeExt {
        fn tabs_list(&self, _: Option<&str>, _: bool) -> Result<Vec<TabInfo>, ExtError> {
            Ok(vec![
                TabInfo {
                    tab: TabId(4),
                    url: "u".into(),
                    title: None,
                    active: false,
                },
                TabInfo {
                    tab: TAB,
                    url: "u".into(),
                    title: None,
                    active: !self.no_active,
                },
            ])
        }
        fn tabs_open(&self, url: &str, background: bool) -> Result<TabId, ExtError> {
            self.log(format!("open {url} {background}"));
            Ok(TAB)
        }
        fn tabs_focus(&self, _: TabId) -> Result<(), ExtError> {
            panic!("no skill here brings a tab forward")
        }
        fn tabs_close(&self, _: TabId) -> Result<(), ExtError> {
            panic!("not used")
        }
        fn page_read(&self, tab: TabId, req: &ReadReq) -> Result<ElementList, ExtError> {
            self.log(format!("read {} {}", tab.0, req.max_elems));
            if let Some(e) = self.read_error_once.lock().unwrap().take() {
                return Err(e);
            }
            Ok(ElementList {
                version: ListVersion(*self.version.lock().unwrap()),
                url: "https://a.example/".into(),
                elems: self.elems.clone(),
            })
        }
        fn page_act(
            &self,
            tab: TabId,
            v: ListVersion,
            a: &[PageAction],
        ) -> Result<ListVersion, ExtError> {
            self.log(format!("act {} {} {:?}", tab.0, v.0, a[0].id));
            if let Some(e) = &self.act_error {
                return Err(e.clone());
            }
            *self.version.lock().unwrap() += 1;
            Ok(ListVersion(v.0 + 1))
        }
        fn page_type(
            &self,
            _: TabId,
            _: ListVersion,
            _: ElemId,
            _: &str,
            _: TypeMode,
        ) -> Result<ListVersion, ExtError> {
            panic!("not used")
        }
        fn page_wait(
            &self,
            _: TabId,
            _: &WaitCond,
            _: Duration,
        ) -> Result<(bool, ListVersion), ExtError> {
            panic!("not used")
        }
        fn page_verify(&self, _: TabId, _: &VerifyCheck) -> Result<(bool, usize), ExtError> {
            panic!("not used")
        }
        fn adapter_run(
            &self,
            _: TabId,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<(String, ListVersion), ExtError> {
            panic!("no skill here runs a site adapter")
        }
        fn perm_request(&self, _: &str) -> Result<(), ExtError> {
            panic!("not used")
        }
    }

    fn id(c: char) -> ElemId {
        ElemId(ShortId::parse(c).unwrap())
    }

    fn el(c: char, role: &str, name: &str, hint: Option<ElemHint>) -> Element {
        Element {
            id: id(c),
            role: role.into(),
            name: name.into(),
            state: None,
            hint,
        }
    }

    fn profile() -> ProfileId {
        ProfileId("Profile 2".into())
    }

    fn tab_held() -> HeldLocks {
        HeldLocks::scheduler_grant(vec![Lock::Tab {
            profile: profile(),
            id: TAB,
        }])
    }

    fn ctx_of<'a>(
        w: &'a World,
        ext: Option<&'a dyn ExtensionApi>,
        locks: &'a HeldLocks,
    ) -> Ctx<'a> {
        let mut ctx = w.ctx();
        ctx.ext = ext;
        ctx.locks = locks;
        ctx.profile = Some(profile());
        ctx
    }

    fn transcript_span() -> cay_skill_api::text::WordSpan {
        let t = Transcript {
            words: vec![Word {
                w: "x".into(),
                t0: None,
                t1: None,
            }],
            script_share: 1.0,
            utt_id: 1,
        };
        t.span(1, 1).unwrap()
    }

    fn url(text: &str, prov: ArgProvenance) -> Args {
        args(vec![("url", ArgValue::Text(text.into()), prov)])
    }

    fn pick(c: char) -> Args {
        args(vec![(
            "target",
            ArgValue::Elem(id(c), V),
            ArgProvenance::AppList {
                list: "elements".into(),
            },
        )])
    }

    fn precondition<T: std::fmt::Debug>(r: Result<T, SkillError>) -> String {
        match r {
            Err(SkillError::Precondition(UserText(t))) => t,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn open_goes_to_the_users_address_in_a_background_tab() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let a = url(
            "github.com/x?y=1",
            ArgProvenance::Transcript(transcript_span()),
        );
        let pre = Open.check(&a, &ctx).unwrap();
        assert!(pre.locks.is_empty());
        assert!(pre.target.is_none());
        assert_eq!(Open.preview(&a, &ctx).unwrap().class, ActionClass::Navigate);
        let out = Open.run(&a, &ctx).unwrap();
        assert_eq!(
            fake.calls.lock().unwrap()[0],
            "open https://github.com/x?y=1 true"
        );
        assert_eq!(out.output.as_deref(), Some("5"));
        assert!(matches!(Open.verify(&out, &ctx), Ok(Verified::Yes)));
    }

    #[test]
    fn open_refuses_an_address_that_is_not_the_users_own() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        for prov in [
            ArgProvenance::Page,
            ArgProvenance::Ref { line: 0 },
            ArgProvenance::AppList {
                list: "elements".into(),
            },
        ] {
            let a = url("evil.example", prov);
            assert_eq!(
                precondition(Open.check(&a, &ctx)),
                "I only open addresses you give me."
            );
            assert!(Open.run(&a, &ctx).is_err());
        }
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn open_refuses_what_is_not_a_web_address() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        for bad in [
            "",
            " ",
            "javascript:alert(1)",
            "file:///C:/x",
            "chrome://settings",
            "ftp://a.example",
            "https://u:p@a.example",
            "u@a.example",
            "youtube",
            "a b.example",
            "https://",
            ".example",
            "a.",
        ] {
            let a = url(bad, said());
            assert_eq!(precondition(Open.check(&a, &ctx)), NOT_ADDRESS, "{bad:?}");
        }
        for good in [
            "a.example",
            "HTTP://a.example/x",
            "https://a.example:8080/x",
        ] {
            assert!(Open.check(&url(good, said()), &ctx).is_ok(), "{good}");
        }
    }

    #[test]
    fn without_chrome_each_skill_says_so() {
        let w = World::new();
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, None, &none);
        assert_eq!(
            precondition(Open.check(&url("a.example", said()), &ctx)),
            NO_CHROME
        );
        assert_eq!(
            precondition(PageRead.check(&Args::default(), &ctx)),
            NO_CHROME
        );
        assert_eq!(precondition(PageClick.check(&pick('a'), &ctx)), NO_CHROME);
    }

    #[test]
    fn read_needs_the_tab_lock_and_gives_the_rendered_list() {
        let w = World::new();
        let fake = FakeExt::with(vec![el('a', "link", "Projects", None)]);
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let a = Args::default();
        let pre = PageRead.check(&a, &ctx).unwrap();
        assert_eq!(
            pre.locks,
            vec![Lock::Tab {
                profile: profile(),
                id: TAB
            }]
        );
        assert!(matches!(
            PageRead.run(&a, &ctx),
            Err(SkillError::Platform(PlatformError::NoLock))
        ));
        let held = tab_held();
        let ctx = ctx_of(&w, Some(&fake), &held);
        let out = PageRead.run(&a, &ctx).unwrap();
        assert_eq!(out.output.as_deref(), Some("a link \"Projects\"\n"));
    }

    #[test]
    fn read_of_an_earlier_steps_tab_takes_only_that_lines_output() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let a = args(vec![(
            "tab",
            ArgValue::Text("9".into()),
            ArgProvenance::Ref { line: 0 },
        )]);
        let want = Lock::Tab {
            profile: profile(),
            id: TabId(9),
        };
        assert_eq!(PageRead.check(&a, &ctx).unwrap().locks, vec![want]);
        let bad = args(vec![("tab", ArgValue::Text("9".into()), said())]);
        assert_eq!(precondition(PageRead.check(&bad, &ctx)), NO_TAB);
        let nan = args(vec![(
            "tab",
            ArgValue::Text("x".into()),
            ArgProvenance::Ref { line: 0 },
        )]);
        assert_eq!(precondition(PageRead.check(&nan, &ctx)), NO_TAB);
    }

    #[test]
    fn a_too_large_reply_is_read_again_with_half_the_elements() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        *fake.read_error_once.lock().unwrap() = Some(ExtError::Code(ExtErrorCode::TooLarge));
        let held = tab_held();
        let ctx = ctx_of(&w, Some(&fake), &held);
        PageRead.run(&Args::default(), &ctx).unwrap();
        assert_eq!(*fake.calls.lock().unwrap(), ["read 5 60", "read 5 30"]);
    }

    #[test]
    fn with_no_tab_in_front_it_says_so() {
        let w = World::new();
        let fake = FakeExt {
            no_active: true,
            ..FakeExt::default()
        };
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        assert_eq!(precondition(PageRead.check(&Args::default(), &ctx)), NO_TAB);
    }

    #[test]
    fn click_reports_the_tab_lock_and_a_live_element_and_acts_only_under_the_lock() {
        let w = World::new();
        let fake = FakeExt::with(vec![el('a', "link", "Projects", None)]);
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let a = pick('a');
        let pre = PageClick.check(&a, &ctx).unwrap();
        assert_eq!(
            pre.locks,
            vec![Lock::Tab {
                profile: profile(),
                id: TAB
            }]
        );
        assert!(matches!(
            pre.target,
            Some(Fingerprint::Element { version: V, .. })
        ));
        assert!(matches!(
            PageClick.run(&a, &ctx),
            Err(SkillError::Platform(PlatformError::NoLock))
        ));
        assert!(fake.acted().is_empty());
        let held = tab_held();
        let ctx = ctx_of(&w, Some(&fake), &held);
        let out = PageClick.run(&a, &ctx).unwrap();
        assert_eq!(fake.acted().len(), 1);
        assert!(matches!(PageClick.verify(&out, &ctx), Ok(Verified::Yes)));
    }

    #[test]
    fn a_click_that_changed_nothing_is_unknown_not_done() {
        let w = World::new();
        let fake = FakeExt::with(Vec::new());
        let held = tab_held();
        let ctx = ctx_of(&w, Some(&fake), &held);
        let out = Outcome {
            summary: UserText("x".into()),
            output: None,
            undo: None,
            verify_hint: Some(format!("{} {}", TAB.0, V.0)),
        };
        assert!(matches!(
            PageClick.verify(&out, &ctx),
            Ok(Verified::Unknown(_))
        ));
    }

    #[test]
    fn a_changed_list_stops_the_click_and_it_is_never_sent_twice() {
        let w = World::new();
        let mut fake = FakeExt::with(vec![el('a', "link", "Projects", None)]);
        *fake.version.lock().unwrap() = V.0 + 1;
        let held = tab_held();
        {
            let ctx = ctx_of(&w, Some(&fake), &held);
            assert_eq!(precondition(PageClick.check(&pick('a'), &ctx)), CHANGED);
            assert_eq!(precondition(PageClick.check(&pick('z'), &ctx)), CHANGED);
        }
        fake.act_error = Some(ExtError::Code(ExtErrorCode::StaleVersion));
        let ctx = ctx_of(&w, Some(&fake), &held);
        assert_eq!(precondition(PageClick.run(&pick('a'), &ctx)), CHANGED);
        assert_eq!(fake.acted().len(), 1);
    }

    #[test]
    fn click_takes_only_an_element_from_a_list() {
        let w = World::new();
        let fake = FakeExt::with(vec![el('a', "link", "x", None)]);
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let bad = [
            args(vec![("target", ArgValue::Text("a".into()), said())]),
            args(vec![("target", ArgValue::Elem(id('a'), V), said())]),
            Args::default(),
        ];
        for a in bad {
            assert_eq!(precondition(PageClick.check(&a, &ctx)), "Which one?");
        }
    }

    #[test]
    fn what_the_page_calls_an_element_can_only_raise_its_class() {
        use ActionClass as C;
        let cases = [
            ("Projects", None, C::Unknown),
            ("Dark mode", None, C::Unknown),
            ("safe", Some(ElemHint::Pay), C::Forbidden),
            ("safe", Some(ElemHint::Password), C::Forbidden),
            ("Buy now", None, C::Forbidden),
            ("pay karo", None, C::Forbidden),
            ("Sign in", None, C::Forbidden),
            ("Log in", None, C::Forbidden),
            ("Send", None, C::ExternalSend),
            ("safe / Send", None, C::ExternalSend),
            ("bhej do", None, C::ExternalSend),
            ("Post comment", None, C::ExternalSend),
            ("Continue", Some(ElemHint::Submit), C::ExternalSend),
            ("Message", Some(ElemHint::Compose), C::ExternalSend),
            ("Delete notes", None, C::Destructive),
            ("hata do", None, C::Destructive),
        ];
        for (name, hint, want) in cases {
            assert_eq!(click_class(&el('a', "button", name, hint)), want, "{name}");
        }
    }

    #[test]
    fn the_preview_carries_the_raised_class_and_shows_the_name() {
        let w = World::new();
        let fake = FakeExt::with(vec![el('a', "button", "Send", None)]);
        let none = HeldLocks::none();
        let ctx = ctx_of(&w, Some(&fake), &none);
        let p = PageClick.preview(&pick('a'), &ctx).unwrap();
        assert_eq!(p.class, ActionClass::ExternalSend);
        assert_eq!(p.lines, vec![PreviewLine::Kv("Name".into(), "Send".into())]);
        assert!(p.full_text.is_none());
    }

    #[test]
    fn a_cancel_stops_each_run_before_it_acts() {
        let w = World::new();
        let fake = FakeExt::with(vec![el('a', "link", "x", None)]);
        let held = tab_held();
        let ctx = ctx_of(&w, Some(&fake), &held);
        ctx.cancel.cancel();
        assert!(matches!(
            Open.run(&url("a.example", said()), &ctx),
            Err(SkillError::Cancelled)
        ));
        assert!(matches!(
            PageRead.run(&Args::default(), &ctx),
            Err(SkillError::Cancelled)
        ));
        assert!(matches!(
            PageClick.run(&pick('a'), &ctx),
            Err(SkillError::Cancelled)
        ));
        assert!(fake.acted().is_empty());
    }

    #[test]
    fn manifests_say_what_the_code_does() {
        assert_eq!(&*Open.manifest().id.0, "web.open");
        assert_eq!(&*PageRead.manifest().id.0, "page.read");
        assert_eq!(&*PageClick.manifest().id.0, "click");
        assert!(!PageClick.manifest().needs_foreground);
    }
}
