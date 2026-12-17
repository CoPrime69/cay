//! Closing apps: each window is asked to close, as its X does, so an app with unsaved work still asks.

use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{Platform, PlatformError, WindowInfo};
use cay_skill_api::args::{ArgProvenance, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use crate::apps::Catalogue;
use crate::names;

pub const CLOSE: &str = "window.close";
/// How long an app gets to close before Cay says it is still open (est.).
const CLOSES: Duration = Duration::from_secs(5);
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Where the name is, in words, in "close <name>" or "<name> band karo".
pub fn parse(text: &str) -> Option<(String, usize, usize)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let bare = |w: &str| w.trim_matches(['.', ',', '!', '?', '"']).to_lowercase();
    let lower: Vec<String> = words.iter().map(|w| bare(w)).collect();
    let all: Vec<&str> = lower.iter().map(String::as_str).collect();
    let (mut from, mut to) = match all[..] {
        ["close" | "quit" | "exit", ..] => (1, all.len()),
        [.., "band", "karo" | "kar"] => (0, all.len() - 2),
        [.., "band", "kar", "do"] => (0, all.len() - 3),
        _ => return None,
    };
    while from < to && matches!(all[from], "the" | "my" | "all" | "down") {
        from += 1;
    }
    while from < to && matches!(all[to - 1], "app" | "window" | "windows" | "please" | "now") {
        to -= 1;
    }
    let name = words[from..to].join(" ");
    let name = name.trim_matches(['.', ',', '!', '?', '"']);
    (!name.is_empty()).then(|| (name.to_owned(), from, to))
}

fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

/// Closes the windows of one app the user named.
#[derive(Default)]
pub struct Close {
    apps: Arc<Catalogue>,
}

impl Close {
    pub fn new(apps: Arc<Catalogue>) -> Close {
        Close { apps }
    }

    /// The open windows of the app of that name. Never by title: a browser's title is only its page's.
    pub fn windows(
        apps: &Catalogue,
        name: &str,
        p: &Platform,
    ) -> Result<Vec<WindowInfo>, SkillError> {
        let found = apps.find(name, p)?;
        let its_own = |w: &WindowInfo| {
            let proc = p.windows.process(w.window);
            proc.is_ok_and(|p| found.iter().any(|f| f.runs_as(&p)))
                || (w.program.len() > 2 && names::holds(&w.program, name))
        };
        let mut all = p.windows.list()?;
        all.retain(|w| w.app.pid != std::process::id() && its_own(w));
        Ok(all)
    }

    fn find(&self, args: &Args, ctx: &Ctx) -> Result<(String, Vec<WindowInfo>), SkillError> {
        let arg = args.get("app");
        if !arg.is_some_and(|a| matches!(a.prov(), ArgProvenance::Transcript(_))) {
            return Err(fail("I only close an app you named.".into()));
        }
        let name = args.text("app").unwrap_or_default().to_owned();
        let all = Self::windows(&self.apps, &name, ctx.platform)?;
        let Some(first) = all.first() else {
            return Err(fail(format!("{name} isn't open.")));
        };
        if all.iter().any(|w| w.program != first.program) {
            return Err(fail(format!(
                "Several open apps are called {name}. Say more of the name."
            )));
        }
        Ok((name, all))
    }
}

