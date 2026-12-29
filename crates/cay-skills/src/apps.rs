//! App skills.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{InstalledApp, LauncherAccount, Platform, PlatformError, ProcInfo, Title};
use cay_skill_api::args::{ArgProvenance, ArgValue, Args, PICKED};
use cay_skill_api::class::ActionClass;
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Choice, ChoiceOption, Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError,
    UndoRecord, Verified,
};
use cay_skill_api::text::UserText;
use cay_skill_api::trail;

use crate::names;

/// How often `verify` looks at the process list.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// How long a launcher's game is looked for. Most take longer to start than anyone should wait to hear so.
const GAME_SHOWS: Duration = Duration::from_secs(2);
/// How long the list is taken to hold every app there is (est.).
const FRESH: Duration = Duration::from_secs(60);

/// One thing that can be opened: an entry of the system's app list, or a title a launcher installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    App(InstalledApp),
    Title(Title),
}

impl Found {
    pub fn name(&self) -> &str {
        match self {
            Found::App(a) => &a.name,
            Found::Title(t) => &t.name,
        }
    }

    /// Whether this process is it running.
    pub fn runs_as(&self, p: &ProcInfo) -> bool {
        match self {
            Found::App(app) if store_app(&app.id, &p.exe) => true,
            Found::App(InstalledApp { exe: Some(exe), .. }) => {
                p.exe.as_os_str().eq_ignore_ascii_case(exe.as_os_str())
            }
            // The OS gave no path. "Google Chrome" runs as chrome.exe and is listed as "Chrome".
            Found::App(app) => p.exe.file_stem().is_some_and(|s| {
                let (stem, name) = (s.to_string_lossy().to_lowercase(), app.name.to_lowercase());
                stem == name
                    || stem == app.id.to_lowercase()
                    || name.split_whitespace().any(|word| word == stem)
            }),
            // A launcher that gave no folder still names the one it made after the title.
            Found::Title(t) if t.folder.as_os_str().is_empty() => {
                p.exe.parent().is_some_and(|dir| {
                    dir.components().any(|c| {
                        let part = c.as_os_str().to_string_lossy();
                        part.contains(' ') && names::holds(&t.name, &part)
                    })
                })
            }
            Found::Title(t) => inside(&p.exe, &t.folder),
        }
    }
}

/// Whether `exe` belongs to the Store app `id` names. "Maker.App_hash!App" runs from a folder such as
/// "Maker.App_2.1.0.0_x64__hash", under a program name that may be anything.
fn store_app(id: &str, exe: &Path) -> bool {
    let Some((name, hash)) = id
        .split_once('!')
        .and_then(|(family, _)| family.rsplit_once('_'))
    else {
        return false;
    };
    exe.parent().is_some_and(|dir| {
        dir.components().any(|c| {
            let part = c.as_os_str().to_string_lossy();
            part.split_once('_').is_some_and(|(n, rest)| {
                n.eq_ignore_ascii_case(name)
                    && rest
                        .rsplit_once('_')
                        .is_some_and(|(_, h)| h.eq_ignore_ascii_case(hash))
            })
        })
    })
}

/// Whether `exe` is under `folder`, in any case.
pub fn inside(exe: &Path, folder: &Path) -> bool {
    let mut parts = exe.components();
    let mut any = false;
    folder.components().all(|f| {
        any = true;
        parts
            .next()
            .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(f.as_os_str()))
    }) && any
}

/// Everything that can be opened on this PC, by name. Reading it takes over half a second, so it is kept,
/// and read again only when a name misses it: an old list for any name, and a newer one only for a name the
/// user asked to open, once for each command.
#[derive(Default)]
pub struct Catalogue {
    list: Mutex<List>,
    /// Held during a read, so that nobody else begins one and the old list can still be looked at.
    reading: Mutex<()>,
}

#[derive(Default)]
struct List {
    all: Vec<Found>,
    /// When the read of it began. `None`: it was never read.
    since: Option<Instant>,
    /// When the user began the command that is under way.
    asked: Option<Instant>,
}

impl List {
    fn is_fresh(&self) -> bool {
        self.since.is_some_and(|at| at.elapsed() < FRESH)
    }
}

impl Catalogue {
    fn read(p: &Platform) -> Result<Vec<Found>, PlatformError> {
        // A launcher that fails leaves the system's own list.
        let titles = p.launchers.titles().unwrap_or_default();
        let mut apps = p.shell.installed_apps()?;
        // A game's shortcut opens the same title with no say in the account.
        apps.retain(|a| !titles.iter().any(|t| names::same(&t.name, &a.name)));
        let titles = titles.into_iter().map(Found::Title);
        Ok(apps.into_iter().map(Found::App).chain(titles).collect())
    }

