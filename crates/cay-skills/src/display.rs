//! Display skills.

use std::sync::OnceLock;

use cay_platform::{DisplayMode, PlatformError};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

const REMOTE: &str = "Display changes aren't available over Remote Desktop.";
const ONE_SCREEN: &str = "Only one screen is connected.";
const UNCHANGED: &str = "The display didn't change. Try again?";

/// Switches between the four display modes. A side effect, so a failed switch is read back and
/// reported, never retried.
pub struct Topology;

fn fail(text: &str) -> SkillError {
    SkillError::Precondition(UserText(text.into()))
}

fn wanted(args: &Args) -> Result<(DisplayMode, &str), SkillError> {
    let word = match args.get("mode").map(|a| a.value()) {
        Some(ArgValue::Enum(w)) => w.as_str(),
        _ => "",
    };
    parse(word)
        .map(|m| (m, word))
        .ok_or_else(|| fail("Which display mode?"))
}

fn parse(word: &str) -> Option<DisplayMode> {
    match word {
        "clone" => Some(DisplayMode::Clone),
        "extend" => Some(DisplayMode::Extend),
        "internal" => Some(DisplayMode::Internal),
        "external" => Some(DisplayMode::External),
        _ => None,
    }
}

fn explained(e: PlatformError) -> SkillError {
    match e {
        PlatformError::Unsupported => fail(REMOTE),
        PlatformError::NotFound => fail(ONE_SCREEN),
        other => other.into(),
    }
}