impl Skill for Close {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../window.close.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        self.find(args, ctx)?;
        Ok(Precheck {
            looked_at: None,
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: Vec::new(),
            sizes: None,
            needs_foreground: false,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let (name, _) = self.find(args, ctx)?;
        Ok(Preview {
            title: UserText(format!("Close {name}")),
            lines: vec![PreviewLine::Kv("App".into(), name)],
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (name, all) = self.find(args, ctx)?;
        let windows = &ctx.platform.windows;
        for w in &all {
            match windows.close(w.window) {
                // It went with the window before it.
                Ok(()) | Err(PlatformError::NotFound) => {}
                Err(PlatformError::Denied) => {
                    return Err(fail(format!("{name} runs as administrator.")));
                }
                Err(e) => return Err(e.into()),
            }
        }
        let end = ctx.deadline.min(Instant::now() + CLOSES);
        let open = loop {
            let now = windows.list()?;
            let open = all.iter().any(|w| now.iter().any(|n| n.window == w.window));
            if !open || Instant::now() >= end {
                break open;
            }
            if ctx.cancel.is_cancelled() {
                return Err(SkillError::Cancelled);
            }
            thread::sleep(LOOK_EVERY);
        };
        Ok(Outcome {
            summary: UserText(format!("Closed {name}")),
            output: None,
            undo: None,
            verify_hint: open
                .then(|| format!("{name} is still open. It may be asking you something.")),
        })
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(match &out.verify_hint {
            None => Verified::Yes,
            Some(why) => Verified::No(UserText(why.clone())),
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Err(fail("There is nothing to undo.".into()))
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::{AppInstance, ProcInfo, Rect, WindowId};
    use cay_skill_api::args::ArgValue;
    use cay_skill_api::text::{Transcript, Word};

    use super::*;
    use crate::test_support::{World, args, said};

    fn window(w: &World, n: u32, program: &str) {
        let mut s = w.fakes.windows.state();
        let window = WindowId(n.into());
        s.list.push(WindowInfo {
            window,
            app: AppInstance { pid: n, started: 1 },
            program: program.into(),
            rect: Rect::default(),
            on_screen: true,
            terminal: false,
        });
        let exe = format!("C:/{program}.exe").into();
        s.processes.insert(window, ProcInfo { pid: n, exe });
    }

    fn the_app(name: &str) -> Args {
        let word = |w: &str| Word {
            w: w.into(),
            t0: None,
            t1: None,
        };
        let t = Transcript {
            words: name.split_whitespace().map(word).collect(),
            script_share: 1.0,
            utt_id: 0,
        };
        let span = t.span(1, t.words.len() as u16).unwrap();
        let prov = ArgProvenance::Transcript(span);
        args(vec![("app", ArgValue::Text(name.into()), prov)])
    }

    #[test]
    fn the_name_is_read_from_plain_words() {
        for (text, want) in [
            ("close Paint", Some("Paint")),
            ("Close the Music Box app, please", Some("Music Box")),
            ("quit all chrome windows", Some("chrome")),
            ("Word band karo", Some("Word")),
            ("Word band kar do", Some("Word")),
            ("close", None),
            ("close the window", None),
            ("open Paint", None),
        ] {
            let got = parse(text).map(|(name, _, _)| name);
            assert_eq!(got.as_deref(), want, "{text}");
        }
        assert_eq!(
            parse("close the Music Box app").unwrap(),
            ("Music Box".into(), 2, 4)
        );
    }

    #[test]
    fn every_window_of_the_app_closes_and_no_other() {
        let w = World::new();
        window(&w, 1, "painter");
        window(&w, 2, "painter");
        window(&w, 3, "notes");
        let close = Close::default();
        let a = the_app("painter");
        assert!(close.check(&a, &w.ctx()).is_ok());
        let out = close.run(&a, &w.ctx()).unwrap();
        assert!(matches!(close.verify(&out, &w.ctx()), Ok(Verified::Yes)));
        let left = w.fakes.windows.state().list.clone();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].program, "notes");
        assert!(close.check(&a, &w.ctx()).is_err());
    }

    #[test]
    fn an_app_that_stays_is_not_called_closed() {
        let w = World::new();
        window(&w, 1, "painter");
        w.fakes.windows.state().stubborn = vec![WindowId(1)];
        let close = Close::default();
        let mut ctx = w.ctx();
        ctx.deadline = Instant::now();
        let out = close.run(&the_app("painter"), &ctx).unwrap();
        assert!(matches!(close.verify(&out, &ctx), Ok(Verified::No(_))));
    }

    #[test]
    fn a_name_two_open_apps_share_closes_neither() {
        let w = World::new();
        window(&w, 1, "star painter");
        window(&w, 2, "star notes");
        assert!(Close::default().run(&the_app("star"), &w.ctx()).is_err());
        assert_eq!(w.fakes.windows.state().list.len(), 2);
    }

    #[test]
    fn a_name_the_user_did_not_say_closes_nothing() {
        let w = World::new();
        window(&w, 1, "painter");
        let a = args(vec![("app", ArgValue::Text("painter".into()), said())]);
        assert!(Close::default().run(&a, &w.ctx()).is_err());
        assert_eq!(w.fakes.windows.state().list.len(), 1);
    }
}
