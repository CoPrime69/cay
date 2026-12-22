//! Types commands at a page in a Chrome of its own, through the real rules, executor and gate.
//!
//! `page --url URL --say "find prices on this page" --say "scroll down"` opens the page on a new temporary
//! profile, runs each command in turn, and prints how it ended. Every card is declined, so nothing that
//! needs a "yes" ever happens. It takes the keyboard only while nobody is using it.
//!
//! `--planner WHO --goal "tell me the top story"` has that planner work out each goal on the page instead.
//! Goals and what the page shows go to it, so use public pages.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_app::planner::{Choice, Minds};
use cay_core::exec::screen::StepChooser;
use cay_core::exec::step::CardAnswer;
use cay_core::planner::Planner;
use cay_core::router::alias::Aliases;
use cay_core::router::l0::{Context, L0Result, Rules, route};
use cay_core::router::normalise::Lexicon;
use cay_core::sched::TaskKind;
use cay_core::screen::quick::{quick_manifests, quick_skills};
use cay_core::screen::{ScreenStep, Screens};
use cay_core::skills::SkillRegistry;
use cay_platform::{
    A11y, Browser, Clipboard, Icon, IconOf, InstalledApp, Integrity, KnownFolder, NotifState,
    Platform, PlatformError, Shell, WindowId, Windows, is_safe_url,
};
use cay_platform_windows::{
    WinA11y, WinClipboard, WinInput, WinSecrets, WinWindows, set_dpi_aware, top_windows_of,
};
use cay_skill_api::card::Card;
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::notes::{SHIPPED_NOTES, parse_notes};
use cay_skill_api::plan::{Plan, PlanSource};
use cay_skill_api::skill::CancelToken;
use cay_skill_api::text::{Transcript, Word};

use crate::s28::{Ran, Report, find_chrome, focus_ours, own_chrome, run_plan, run_with};

/// How long a page gets to load and settle before the next command.
const SETTLE: Duration = Duration::from_secs(3);

