//! Types commands at a page in a Chrome of its own, through the real rules, executor and gate.
//!
//! `page --url URL --say "find prices on this page" --say "scroll down"` opens the page on a new temporary
//! profile, runs each command in turn, and prints how it ended. Every card is declined, so nothing that
//! needs a "yes" ever happens. It takes the keyboard only while nobody is using it.

use std::fmt::Write as _;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_core::exec::step::CardAnswer;
use cay_core::router::alias::Aliases;
use cay_core::router::l0::{Context, L0Result, Rules, route};
use cay_core::router::normalise::Lexicon;
use cay_core::screen::Screens;
use cay_core::screen::quick::{quick_manifests, quick_skills};
use cay_core::skills::SkillRegistry;
use cay_platform::{A11y, Clipboard, Windows};
use cay_platform_windows::{
    WinA11y, WinClipboard, WinInput, WinWindows, set_dpi_aware, top_windows_of,
};
use cay_skill_api::manifest::ManifestSet;
use cay_skill_api::notes::{SHIPPED_NOTES, parse_notes};
use cay_skill_api::text::{Transcript, Word};

use crate::s28::{Report, find_chrome, focus_ours, own_chrome, run_plan};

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
    let ([url], false) = (&urls[..], says.is_empty()) else {
        return Err("usage: cay-bench page --url URL --say COMMAND [--say COMMAND]...".into());
    };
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
    drop(own);
    clipboard.restore(held).map_err(|e| format!("{e:?}"))?;
    Ok(Report { report: out, pass })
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