    fn list(&self) -> MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The user begins to ask for something: a list that is old by now is read again meanwhile.
    pub fn get_ready(self: &Arc<Self>, p: &Arc<Platform>) {
        if self.list().is_fresh() || self.is_reading() {
            return;
        }
        let (apps, p) = (Arc::clone(self), Arc::clone(p));
        // One that fails is tried again by whoever misses a name.
        let _ = thread::Builder::new()
            .name("apps".into())
            .spawn(move || apps.renew(&p, List::is_fresh));
    }

    /// The user began this command at `at`: an app that was there by then is found when they ask to open it.
    pub fn asked(&self, at: Instant) {
        self.list().asked = Some(at.min(Instant::now()));
    }

    fn is_reading(&self) -> bool {
        matches!(self.reading.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// Reads the list again, unless the one another read has left by then will do.
    fn renew(&self, p: &Platform, will_do: impl Fn(&List) -> bool) -> Result<(), PlatformError> {
        let _one = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        if will_do(&self.list()) {
            return Ok(());
        }
        let since = Instant::now();
        let all = Self::read(p)?;
        trail::note("apps.read", || {
            format!("{} in {} ms", all.len(), since.elapsed().as_millis())
        });
        let mut list = self.list();
        (list.all, list.since) = (all, Some(since));
        Ok(())
    }

    /// Everything the name fits, where a line only may hold an app's name. It waits for a read only when
    /// the list is old and nobody is reading it.
    pub fn find(&self, name: &str, p: &Platform) -> Result<Vec<Found>, PlatformError> {
        let old_will_do = |l: &List| l.since.is_some() && self.is_reading();
        let hits = {
            let list = self.list();
            let hits = matching(&list.all, name);
            (!hits.is_empty() || list.is_fresh() || old_will_do(&list)).then_some(hits)
        };
        if let Some(hits) = hits {
            return Ok(hits);
        }
        self.renew(p, List::is_fresh)?;
        Ok(matching(&self.list().all, name))
    }

    /// Everything the name fits, where the user asked to open it: they may have installed it a moment ago.
    pub fn find_to_open(&self, name: &str, p: &Platform) -> Result<Vec<Found>, PlatformError> {
        let will_do = |l: &List| l.is_fresh() && l.since >= l.asked;
        let hits = matching(&self.list().all, name);
        if !hits.is_empty() {
            return Ok(hits);
        }
        self.renew(p, will_do)?;
        Ok(matching(&self.list().all, name))
    }
}

impl Catalogue {
    /// What the name is likely a mishearing of, for a step that does no harm if it isn't. The caller has
    /// looked for the name itself.
    fn near(&self, name: &str) -> Vec<Found> {
        let fits = |f: &&Found| names::near(f.name(), name) && !names::holds(f.name(), "uninstall");
        let hits = self.list().all.iter().filter(fits).cloned().collect();
        trail::note("launch.near", || format!("{name}: {hits:?}"));
        hits
    }

    /// The one thing a launch of these words opens, once any question is answered.
    pub fn opened(&self, asked: &str, p: &Platform) -> Option<Found> {
        self.find_to_open(asked, p).ok()?;
        self.fits(asked, p)?.into_iter().next()
    }

    /// What these words name, if that is one thing only.
    pub fn only_one(&self, asked: &str, p: &Platform) -> Option<Found> {
        let mut hits = self.fits(asked, p)?;
        (hits.len() == 1).then(|| hits.remove(0))
    }

    fn fits(&self, asked: &str, p: &Platform) -> Option<Vec<Found>> {
        let hits = self.find(asked, p).ok()?;
        if hits.is_empty() {
            let name = split_account(asked).map(|(name, _)| self.find(name, p));
            return match name {
                Some(hits) => hits.ok(),
                None => Some(self.near(asked)),
            };
        }
        Some(hits)
    }
}

/// Opens an installed app or game, on the account asked for where its launcher has several. The name is
/// only ever looked up in the installed lists, so no text can become a path, a URL or a command.
#[derive(Default)]
pub struct Launch {
    apps: Arc<Catalogue>,
}

impl Launch {
    pub fn new(apps: Arc<Catalogue>) -> Launch {
        Launch { apps }
    }
}

fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

/// The name asked for, if the user gave it: their words, an alias, a fact, their own trigger or their
/// pick. A page, a list or an earlier line's output never chooses what opens.
fn wanted(args: &Args, ctx: &Ctx) -> Result<String, SkillError> {
    let arg = args
        .get("app")
        .ok_or_else(|| fail("Which app should I open?".into()))?;
    match arg.prov() {
        ArgProvenance::Transcript(_)
        | ArgProvenance::Alias(_)
        | ArgProvenance::Memory { .. }
        | ArgProvenance::Manifest
        | ArgProvenance::Trigger(_) => {}
        ArgProvenance::AppList { list } if **list == *PICKED => {}
        ArgProvenance::Ref { .. } | ArgProvenance::Page | ArgProvenance::AppList { .. } => {
            return Err(fail("I can only open an app you named.".into()));
        }
    }
    match arg.value() {
        ArgValue::Alias(id, shown) => ctx
            .memory
            .aliases("app")
            .into_iter()
            .find(|(row, _, _, negative)| row == id && !negative)
            .map(|(_, _, target, _)| target)
            .ok_or_else(|| fail(format!("I don't know which app {shown} is."))),
        // "launch editor", where the user said what "editor" is.
        ArgValue::Text(t) => Ok(ctx
            .memory
            .aliases("app")
            .into_iter()
            .find(|(_, spoken, _, negative)| !negative && spoken.to_lowercase() == t.to_lowercase())
            .map_or_else(|| t.clone(), |(_, _, target, _)| target)),
        _ => Err(fail("Which app should I open?".into())),
    }
}

/// Exact name first, then a name holding every word asked for. An uninstaller in the list opens only
/// when its own word is asked for, since a launch shows no card.
fn matching(all: &[Found], wanted: &str) -> Vec<Found> {
    let lower = wanted.to_lowercase();
    let tries: [&dyn Fn(&str) -> bool; 2] = [&|name| name.to_lowercase() == lower, &|name| {
        names::same(name, wanted)
    }];
    for exact in tries {
        let hits: Vec<Found> = all.iter().filter(|a| exact(a.name())).cloned().collect();
        if !hits.is_empty() {
            return hits;
        }
    }
    let removes = |name: &str| names::holds(name, "uninstall");
    all.iter()
        .filter(|a| names::holds(a.name(), wanted) && (removes(wanted) || !removes(a.name())))
        .cloned()
        .collect()
}

/// The one installed app these words name, by the name Windows has for it.
pub(crate) fn only(name: &str, ctx: &Ctx) -> Result<Option<String>, SkillError> {
    let apps = Catalogue::read(ctx.platform)?;
    Ok(match &matching(&apps, name)[..] {
        [one] => Some(one.name().to_string()),
        _ => None,
    })
}

/// "Hades on my work account" is a name, then which account or launcher. `None` when it says no such
/// thing.
fn split_account(asked: &str) -> Option<(&str, &str)> {
    const BETWEEN: [&str; 6] = [" but not ", " not ", " on ", " with ", " using ", " from "];
    let lower = asked.to_lowercase();
    if lower.len() != asked.len() {
        return None;
    }
    let (at, word) = BETWEEN
        .iter()
        .filter_map(|w| Some((lower.find(w)?, w)))
        .min_by_key(|(at, _)| *at)?;
    // "not" is part of what it says about the account.
    let keep = if word.contains("not") {
        word.len() - 4
    } else {
        word.len()
    };
    Some((asked[..at].trim(), asked[at + keep..].trim()))
}

fn shown(a: &LauncherAccount) -> String {
    a.names.first().cloned().unwrap_or_default()
}

/// What to open, and the account to open it on where its launcher has several.
struct Picked {
    found: Found,
    account: Option<LauncherAccount>,
}

impl Launch {
    fn find(&self, args: &Args, ctx: &Ctx) -> Result<Picked, SkillError> {
        let asked = wanted(args, ctx)?;
        let mut hits = self.apps.find_to_open(&asked, ctx.platform)?;
        let mut hint = None;
        if hits.is_empty()
            && let Some((name, rest)) = split_account(&asked)
        {
            hits = self.apps.find_to_open(name, ctx.platform)?;
            let from = |f: &Found| matches!(f, Found::Title(t) if names::holds(&t.launcher, rest));
            if hits.iter().any(from) {
                hits.retain(from);
            } else {
                hint = Some(rest);
            }
        }
        if hits.is_empty() {
            hits = self.apps.near(&asked);
        }
        let found = match &hits[..] {
            [one] => one.clone(),
            [] => return Err(fail(format!("I can't find an app called {asked}."))),
            many if many.len() > MOST_OPTIONS => {
                return Err(fail(format!(
                    "Too many apps are called {asked}. Say more of the name."
                )));
            }
            many => {
                let options = many.iter().map(|f| {
                    let name = f.name();
                    let twin = many.iter().filter(|o| names::same(o.name(), name)).count() > 1;
                    let (shown, value) = match (f, hint) {
                        (Found::Title(t), _) if twin => (
                            format!("{name} ({})", t.launcher),
                            format!("{name} from {}", t.launcher),
                        ),
                        (_, Some(h)) => (name.into(), format!("{name} {}", with_word(h))),
                        _ => (name.into(), name.into()),
                    };
                    ChoiceOption {
                        names: vec![shown.clone()],
                        shown,
                        value,
                    }
                });
                return Err(choose("Which one?".into(), "app", options.collect()));
            }
        };
        let account = match &found {
            Found::Title(t) => self.account(args, hint, t, ctx)?,
            // Only a launcher's title has accounts Cay can choose between.
            Found::App(_) if hint.is_some() => {
                return Err(fail(format!(
                    "I can't choose an account for {}.",
                    found.name()
                )));
            }
            Found::App(_) => None,
        };
        Ok(Picked { found, account })
    }

    fn account(
        &self,
        args: &Args,
        hint: Option<&str>,
        t: &Title,
        ctx: &Ctx,
    ) -> Result<Option<LauncherAccount>, SkillError> {
        let mut all = ctx.platform.launchers.accounts(&t.launcher)?;
        if let Some(id) = args.text("account") {
            let one = all.into_iter().find(|a| a.id == id);
            return one
                .map(Some)
                .ok_or_else(|| fail(format!("That {} account is gone.", t.launcher)));
        }
        if all.len() < 2 && hint.is_none() {
            return Ok(None);
        }
        all.sort_by_key(|a| !a.current);
        all.truncate(MOST_OPTIONS);
        let names: Vec<Vec<String>> = all.iter().map(|a| a.names.clone()).collect();
        if let Some(i) = hint.and_then(|h| names::pick(h, &names)) {
            return Ok(Some(all.swap_remove(i)));
        }
        if all.is_empty() {
            return Err(fail(format!("I can't see any {} accounts.", t.launcher)));
        }
        let options = all.iter().map(|a| ChoiceOption {
            shown: if a.current {
                format!("{} (signed in now)", shown(a))
            } else {
                shown(a)
            },
            names: a.names.clone(),
            value: a.id.clone(),
        });
        let question = format!("Which {} account for {}?", t.launcher, t.name);
        Err(choose(question, "account", options.collect()))
    }
}

/// The most options a question shows.
const MOST_OPTIONS: usize = 6;

/// What joins a name and what was said about its account, so `split_account` reads it back.
fn with_word(hint: &str) -> String {
    if hint.to_lowercase().starts_with("not ") {
        hint.into()
    } else {
        format!("on {hint}")
    }
}

fn choose(question: String, arg: &'static str, options: Vec<ChoiceOption>) -> SkillError {
    SkillError::Choose(Box::new(Choice {
        question: UserText(question),
        arg,
        options,
    }))
}

impl Skill for Launch {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/app.launch.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let picked = self.find(args, ctx)?;
        // A launcher brings its title forward itself, long after this step, and an account switch is
        // too long to hold the keyboard for.
        let front = matches!(picked.found, Found::App(_));
        Ok(Precheck {
            looked_at: None,
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: if front { vec![Lock::Input] } else { Vec::new() },
            sizes: None,
            needs_foreground: front,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let Picked { found, account } = self.find(args, ctx)?;
        let name = found.name().to_owned();
        let title = match &account {
            Some(a) => format!("Open {name} as {}", shown(a)),
            None => format!("Open {name}"),
        };
        let mut lines = vec![PreviewLine::Kv("App".into(), name)];
        lines.extend(account.map(|a| PreviewLine::Kv("Account".into(), shown(&a))));
        Ok(Preview {
            title: UserText(title),
            lines,
            full_text: None,
            target: None,
            class: ActionClass::Navigate,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let Picked { found, account } = self.find(args, ctx)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        trail::note("launch", || format!("{found:?}"));
        match &found {
            Found::App(app) => ctx.platform.shell.launch_app(app)?,
            Found::Title(t) => {
                if let Some(a) = account.filter(|a| !a.current) {
                    let mut stop = || ctx.cancel.is_cancelled() || Instant::now() >= ctx.deadline;
                    let used = ctx
                        .platform
                        .launchers
                        .use_account(&t.launcher, &a.id, &mut stop);
                    used.map_err(|e| switch_failed(e, &t.launcher, &shown(&a), ctx))?;
                }
                ctx.platform.launchers.start(t)?;
            }
        }
        Ok(Outcome {
            summary: UserText(format!("Opened {}", found.name())),
            output: None,
            undo: None,
            verify_hint: Some(found.name().into()),
        })
    }

    /// An app takes a moment to appear, and some run under another process's name; that is said, and
    /// never treated as a failure of a launch the system accepted.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let name = out.verify_hint.clone().unwrap_or_default();
        let found = self.apps.find(&name, ctx.platform)?.into_iter().next();
        if let Some(found) = &found {
            let end = match found {
                Found::Title(_) => ctx.deadline.min(Instant::now() + GAME_SHOWS),
                Found::App(_) => ctx.deadline,
            };
            while Instant::now() < end {
                if ctx.cancel.is_cancelled() {
                    return Err(SkillError::Cancelled);
                }
                let procs = ctx.platform.processes.enumerate()?;
                if procs.iter().any(|p| found.runs_as(p)) {
                    trail::note("launch.seen", || name.clone());
                    return Ok(Verified::Yes);
                }
                thread::sleep(LOOK_EVERY);
            }
        }
        trail::note("launch.unseen", || name.clone());
        Ok(Verified::Unknown(UserText(match found {
            Some(Found::Title(t)) => {
                format!(
                    "I asked {} to open {name}. It may take a moment.",
                    t.launcher
                )
            }
            _ => format!("I asked Windows to open {name}, but I can't see it running yet."),
        })))
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Err(fail("Opening an app has no undo.".into()))
    }
}

fn switch_failed(e: PlatformError, launcher: &str, account: &str, ctx: &Ctx) -> SkillError {
    match e {
        PlatformError::Cancelled if ctx.cancel.is_cancelled() => SkillError::Cancelled,
        PlatformError::Busy => fail(format!(
            "{launcher} is still busy or running a game, so I didn't switch accounts. Close it and ask again."
        )),
        _ => fail(format!(
            "{launcher} didn't sign in to {account}. Switch to it in {launcher}, then ask again."
        )),
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::ProcInfo;

    use super::*;
    use crate::test_support::{World, args, said};

    fn app(name: &str, exe: Option<&str>) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            id: format!("id-{name}"),
            exe: exe.map(Into::into),
        }
    }

    fn world(apps: Vec<InstalledApp>) -> World {
        let w = World::new();
        w.fakes.shell.state().apps = apps;
        w
    }

    fn named(name: &str) -> Args {
        args(vec![("app", ArgValue::Text(name.into()), said())])
    }

    fn opened(w: &World) -> Vec<String> {
        w.fakes.shell.log.calls()
    }

    fn err(e: SkillError) -> String {
        match e {
            SkillError::Precondition(u) => u.0,
            SkillError::Choose(c) => c.question.0,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_manifest_is_app_launch() {
        assert_eq!(&*Launch::default().manifest().id.0, "app.launch");
    }

    #[test]
    fn check_and_preview_change_nothing_and_ask_for_input() {
        let w = world(vec![app("Notepad", None)]);
        let s = Launch::default();
        let c = s.check(&named("notepad"), &w.ctx()).unwrap();
        assert_eq!(c.locks, [Lock::Input]);
        assert!(c.needs_foreground);
        let p = s.preview(&named("notepad"), &w.ctx()).unwrap();
        assert_eq!(p.title, UserText("Open Notepad".into()));
        assert_eq!(p.class, ActionClass::Navigate);
        assert!(opened(&w).is_empty());
    }

    #[test]
    fn run_starts_the_app_by_its_list_entry() {
        let w = world(vec![app("Notepad", None), app("Paint", None)]);
        Launch::default().run(&named("Notepad"), &w.ctx()).unwrap();
        assert_eq!(opened(&w).len(), 1);
        assert!(opened(&w)[0].contains("id-Notepad"), "{:?}", opened(&w));
    }

    #[test]
    fn an_exact_name_beats_one_that_only_holds_the_word() {
        let w = world(vec![app("Notepad++", None), app("Notepad", None)]);
        let s = Launch::default();
        s.run(&named("notepad"), &w.ctx()).unwrap();
        assert!(opened(&w)[0].contains("id-Notepad\""), "{:?}", opened(&w));
    }

    #[test]
    fn a_word_of_the_name_finds_the_app() {
        let w = world(vec![app("Microsoft Word", None), app("Paint", None)]);
        Launch::default().run(&named("word"), &w.ctx()).unwrap();
        assert!(opened(&w)[0].contains("Microsoft Word"));
    }

    #[test]
    fn a_word_of_an_uninstallers_name_does_not_open_it() {
        let w = world(vec![app("Uninstall Foo", None)]);
        let s = Launch::default();
        assert!(err(s.run(&named("foo"), &w.ctx()).unwrap_err()).contains("can't find"));
        assert!(opened(&w).is_empty());
        s.run(&named("uninstall foo"), &w.ctx()).unwrap();
        assert_eq!(opened(&w).len(), 1);
    }

    #[test]
    fn a_misheard_name_opens_the_app_it_is_near() {
        let w = world(vec![app("Google Chrome", None), app("Notepad", None)]);
        let s = Launch::default();
        for (said, name) in [("pincrome", "Google Chrome"), ("pannotepad", "Notepad")] {
            s.run(&named(said), &w.ctx()).unwrap();
            assert!(opened(&w).last().unwrap().contains(name), "{said}");
        }
        assert!(err(s.run(&named("pin"), &w.ctx()).unwrap_err()).contains("can't find"));
    }

    #[test]
    fn a_store_app_is_known_by_its_package() {
        let mut a = app("Chatty", None);
        a.id = "1234A.ChattyDesktop_cv1g1gvanyjgm!App".into();
        let found = Found::App(a);
        let p = |exe: &str| ProcInfo {
            pid: 7,
            exe: exe.into(),
        };
        let dir =
            "C:/Program Files/WindowsApps/1234A.ChattyDesktop_2.2648.101.0_x64__cv1g1gvanyjgm";
        assert!(found.runs_as(&p(&format!("{dir}/Chatty.Root.exe"))));
        assert!(!found.runs_as(&p(&format!(
            "{}/Chatty.Root.exe",
            dir.replace("Chatty", "Other")
        ))));
        assert!(!found.runs_as(&p("C:/Apps/Chatty.Root.exe")));
    }

    #[test]
    fn part_of_a_word_does_not() {
        let w = world(vec![app("Password Safe", None)]);
        let e = Launch::default().run(&named("word"), &w.ctx()).unwrap_err();
        assert!(err(e).contains("can't find"));
    }

    #[test]
    fn two_matches_ask_and_open_nothing() {
        let w = world(vec![app("Google Chrome", None), app("Chrome Apps", None)]);
        let e = Launch::default()
            .run(&named("chrome"), &w.ctx())
            .unwrap_err();
        assert!(err(e).starts_with("Which one"));
        assert!(opened(&w).is_empty());
    }

    #[test]
    fn a_path_or_url_is_only_a_name_and_finds_nothing() {
        let w = world(vec![app("Notepad", None)]);
        for bad in [
            "C:\\Windows\\evil.bat",
            "https://example.com",
            "cmd /c del x",
        ] {
            let e = Launch::default().run(&named(bad), &w.ctx()).unwrap_err();
            assert!(err(e).contains("can't find"), "{bad}");
        }
        assert!(opened(&w).is_empty());
    }

    #[test]
    fn a_name_from_a_page_or_an_earlier_line_is_refused() {
        let w = world(vec![app("Notepad", None)]);
        for prov in [ArgProvenance::Page, ArgProvenance::Ref { line: 0 }] {
            let a = args(vec![("app", ArgValue::Text("Notepad".into()), prov)]);
            let e = Launch::default().check(&a, &w.ctx()).unwrap_err();
            assert!(err(e).contains("you named"));
        }
    }

    fn reads(w: &World) -> usize {
        w.fakes.shell.state().apps_reads
    }

    #[test]
    fn an_app_installed_a_moment_ago_opens_and_the_list_is_read_once_for_each_command() {
        let w = world(vec![app("Notepad", None)]);
        let apps = Arc::new(Catalogue::default());
        let s = Launch::new(apps.clone());
        s.check(&named("notepad"), &w.ctx()).unwrap();
        s.check(&named("notepad"), &w.ctx()).unwrap();
        assert_eq!(reads(&w), 1);
        w.fakes.shell.state().apps.push(app("Paint", None));
        apps.asked(Instant::now());
        s.check(&named("paint"), &w.ctx()).unwrap();
        assert_eq!(reads(&w), 2);
        // Every look of one command at a name nothing has.
        apps.asked(Instant::now());
        for _ in 0..3 {
            assert!(apps.opened("sesame street", &w.platform).is_none());
            s.check(&named("sesame street"), &w.ctx()).unwrap_err();
        }
        assert_eq!(reads(&w), 3);
    }

    #[test]
    fn a_line_that_only_may_be_an_app_reads_no_list_again_while_it_is_new() {
        let w = world(vec![app("Notepad", None)]);
        let apps = Catalogue::default();
        for line in ["go on", "why there", "notepad"] {
            apps.asked(Instant::now());
            apps.find(line, &w.platform).unwrap();
            assert!(apps.only_one("sesame street", &w.platform).is_none());
        }
        assert_eq!(reads(&w), 1);
        // An old one is read again.
        let old = Instant::now().checked_sub(FRESH);
        apps.list().since = old;
        apps.find("go on", &w.platform).unwrap();
        assert_eq!(reads(&w), 2);
    }

    #[test]
    fn nobody_waits_for_a_read_under_way_but_who_asked_to_open_something() {
        let w = world(vec![app("Notepad", None)]);
        let apps = Catalogue::default();
        apps.find("notepad", &w.platform).unwrap();
        w.fakes.shell.state().apps.push(app("Paint", None));
        apps.list().since = Instant::now().checked_sub(FRESH);
        let read = apps.reading.lock().unwrap();
        // Either would wait for ever if it waited.
        assert!(apps.find("paint", &w.platform).unwrap().is_empty());
        assert_eq!(apps.find("notepad", &w.platform).unwrap().len(), 1);
        drop(read);
        let found = apps.find_to_open("paint", &w.platform).unwrap();
        assert_eq!((found.len(), reads(&w)), (1, 2));
    }

    #[test]
    fn a_command_that_may_come_has_an_old_list_read_and_a_new_one_left() {
        let (platform, fakes) = cay_platform::fakes::platform();
        let p = Arc::new(platform);
        let apps = Arc::new(Catalogue::default());
        apps.get_ready(&p);
        let end = Instant::now() + Duration::from_secs(10);
        while apps.list().since.is_none() && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
        apps.get_ready(&p);
        apps.find("anything", &p).unwrap();
        assert_eq!(fakes.shell.state().apps_reads, 1);
    }

    #[test]
    fn verify_sees_the_process_by_its_exe() {
        let w = world(vec![app("Code", Some("C:/VS/Code.exe"))]);
        let s = Launch::default();
        let out = s.run(&named("code"), &w.ctx()).unwrap();
        w.fakes.processes.state().procs.push(ProcInfo {
            pid: 7,
            exe: "c:/vs/code.exe".into(),
        });
        assert!(matches!(s.verify(&out, &w.ctx()).unwrap(), Verified::Yes));
    }

    #[test]
    fn verify_falls_back_to_the_exe_name_with_no_path_known() {
        let w = world(vec![app("Notepad", None)]);
        let s = Launch::default();
        let out = s.run(&named("notepad"), &w.ctx()).unwrap();
        w.fakes.processes.state().procs.push(ProcInfo {
            pid: 7,
            exe: "C:/Program Files/WindowsApps/x/Notepad.exe".into(),
        });
        assert!(matches!(s.verify(&out, &w.ctx()).unwrap(), Verified::Yes));
    }

    #[test]
    fn verify_sees_an_app_whose_process_is_one_word_of_its_name() {
        let w = world(vec![app("Google Chrome", None)]);
        let s = Launch::default();
        let out = s.run(&named("google chrome"), &w.ctx()).unwrap();
        w.fakes.processes.state().procs.push(ProcInfo {
            pid: 7,
            exe: "C:/Program Files/Google/Chrome/Application/chrome.exe".into(),
        });
        assert!(matches!(s.verify(&out, &w.ctx()).unwrap(), Verified::Yes));
    }

    #[test]
    fn verify_says_when_it_cannot_confirm() {
        let w = world(vec![app("Notepad", None)]);
        let s = Launch::default();
        let out = s.run(&named("notepad"), &w.ctx()).unwrap();
        let mut ctx = w.ctx();
        ctx.deadline = Instant::now();
        assert!(matches!(
            s.verify(&out, &ctx).unwrap(),
            Verified::Unknown(_)
        ));
    }

    #[test]
    fn a_cancelled_run_opens_nothing() {
        let w = world(vec![app("Notepad", None)]);
        w.cancel.cancel();
        let e = Launch::default()
            .run(&named("notepad"), &w.ctx())
            .unwrap_err();
        assert!(matches!(e, SkillError::Cancelled));
        assert!(opened(&w).is_empty());
    }

    #[test]
    fn a_refused_launch_is_an_error() {
        let w = world(vec![app("Notepad", None)]);
        w.fakes
            .shell
            .log
            .fail_next("launch_app", cay_platform::PlatformError::Denied);
        assert!(Launch::default().run(&named("notepad"), &w.ctx()).is_err());
    }

    fn title(name: &str, launcher: &str, folder: &str) -> Title {
        Title {
            name: name.into(),
            id: format!("go-{name}"),
            launcher: launcher.into(),
            folder: folder.into(),
        }
    }

    /// Two accounts, "day" signed in.
    fn games() -> World {
        let w = world(vec![app("Notepad", None), app("Star Farm", None)]);
        let account = |id: &str, names: [&str; 2], current| LauncherAccount {
            id: id.into(),
            names: names.map(String::from).to_vec(),
            current,
        };
        let mut s = w.fakes.launchers.state();
        s.titles = vec![
            title("Star Farm", "Hub", "E:/Games/Star"),
            title("Moon Race", "Other", "E:/Games/Moon"),
        ];
        s.accounts.insert(
            "Hub".into(),
            vec![
                account("1", ["Night", "owl_login"], false),
                account("2", ["Day", "lark_login"], true),
            ],
        );
        drop(s);
        w
    }

    fn started(w: &World) -> Vec<String> {
        w.fakes.launchers.log.calls()
    }

    #[test]
    fn a_title_whose_launcher_has_two_accounts_asks_which_and_runs_with_the_pick() {
        let w = games();
        let s = Launch::default();
        let SkillError::Choose(c) = s.check(&named("star farm"), &w.ctx()).unwrap_err() else {
            panic!("it asks");
        };
        assert_eq!(c.arg, "account");
        assert_eq!(c.question.0, "Which Hub account for Star Farm?");
        let shown: Vec<_> = c.options.iter().map(|o| o.shown.as_str()).collect();
        assert_eq!(shown, ["Day (signed in now)", "Night"]);
        let mut a = named("star farm");
        let pick = ArgProvenance::AppList {
            list: PICKED.into(),
        };
        let value = ArgValue::Text(c.options[1].value.clone());
        a.0.insert(
            "account".into(),
            cay_skill_api::args::Arg::new(value, pick).unwrap(),
        );
        s.run(&a, &w.ctx()).unwrap();
        let calls = started(&w);
        assert!(
            calls[0].contains("use_account") && calls[0].contains('1'),
            "{calls:?}"
        );
        assert!(calls[1].contains("go-Star Farm"), "{calls:?}");
        assert!(opened(&w).is_empty(), "not through its shortcut too");
    }

    #[test]
    fn the_account_can_be_said_with_the_name() {
        for (said, switches) in [
            ("star farm on my night account", true),
            ("star farm not the owl one", false),
            ("star farm but not the day one", true),
            ("star farm with lark", false),
        ] {
            let w = games();
            Launch::default().run(&named(said), &w.ctx()).unwrap();
            assert_eq!(started(&w).len(), 1 + usize::from(switches), "{said}");
        }
    }

    #[test]
    fn one_account_or_none_starts_at_once() {
        let w = games();
        Launch::default()
            .run(&named("moon race"), &w.ctx())
            .unwrap();
        assert_eq!(started(&w).len(), 1);
    }

    #[test]
    fn the_same_title_from_two_launchers_is_told_apart_by_the_launcher() {
        let w = games();
        let twin = title("Star Farm", "Other", "E:/Games/Star2");
        w.fakes.launchers.state().titles.push(twin);
        let e = Launch::default().check(&named("star farm"), &w.ctx());
        assert_eq!(err(e.unwrap_err()), "Which one?");
        Launch::default()
            .run(&named("star farm from other"), &w.ctx())
            .unwrap();
        assert_eq!(started(&w).len(), 1);
    }

    #[test]
    fn a_failed_switch_starts_nothing_and_says_what_to_do() {
        let w = games();
        let log = &w.fakes.launchers.log;
        log.fail_next("use_account", PlatformError::Os(0));
        let e = Launch::default().run(&named("star farm on night"), &w.ctx());
        assert!(err(e.unwrap_err()).contains("Switch to it in Hub"));
        assert!(!started(&w).iter().any(|c| c.contains("go-")));
    }

    #[test]
    fn a_title_is_running_when_anything_in_its_folder_is() {
        let t = Found::Title(title("Star Farm", "Hub", "E:/Games/Star"));
        let p = |exe: &str| ProcInfo {
            pid: 1,
            exe: exe.into(),
        };
        assert!(t.runs_as(&p("e:/games/star/bin/farm.exe")));
        assert!(!t.runs_as(&p("E:/Games/Star2/farm.exe")));
        let unplaced = Found::Title(title("Star Farm Legacy", "Hub", ""));
        assert!(unplaced.runs_as(&p("F:/Lib/Star Farm/farm.exe")));
        assert!(!unplaced.runs_as(&p("F:/Lib/Other/farm.exe")));
    }
}
