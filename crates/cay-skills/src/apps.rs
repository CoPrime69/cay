//! App skills.

use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::InstalledApp;
use cay_skill_api::args::{ArgProvenance, ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

/// How often `verify` looks at the process list.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Opens an installed app. The name is only ever looked up in the installed list, so no text can
/// become a path, a URL or a command. The list is kept and read again only when a name misses it, so
/// the re-read under the `input` lock is quick.
#[derive(Default)]
pub struct Launch {
    apps: Mutex<Option<Vec<InstalledApp>>>,
}

fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

/// The name asked for, if the user gave it: their words, an alias, a fact or their own trigger. A
/// page, a list or an earlier line's output never chooses what opens.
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
        ArgValue::Text(t) => Ok(t.clone()),
        _ => Err(fail("Which app should I open?".into())),
    }
}

/// Exact name first, then a name holding every word asked for as a whole word. An uninstaller in the
/// list opens only when its own word is asked for, since a launch shows no card.
fn matching<'a>(apps: &'a [InstalledApp], wanted: &str) -> Vec<&'a InstalledApp> {
    let lower = wanted.to_lowercase();
    let exact: Vec<&InstalledApp> = apps
        .iter()
        .filter(|a| a.name.to_lowercase() == lower)
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let asked: Vec<&str> = lower.split_whitespace().collect();
    if asked.is_empty() {
        return Vec::new();
    }
    apps.iter()
        .filter(|a| {
            let name = a.name.to_lowercase();
            let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).collect();
            let removes = words.contains(&"uninstall") && !asked.contains(&"uninstall");
            !removes && asked.iter().all(|w| words.contains(w))
        })
        .collect()
}

/// The one installed app these words name, by the name Windows has for it.
pub(crate) fn only(name: &str, ctx: &Ctx) -> Result<Option<String>, SkillError> {
    let apps = ctx.platform.shell.installed_apps()?;
    Ok(match matching(&apps, name)[..] {
        [one] => Some(one.name.clone()),
        _ => None,
    })
}

impl Launch {
    fn find(&self, args: &Args, ctx: &Ctx) -> Result<InstalledApp, SkillError> {
        let name = wanted(args, ctx)?;
        let mut cached = self.apps.lock().unwrap_or_else(PoisonError::into_inner);
        let needs_read = cached
            .as_ref()
            .is_none_or(|list| matching(list, &name).is_empty());
        if needs_read {
            *cached = Some(ctx.platform.shell.installed_apps()?);
        }
        let list = cached.as_deref().unwrap_or_default();
        match matching(list, &name)[..] {
            [one] => Ok(one.clone()),
            [] => Err(fail(format!("I can't find an app called {name}."))),
            ref many => {
                let names: Vec<&str> = many.iter().map(|a| a.name.as_str()).collect();
                Err(fail(format!("Which one: {}?", names.join(", "))))
            }
        }
    }
}

fn is_running(app: &InstalledApp, ctx: &Ctx) -> Result<bool, SkillError> {
    let name = app.name.to_lowercase();
    Ok(ctx
        .platform
        .processes
        .enumerate()?
        .iter()
        .any(|p| match &app.exe {
            Some(exe) => p.exe.as_os_str().eq_ignore_ascii_case(exe.as_os_str()),
            // The OS gave no path. "Google Chrome" runs as chrome.exe and is listed as "Chrome".
            None => p.exe.file_stem().is_some_and(|s| {
                let stem = s.to_string_lossy().to_lowercase();
                stem == name
                    || stem == app.id.to_lowercase()
                    || name.split_whitespace().any(|word| word == stem)
            }),
        }))
}

impl Skill for Launch {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/app.launch.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        self.find(args, ctx)?;
        Ok(Precheck {
            looked_at: None,
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: vec![Lock::Input],
            sizes: None,
            needs_foreground: true,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let app = self.find(args, ctx)?;
        Ok(Preview {
            title: UserText(format!("Open {}", app.name)),
            lines: vec![PreviewLine::Kv("App".into(), app.name)],
            full_text: None,
            target: None,
            class: ActionClass::Navigate,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let app = self.find(args, ctx)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        ctx.platform.shell.launch_app(&app)?;
        Ok(Outcome {
            summary: UserText(format!("Opened {}", app.name)),
            output: None,
            undo: None,
            verify_hint: Some(app.name),
        })
    }

    /// An app takes a moment to appear, and some run under another process's name; that is said, and
    /// never treated as a failure of a launch Windows accepted.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let name = out.verify_hint.clone().unwrap_or_default();
        let list = self
            .apps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let app = list
            .unwrap_or_default()
            .into_iter()
            .find(|a| a.name == name);
        if let Some(app) = app {
            while Instant::now() < ctx.deadline {
                if ctx.cancel.is_cancelled() {
                    return Err(SkillError::Cancelled);
                }
                if is_running(&app, ctx)? {
                    return Ok(Verified::Yes);
                }
                thread::sleep(LOOK_EVERY);
            }
        }
        Ok(Verified::Unknown(UserText(format!(
            "I asked Windows to open {name}, but I can't see it running yet."
        ))))
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Err(fail("Opening an app has no undo.".into()))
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

    #[test]
    fn the_list_is_read_once_and_again_only_on_a_miss() {
        let w = world(vec![app("Notepad", None)]);
        let s = Launch::default();
        s.check(&named("notepad"), &w.ctx()).unwrap();
        s.check(&named("notepad"), &w.ctx()).unwrap();
        assert_eq!(w.fakes.shell.state().apps_reads, 1);
        w.fakes.shell.state().apps.push(app("Paint", None));
        s.check(&named("paint"), &w.ctx()).unwrap();
        assert_eq!(w.fakes.shell.state().apps_reads, 2);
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
}