impl Skill for Topology {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/display.topology.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        wanted(args)?;
        ctx.platform.display.mode().map_err(explained)?;
        Ok(Precheck {
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: Vec::new(),
            sizes: None,
            needs_foreground: false,
            looked_at: None,
        })
    }

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        let (_, word) = wanted(args)?;
        Ok(Preview {
            title: UserText(format!("Switch the display to {word}")),
            lines: vec![PreviewLine::Kv("Mode".into(), word.into())],
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (mode, word) = wanted(args)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let display = &ctx.platform.display;
        let done = |undo| Outcome {
            summary: UserText(format!("Display set to {word}")),
            output: None,
            undo: Some(undo),
            verify_hint: Some(word.into()),
        };
        if display.mode().map_err(explained)? == mode {
            return Ok(done(UndoRecord::None));
        }
        let before = display.topology().map_err(explained)?;
        match display.set_mode(mode) {
            Ok(()) => {}
            Err(e @ (PlatformError::Unsupported | PlatformError::NotFound)) => {
                return Err(explained(e));
            }
            Err(e @ PlatformError::Denied) => return Err(e.into()),
            // Some drivers report a failure for a change that happened. Read it back, never retry.
            Err(_) if display.mode() == Ok(mode) => {}
            Err(_) => return Err(SkillError::Verify(UserText(UNCHANGED.into()))),
        }
        Ok(done(UndoRecord::Topology(before.0)))
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let want = out.verify_hint.as_deref().and_then(parse);
        match ctx.platform.display.mode() {
            Ok(m) if Some(m) == want => Ok(Verified::Yes),
            Ok(_) | Err(PlatformError::NotFound) => Ok(Verified::No(UserText(UNCHANGED.into()))),
            Err(e) => Err(e.into()),
        }
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        let bytes = match rec {
            UndoRecord::Topology(b) => b.clone(),
            UndoRecord::None => return Ok(()),
            _ => return Err(fail("I can't undo that here.")),
        };
        let display = &ctx.platform.display;
        display
            .set_topology(cay_platform::Topology(bytes.clone()))
            .map_err(explained)?;
        // The OS may adjust a mode that no longer fits, so success alone doesn't say it came back.
        if display.topology().map_err(explained)?.0 != bytes {
            return Err(SkillError::Verify(UserText(
                "The old display layout came back changed.".into(),
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use cay_platform::Display;

    use super::*;
    use crate::test_support::{World, args, said};

    fn mode(word: &str) -> Args {
        args(vec![("mode", ArgValue::Enum(word.into()), said())])
    }

    #[test]
    fn the_manifest_is_display_topology() {
        assert_eq!(&*Topology.manifest().id.0, "display.topology");
    }

    #[test]
    fn check_and_preview_change_nothing() {
        let w = World::new();
        Topology.check(&mode("extend"), &w.ctx()).unwrap();
        Topology.preview(&mode("extend"), &w.ctx()).unwrap();
        assert!(w.fakes.display.log.calls().is_empty());
    }

    #[test]
    fn every_mode_word_switches_and_undo_round_trips() {
        for (word, m) in [
            ("clone", DisplayMode::Clone),
            ("extend", DisplayMode::Extend),
            ("external", DisplayMode::External),
        ] {
            let w = World::new();
            let out = Topology.run(&mode(word), &w.ctx()).unwrap();
            assert_eq!(w.fakes.display.state().mode, m);
            assert!(matches!(Topology.verify(&out, &w.ctx()), Ok(Verified::Yes)));
            Topology.undo(&out.undo.unwrap(), &w.ctx()).unwrap();
            assert_eq!(w.fakes.display.state().mode, DisplayMode::Internal);
        }
    }

    #[test]
    fn the_mode_already_on_changes_nothing() {
        let w = World::new();
        let out = Topology.run(&mode("internal"), &w.ctx()).unwrap();
        assert!(w.fakes.display.log.calls().is_empty());
        assert_eq!(out.undo, Some(UndoRecord::None));
        Topology.undo(&UndoRecord::None, &w.ctx()).unwrap();
        assert!(w.fakes.display.log.calls().is_empty());
    }

    #[test]
    fn a_driver_failure_is_read_back_and_never_retried() {
        let w = World::new();
        w.fakes
            .display
            .log
            .fail_next("set_mode", PlatformError::Os(31));
        assert!(matches!(
            Topology.run(&mode("extend"), &w.ctx()),
            Err(SkillError::Verify(t)) if t.0 == UNCHANGED
        ));
        assert_eq!(w.fakes.display.log.calls().len(), 1);
    }

    #[test]
    fn remote_desktop_and_one_screen_get_their_sentences() {
        let w = World::new();
        w.fakes
            .display
            .log
            .fail_next("mode", PlatformError::Unsupported);
        assert!(matches!(
            Topology.check(&mode("extend"), &w.ctx()),
            Err(SkillError::Precondition(t)) if t.0 == REMOTE
        ));
        w.fakes
            .display
            .log
            .fail_next("set_mode", PlatformError::NotFound);
        assert!(matches!(
            Topology.run(&mode("extend"), &w.ctx()),
            Err(SkillError::Precondition(t)) if t.0 == ONE_SCREEN
        ));
    }

    #[test]
    fn verify_notices_the_wrong_mode() {
        let w = World::new();
        let out = Topology.run(&mode("extend"), &w.ctx()).unwrap();
        w.fakes.display.state().mode = DisplayMode::Clone;
        assert!(matches!(
            Topology.verify(&out, &w.ctx()),
            Ok(Verified::No(_))
        ));
    }

    #[test]
    fn a_cancel_or_an_unknown_mode_changes_nothing() {
        let w = World::new();
        assert!(matches!(
            Topology.run(&mode("sideways"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        w.cancel.cancel();
        assert!(matches!(
            Topology.run(&mode("extend"), &w.ctx()),
            Err(SkillError::Cancelled)
        ));
        assert!(w.fakes.display.log.calls().is_empty());
    }

    #[test]
    fn undo_reports_refused_bytes_and_a_foreign_record() {
        let w = World::new();
        assert!(matches!(
            Topology.undo(&UndoRecord::Topology(vec![9]), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Os(87)))
        ));
        assert!(matches!(
            Topology.undo(&UndoRecord::CreatedPath("x".into()), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
    }

    /// A driver the fake cannot be: it changes the mode and then reports a failure, and it puts back a
    /// layout that differs from the one it was given.
    struct Odd(Mutex<DisplayMode>);

    impl Display for Odd {
        fn topology(&self) -> cay_platform::Result<cay_platform::Topology> {
            Ok(cay_platform::Topology(vec![*self.0.lock().unwrap() as u8]))
        }
        fn set_topology(&self, _: cay_platform::Topology) -> cay_platform::Result<()> {
            *self.0.lock().unwrap() = DisplayMode::Clone;
            Ok(())
        }
        fn mode(&self) -> cay_platform::Result<DisplayMode> {
            Ok(*self.0.lock().unwrap())
        }
        fn set_mode(&self, m: DisplayMode) -> cay_platform::Result<()> {
            *self.0.lock().unwrap() = m;
            Err(PlatformError::Os(31))
        }
        fn brightness(&self) -> cay_platform::Result<u8> {
            Err(PlatformError::Unsupported)
        }
        fn set_brightness(&self, _: u8) -> cay_platform::Result<()> {
            Err(PlatformError::Unsupported)
        }
    }

    fn odd() -> World {
        let mut w = World::new();
        w.platform.display = Box::new(Odd(Mutex::new(DisplayMode::Internal)));
        w
    }

    #[test]
    fn a_failure_after_the_change_happened_counts_as_done_and_keeps_its_undo() {
        let w = odd();
        let out = Topology.run(&mode("extend"), &w.ctx()).unwrap();
        assert_eq!(
            out.undo,
            Some(UndoRecord::Topology(vec![DisplayMode::Internal as u8]))
        );
        assert!(matches!(Topology.verify(&out, &w.ctx()), Ok(Verified::Yes)));
    }

    #[test]
    fn undo_says_so_when_windows_adjusted_the_layout() {
        let w = odd();
        let rec = UndoRecord::Topology(vec![DisplayMode::Internal as u8]);
        assert!(matches!(
            Topology.undo(&rec, &w.ctx()),
            Err(SkillError::Verify(_))
        ));
    }

    #[test]
    fn a_refused_switch_stays_a_refusal() {
        let w = World::new();
        w.fakes
            .display
            .log
            .fail_next("set_mode", PlatformError::Denied);
        assert!(matches!(
            Topology.run(&mode("extend"), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Denied))
        ));
    }
}
