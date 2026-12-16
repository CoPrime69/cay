//! Opens a site, or a search, in one of the browser's own profiles. Any site works and none is known here:
//! an address as said, a name the user saved, a bookmark in that profile, else a web search.

use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{Browser, KnownFolder, WindowId};
use cay_skill_api::args::{ArgProvenance, ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;
use cay_skill_api::web;

use super::profiles::{Profile, bookmark, choose, installed};
use super::quick::{BROWSERS, manifest_of};
use super::said;

const LOOK_EVERY: Duration = Duration::from_millis(100);
/// How long a browser that was not running may take to show its window (est.).
const OPENS_WITHIN: Duration = Duration::from_secs(8);

pub(super) struct Open;

/// What `run` will open.
struct Plan {
    title: String,
    /// `None` opens a new window.
    url: Option<String>,
    /// `None` leaves it to the default browser, which uses the profile it used last.
    profile: Option<Profile>,
}

/// An argument the user gave. Nothing a page, a list or an earlier step said may choose an address or
/// go into one: that would let a page send what another one shows.
fn given<'a>(args: &'a Args, name: &str) -> Result<Option<&'a str>, SkillError> {
    let Some(arg) = args.get(name) else {
        return Ok(None);
    };
    match arg.prov() {
        ArgProvenance::Transcript(_)
        | ArgProvenance::Alias(_)
        | ArgProvenance::Memory { .. }
        | ArgProvenance::Manifest
        | ArgProvenance::Trigger(_) => {}
        ArgProvenance::Ref { .. } | ArgProvenance::Page | ArgProvenance::AppList { .. } => {
            return Err(said("I can only open what you named."));
        }
    }
    Ok(match arg.value() {
        ArgValue::Text(t) | ArgValue::Enum(t) => Some(t),
        _ => None,
    })
}

fn saved(ctx: &Ctx, kind: &str, name: &str) -> Option<String> {
    let name = name.to_lowercase();
    let rows = ctx.memory.aliases(kind);
    rows.into_iter()
        .find(|(_, spoken, _, not)| !not && spoken.to_lowercase() == name)
        .map(|(_, _, target, _)| target)
}

fn bookmarks(ctx: &Ctx, p: &Profile) -> Option<String> {
    let local = ctx
        .platform
        .shell
        .known_folder(KnownFolder::LocalAppData)
        .ok()?;
    let dir = match p.browser {
        Browser::Chrome => "Google/Chrome",
        Browser::Edge => "Microsoft/Edge",
    };
    let file: PathBuf = local
        .join(dir)
        .join("User Data")
        .join(&p.folder)
        .join("Bookmarks");
    std::fs::read_to_string(file).ok()
}

/// The address a site's name stands for, if any.
fn find_site(ctx: &Ctx, name: &str, profile: Option<&Profile>) -> Option<String> {
    web::address(name)
        .or_else(|| web::address(&saved(ctx, "site", name)?))
        .or_else(|| bookmark(&bookmarks(ctx, profile?)?, name))
}

fn plan(args: &Args, ctx: &Ctx) -> Result<Plan, SkillError> {
    let site = given(args, "site")?.or(given(args, "address")?);
    let query = given(args, "query")?;
    let browser = match given(args, "browser")? {
        Some("chrome") => Some(Browser::Chrome),
        Some("edge") => Some(Browser::Edge),
        _ => None,
    };
    let account = given(args, "account")?;
    let profile = if account.is_some() || browser.is_some() {
        let all = installed(ctx);
        let email = |who: &str| saved(ctx, "email", who);
        Some(choose(&all, account.unwrap_or_default(), browser, &email)?.clone())
    } else {
        None
    };
    let (what, url) = match (site, query) {
        (None, None) if profile.is_none() => return Err(said("What should I open?")),
        (None, None) => ("Open a new window".to_owned(), None),
        (s, Some(q)) => (
            s.map_or(format!("Search for {q}"), |s| format!("Search {s} for {q}")),
            Some(web::search_url(s, q)),
        ),
        (Some(s), None) => match find_site(ctx, s, profile.as_ref()) {
            Some(url) => (format!("Open {s}"), Some(url)),
            None => (
                format!("Search the web for {s}"),
                Some(web::search_url(None, s)),
            ),
        },
    };
    let title = match &profile {
        Some(p) => format!("{what} as {}", p.label()),
        None => what,
    };
    Ok(Plan {
        title,
        url,
        profile,
    })
}

/// The browser window in front and its title.
fn in_front(ctx: &Ctx) -> Option<(WindowId, String)> {
    let w = ctx.platform.windows.foreground()?;
    let list = ctx.platform.windows.list().ok()?;
    let info = list.iter().find(|i| i.window == w)?;
    BROWSERS.contains(&info.program.as_str()).then(|| {
        let title = ctx.platform.windows.title(w).unwrap_or_default();
        (w, title)
    })
}

fn seen(now: &Option<(WindowId, String)>) -> String {
    now.as_ref()
        .map_or(String::new(), |(w, t)| format!("{} {t}", w.0))
}

impl Skill for Open {
    fn manifest(&self) -> &Manifest {
        manifest_of("browser.open")
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        plan(args, ctx)?;
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            locks: vec![Lock::Input],
            sizes: None,
            needs_foreground: true,
            target: None,
            looked_at: None,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let p = plan(args, ctx)?;
        Ok(Preview {
            lines: vec![PreviewLine::Kv(
                "Page".into(),
                p.url.unwrap_or_else(|| "New window".into()),
            )],
            title: UserText(p.title),
            full_text: None,
            target: None,
            class: ActionClass::Navigate,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let p = plan(args, ctx)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let before = seen(&in_front(ctx));
        let shell = &ctx.platform.shell;
        match (&p.profile, &p.url) {
            (Some(who), url) => shell.open_in_browser(who.browser, &who.folder, url.as_deref())?,
            (None, Some(url)) if cay_platform::is_safe_url(url) => shell.open(url)?,
            (None, _) => return Err(said("That isn't an address I can open.")),
        }
        Ok(Outcome {
            summary: UserText(p.title),
            output: None,
            undo: None,
            verify_hint: Some(before),
        })
    }

    /// A browser came to the front, or the one there shows another page. A page that was open already
    /// looks the same, so that is said and is not a failure.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let before = out.verify_hint.as_deref().unwrap_or_default();
        let until = ctx.deadline.min(Instant::now() + OPENS_WITHIN);
        loop {
            let now = in_front(ctx);
            if now.is_some() && seen(&now) != before {
                return Ok(Verified::Yes);
            }
            if ctx.cancel.is_cancelled() {
                return Err(SkillError::Cancelled);
            }
            if Instant::now() >= until {
                return Ok(Verified::Unknown(UserText(
                    "I asked the browser to open it but can't see it in front.".into(),
                )));
            }
            sleep(LOOK_EVERY);
        }
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Err(said("Opening a page has no undo."))
    }
}