pub fn run(args: &[String]) -> Result<Report, String> {
    set_dpi_aware();
    let values = |name: &str| -> Vec<&String> {
        args.windows(2)
            .filter(|w| w[0] == name)
            .map(|w| &w[1])
            .collect()
    };
    let urls = values("--url");
    let says = values("--say");
    let goals = values("--goal");
    let planner = values("--planner").first().map(|p| Choice::read(p));
    let usage = "usage: cay-bench page --url URL [--say COMMAND]... [--planner WHO --goal GOAL...]";
    let (&[url], Some(planner)) = (&urls[..], planner.map_or(Some(None), |p| p.map(Some))) else {
        return Err(usage.into());
    };
    if goals.is_empty() != planner.is_none() || (says.is_empty() && goals.is_empty()) {
        return Err(usage.into());
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let set = || ManifestSet::new(quick_manifests()).map_err(|e| format!("{e:?}"));
    let lexicon = Lexicon::load(&root.join("evals/lexicon.tsv")).map_err(|e| format!("{e:?}"))?;
    let rules = Rules::new(&set()?, lexicon);
    let aliases = Aliases::new(Vec::new(), rules.lexicon());
    let screens = Screens::new(parse_notes(SHIPPED_NOTES)?, None);
    let reg = SkillRegistry::new(quick_skills(&screens), set()?)
        .map_err(|id| format!("no manifest for {id:?}"))?;

    // "Copy this page" uses the one clipboard there is, so what it held goes back at the end.
    let clipboard = WinClipboard::new();
    let held = clipboard.save().map_err(|e| format!("{e:?}"))?;
    let own = own_chrome(&find_chrome(args)?, url)?;
    let windows = WinWindows::new().map_err(|e| format!("{e:?}"))?;
    let until = Instant::now() + Duration::from_secs(30);
    let window = loop {
        let up = top_windows_of(own.pid())
            .into_iter()
            .find(|w| windows.title(*w).is_ok_and(|t| !t.is_empty()));
        match up {
            Some(w) => break w,
            None if Instant::now() >= until => return Err("no window appeared".into()),
            None => sleep(Duration::from_millis(100)),
        }
    };
    let mut out = format!("{url}\n");
    let mut pass = true;
    if args.iter().any(|a| a == "--dump") {
        sleep(SETTLE);
        let a11y = WinA11y::new();
        let t = Instant::now();
        let mut last = 0;
        while t.elapsed() < Duration::from_secs(8) {
            let asked = Instant::now();
            let all = a11y
                .tree(window, 32, Duration::from_millis(400))
                .map_err(|e| format!("{e:?}"))?;
            if all.len() != last {
                last = all.len();
                let _ = writeln!(
                    out,
                    "  after {} ms: {last} elements in {} ms, page: {}",
                    t.elapsed().as_millis(),
                    asked.elapsed().as_millis(),
                    all.iter().any(|e| e.role == "document")
                );
            }
            sleep(Duration::from_millis(50));
        }
        let all = a11y
            .tree(window, 32, Duration::from_millis(400))
            .map_err(|e| format!("{e:?}"))?;
        for e in &all {
            let name: String = e.name.chars().take(60).collect();
            let _ = writeln!(out, "    {} {name:?} {:?} {:?}", e.role, e.rect, e.value);
        }
        a11y.release();
    }
    for say in says {
        sleep(SETTLE);
        let L0Result::Plan(plan) = route(&transcript(say), &rules, &aliases, &Context::default())
        else {
            let _ = writeln!(out, "  {say}: no rule reads this");
            pass = false;
            continue;
        };
        let own_profile = plan.lines.iter().all(|l| &*l.skill.0 != "browser.open");
        if !own_profile {
            return Err("browser.open would leave this run's own Chrome".into());
        }
        if let Err(why) = focus_ours(&windows, window, &WinInput::new()) {
            let _ = writeln!(out, "  {say}: skipped: {why}");
            pass = false;
            continue;
        }
        let t = Instant::now();
        let r = run_plan(&plan, window, &reg, |_| CardAnswer::Declined)?;
        let _ = writeln!(
            out,
            "  {say}: {:?} in {} ms, card {:?}, verified {:?}, said {:?}",
            r.state,
            t.elapsed().as_millis(),
            r.titles,
            r.verified,
            r.failed
        );
        pass &= r.failed.is_empty();
    }
    if let Some(choice) = planner {
        let platform = Arc::new(build_platform_for_keys());
        let minds = Minds::new(&choice, &platform);
        for goal in goals {
            sleep(SETTLE);
            let t = Instant::now();
            let shell = OwnShell::new(find_chrome(args)?, own.profile());
            let said = transcript(goal);
            let mut p = Planner::new(&*minds.planner, &*minds.checker, &said, CancelToken::new());
            let r = run_goal(goal, window, &windows, shell, &mut p)?;
            let _ = writeln!(
                out,
                "  {goal}: {:?} in {:.1} s, {} steps\n    did {:?}\n    cards {:?}\n    said {:?} {:?}",
                r.state,
                t.elapsed().as_secs_f32(),
                r.did.len(),
                r.did,
                r.titles,
                r.told,
                r.failed
            );
            pass &= r.failed.is_empty();
        }
    }
    drop(own);
    clipboard.restore(held).map_err(|e| format!("{e:?}"))?;
    Ok(Report { report: out, pass })
}

/// Opens pages in the run's own Chrome and never in the user's. Nothing else of it is real.
pub(crate) struct OwnShell {
    chrome: PathBuf,
    profile: PathBuf,
    rest: Box<dyn Shell>,
}

impl OwnShell {
    pub(crate) fn new(chrome: PathBuf, profile: &Path) -> OwnShell {
        OwnShell {
            chrome,
            profile: profile.to_owned(),
            rest: cay_platform::fakes::platform().0.shell,
        }
    }
}

impl Shell for OwnShell {
    fn open(&self, target: &str) -> Result<(), PlatformError> {
        if !is_safe_url(target) {
            return Err(PlatformError::Denied);
        }
        let mut chrome = Command::new(&self.chrome);
        chrome.arg(format!("--user-data-dir={}", self.profile.display()));
        chrome.arg(target).stderr(Stdio::null());
        chrome.spawn().map(drop).map_err(|_| PlatformError::Denied)
    }
    fn known_folder(&self, k: KnownFolder) -> Result<PathBuf, PlatformError> {
        self.rest.known_folder(k)
    }
    fn integrity_of_foreground(&self) -> Result<Integrity, PlatformError> {
        self.rest.integrity_of_foreground()
    }
    fn notification_state(&self) -> Result<NotifState, PlatformError> {
        self.rest.notification_state()
    }
    fn time_of_day(&self) -> u32 {
        self.rest.time_of_day()
    }
    fn installed_apps(&self) -> Result<Vec<InstalledApp>, PlatformError> {
        self.rest.installed_apps()
    }
    fn launch_app(&self, _: &InstalledApp) -> Result<(), PlatformError> {
        Err(PlatformError::Denied)
    }
    fn open_in_browser(&self, _: Browser, _: &str, _: Option<&str>) -> Result<(), PlatformError> {
        Err(PlatformError::Denied)
    }
    fn icon(&self, of: &IconOf, size: u32) -> Result<Icon, PlatformError> {
        self.rest.icon(of, size)
    }
}

/// Only the saved keys are real: the planners use nothing else of it.
fn build_platform_for_keys() -> Platform {
    let (mut p, _) = cay_platform::fakes::platform();
    p.secrets = Box::new(WinSecrets);
    p
}

pub(crate) fn run_goal(
    goal: &str,
    window: WindowId,
    windows: &WinWindows,
    shell: OwnShell,
    chooser: &mut dyn StepChooser,
) -> Result<Ran, String> {
    focus_ours(windows, window, &WinInput::new())?;
    let screens = Screens::new(parse_notes(SHIPPED_NOTES)?, None);
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../skills");
    let mut set = ManifestSet::load_dir(dir.as_ref()).map_err(|e| format!("{e:?}"))?;
    for m in quick_manifests() {
        set = set.with(m).map_err(|e| format!("{e:?}"))?;
    }
    let mut skills = quick_skills(&screens);
    skills.push(Arc::new(ScreenStep::new(screens.clone())));
    let reg = SkillRegistry::new(skills, set).map_err(|id| format!("no manifest for {id:?}"))?;
    let plan = Plan {
        source: PlanSource::L0,
        transcript: transcript(goal),
        lines: Vec::new(),
        list_version: None,
        wants_draft: false,
    };
    let declined = |_: &Card| CardAnswer::Declined;
    let shell = Some(Box::new(shell) as Box<dyn Shell>);
    run_with(
        &plan,
        window,
        &reg,
        TaskKind::Loop,
        shell,
        declined,
        |exec, run| exec.run_goal(run, &screens, chooser),
    )
}

fn transcript(text: &str) -> Transcript {
    Transcript {
        words: text
            .split_whitespace()
            .map(|w| Word {
                w: w.to_owned(),
                t0: None,
                t1: None,
            })
            .collect(),
        script_share: 1.0,
        utt_id: 1,
    }
}
