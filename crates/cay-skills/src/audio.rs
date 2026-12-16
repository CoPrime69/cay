//! Audio skills.

use std::sync::OnceLock;

use cay_platform::{AudioDevice, DeviceId, PlatformError, Roles};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

const ALL: Roles = Roles {
    console: true,
    multimedia: true,
    communications: true,
};

/// Makes a playback device the default for all three roles.
pub struct SwitchOutput;

fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

/// The one connected playback device the argument names: through its alias row (a device id or a
/// Windows name), or by name, an exact match winning over a partial one.
fn device(args: &Args, ctx: &Ctx) -> Result<AudioDevice, SkillError> {
    let spoken = args.text("device").unwrap_or_default().to_string();
    let wanted = match args.get("device").map(|a| a.value()) {
        Some(ArgValue::Alias(id, _)) => ctx
            .memory
            .aliases("audio_device")
            .into_iter()
            .find(|(row, _, _, negative)| row == id && !negative)
            .map(|(_, _, target, _)| target)
            .ok_or_else(|| fail(format!("I don't know which device {spoken} is.")))?,
        _ => spoken.clone(),
    };
    let outputs: Vec<AudioDevice> = ctx
        .platform
        .audio
        .devices()?
        .into_iter()
        .filter(|d| d.output)
        .collect();
    let lower = wanted.to_lowercase();
    let exact: Vec<&AudioDevice> = outputs
        .iter()
        .filter(|d| d.id.0 == wanted || d.name.to_lowercase() == lower)
        .collect();
    let hits = if exact.is_empty() && !lower.is_empty() {
        outputs
            .iter()
            .filter(|d| d.name.to_lowercase().contains(&lower))
            .collect()
    } else {
        exact
    };
    match hits[..] {
        [one] => Ok(one.clone()),
        [] => Err(fail(format!("{spoken} isn't connected."))),
        _ => {
            let names: Vec<&str> = hits.iter().map(|d| d.name.as_str()).collect();
            Err(fail(format!("Which one: {}?", names.join(", "))))
        }
    }
}

fn default_for(devices: &[AudioDevice], role: fn(&Roles) -> bool) -> String {
    devices
        .iter()
        .find(|d| d.output && role(&d.default_for))
        .map(|d| d.id.0.clone())
        .unwrap_or_default()
}

/// Puts each role back on its device, a role with none before staying as it is. Every role is tried, so
/// one that fails doesn't leave the others on the new device.
fn restore(earlier: [(&str, Roles); 3], ctx: &Ctx) -> Result<(), SkillError> {
    let mut first_error = None;
    for (id, role) in earlier {
        if !id.is_empty()
            && let Err(e) = ctx.platform.audio.set_default(&DeviceId(id.into()), role)
        {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), |e| Err(e.into()))
}

fn each_role<'a>(
    console: &'a str,
    multimedia: &'a str,
    communications: &'a str,
) -> [(&'a str, Roles); 3] {
    let one = Roles::default();
    [
        (
            console,
            Roles {
                console: true,
                ..one
            },
        ),
        (
            multimedia,
            Roles {
                multimedia: true,
                ..one
            },
        ),
        (
            communications,
            Roles {
                communications: true,
                ..one
            },
        ),
    ]
}

impl Skill for SwitchOutput {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/audio.output.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        if !ctx.platform.capabilities().policy_config {
            return Err(fail(
                "I can't switch the output on this PC. Use the Sound panel.".into(),
            ));
        }
        device(args, ctx)?;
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

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let d = device(args, ctx)?;
        Ok(Preview {
            title: UserText(format!("Switch audio to {}", d.name)),
            lines: vec![PreviewLine::Kv("Output".into(), d.name)],
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let d = device(args, ctx)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let audio = &ctx.platform.audio;
        let undo = if d.default_for == ALL {
            UndoRecord::None
        } else {
            let all = audio.devices()?;
            let console = default_for(&all, |r| r.console);
            let multimedia = default_for(&all, |r| r.multimedia);
            let communications = default_for(&all, |r| r.communications);
            if let Err(e) = audio.set_default(&d.id, ALL) {
                // Roles set before the refusal stay set, and a failed step leaves no undo to offer.
                if restore(each_role(&console, &multimedia, &communications), ctx).is_err() {
                    return Err(fail(format!(
                        "I couldn't switch to {}, and the old device couldn't be put back. Check the Sound panel. ({e})",
                        d.name
                    )));
                }
                return Err(e.into());
            }
            UndoRecord::AudioDefault {
                console,
                multimedia,
                communications,
            }
        };
        Ok(Outcome {
            summary: UserText(format!("Audio is on {}", d.name)),
            output: None,
            undo: Some(undo),
            verify_hint: Some(d.id.0),
        })
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let id = out.verify_hint.as_deref().unwrap_or_default();
        let on_all = ctx
            .platform
            .audio
            .devices()?
            .iter()
            .any(|d| d.output && d.id.0 == id && d.default_for == ALL);
        Ok(if on_all {
            Verified::Yes
        } else {
            Verified::No(UserText("The output didn't switch.".into()))
        })
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        match rec {
            UndoRecord::AudioDefault {
                console,
                multimedia,
                communications,
            } => restore(each_role(console, multimedia, communications), ctx),
            UndoRecord::None => Ok(()),
            _ => Err(fail("I can't undo that here.".into())),
        }
    }
}

/// Sets the volume of the default playback device.
pub struct SetVolume;

fn level(args: &Args) -> Result<u8, SkillError> {
    match args.get("level").map(|a| a.value()) {
        Some(ArgValue::Int(n @ 0..=100)) => Ok(*n as u8),
        _ => Err(fail("Say a volume from 0 to 100.".into())),
    }
}

fn no_speaker(e: PlatformError) -> SkillError {
    match e {
        PlatformError::NotFound => {
            fail("There's no speaker or headphones to turn up or down.".into())
        }
        other => other.into(),
    }
}

impl Skill for SetVolume {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/audio.volume.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        level(args)?;
        ctx.platform.audio.volume().map_err(no_speaker)?;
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
        let to = level(args)?;
        Ok(Preview {
            title: UserText(format!("Set the volume to {to}")),
            lines: vec![PreviewLine::Kv("Volume".into(), to.to_string())],
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let to = level(args)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        ctx.platform.audio.set_volume(to).map_err(no_speaker)?;
        Ok(Outcome {
            summary: UserText(format!("Volume is {to}")),
            output: None,
            undo: None,
            verify_hint: Some(to.to_string()),
        })
    }

    /// Sound cards round to steps of their own.
    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let want = out
            .verify_hint
            .as_deref()
            .and_then(|h| h.parse::<u8>().ok());
        let now = ctx.platform.audio.volume()?;
        Ok(if want.is_some_and(|w| now.abs_diff(w) <= 2) {
            Verified::Yes
        } else {
            Verified::No(UserText("The volume didn't change.".into()))
        })
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use cay_skill_api::args::ArgProvenance;
    use cay_skill_api::ids::AliasId;

    use super::*;
    use crate::test_support::{World, args, said};

    fn dev(id: &str, name: &str, output: bool, default_for: Roles) -> AudioDevice {
        AudioDevice {
            id: DeviceId(id.into()),
            name: name.into(),
            output,
            default_for,
            loopback: false,
        }
    }

    fn world() -> World {
        let w = World::new();
        w.fakes.audio.state().devices = vec![
            dev("spk", "Speakers (Realtek)", true, ALL),
            dev("hp", "Headphones (Jabra)", true, Roles::default()),
            dev("hp2", "Headphones (Sony)", true, Roles::default()),
            dev("mic", "Mic Solo", false, ALL),
        ];
        w
    }

    fn named(n: &str) -> Args {
        args(vec![("device", ArgValue::Text(n.into()), said())])
    }

    fn defaults(w: &World, id: &str) -> Roles {
        let s = w.fakes.audio.state();
        s.devices.iter().find(|d| d.id.0 == id).unwrap().default_for
    }

    #[test]
    fn a_volume_is_set_and_read_back() {
        let w = World::new();
        let to = |n| args(vec![("level", ArgValue::Int(n), said())]);
        let out = SetVolume.run(&to(30), &w.ctx()).unwrap();
        assert_eq!(w.fakes.audio.state().volume, 30);
        let seen = SetVolume.verify(&out, &w.ctx()).unwrap();
        assert!(matches!(seen, Verified::Yes));
        w.fakes.audio.state().volume = 80;
        assert!(matches!(
            SetVolume.verify(&out, &w.ctx()).unwrap(),
            Verified::No(_)
        ));
        assert!(SetVolume.check(&to(101), &w.ctx()).is_err());
    }

    #[test]
    fn the_manifest_is_audio_output() {
        assert_eq!(&*SwitchOutput.manifest().id.0, "audio.output");
    }

    #[test]
    fn check_and_preview_change_nothing() {
        let w = world();
        SwitchOutput.check(&named("jabra"), &w.ctx()).unwrap();
        SwitchOutput.preview(&named("jabra"), &w.ctx()).unwrap();
        assert!(w.fakes.audio.log.calls().is_empty());
    }

    #[test]
    fn run_moves_all_three_roles_and_undo_restores_each() {
        let w = world();
        {
            let mut s = w.fakes.audio.state();
            s.devices[0].default_for.communications = false;
            s.devices[1].default_for.communications = true;
        }
        let out = SwitchOutput.run(&named("sony"), &w.ctx()).unwrap();
        let r = defaults(&w, "hp2");
        assert!(r.console && r.multimedia && r.communications);
        assert!(matches!(
            SwitchOutput.verify(&out, &w.ctx()),
            Ok(Verified::Yes)
        ));
        SwitchOutput.undo(&out.undo.unwrap(), &w.ctx()).unwrap();
        assert_eq!(defaults(&w, "hp2"), Roles::default());
        assert!(defaults(&w, "spk").console && defaults(&w, "spk").multimedia);
        assert!(defaults(&w, "hp").communications);
    }

    #[test]
    fn an_alias_names_the_device_by_id() {
        let mut w = world();
        w.memory.aliases = vec![(AliasId(3), "cans".into(), "hp".into(), false)];
        let a = args(vec![(
            "device",
            ArgValue::Alias(AliasId(3), "cans".into()),
            ArgProvenance::Alias(AliasId(3)),
        )]);
        SwitchOutput.run(&a, &w.ctx()).unwrap();
        assert_eq!(defaults(&w, "hp"), ALL);
        w.memory.aliases[0].3 = true;
        assert!(matches!(
            SwitchOutput.check(&a, &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
    }

    #[test]
    fn two_matches_none_or_a_microphone_are_refused() {
        let w = world();
        for n in ["headphones", "nothing", "mic solo", ""] {
            assert!(
                matches!(
                    SwitchOutput.run(&named(n), &w.ctx()),
                    Err(SkillError::Precondition(_))
                ),
                "{n}"
            );
        }
        assert!(w.fakes.audio.log.calls().is_empty());
    }

    #[test]
    fn an_exact_name_beats_a_partial_one() {
        let w = world();
        w.fakes
            .audio
            .state()
            .devices
            .push(dev("hp3", "Headphones", true, Roles::default()));
        SwitchOutput.run(&named("headphones"), &w.ctx()).unwrap();
        assert_eq!(defaults(&w, "hp3"), ALL);
    }

    #[test]
    fn the_device_already_on_changes_nothing() {
        let w = world();
        let out = SwitchOutput.run(&named("speakers"), &w.ctx()).unwrap();
        assert_eq!(out.undo, Some(UndoRecord::None));
        assert!(w.fakes.audio.log.calls().is_empty());
    }

    #[test]
    fn a_failed_switch_is_reported_and_puts_every_role_back_without_retrying() {
        let w = world();
        w.fakes
            .audio
            .log
            .fail_next("set_default", PlatformError::Os(5));
        assert!(matches!(
            SwitchOutput.run(&named("jabra"), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Os(5)))
        ));
        // The roles set before the refusal stay set, so all three go back to the earlier device.
        let calls = w.fakes.audio.log.calls();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert!(calls[0].contains("hp"), "{calls:?}");
        assert!(calls[1..].iter().all(|c| c.contains("spk")), "{calls:?}");
        assert_eq!(defaults(&w, "spk"), ALL);
    }

    /// Speakers hold two roles and the first headphones the third.
    fn mixed_world() -> World {
        let w = world();
        {
            let mut s = w.fakes.audio.state();
            s.devices[0].default_for.communications = false;
            s.devices[1].default_for.communications = true;
        }
        w
    }

    #[test]
    fn a_role_refused_after_others_were_set_puts_each_back_on_its_own_device() {
        let w = mixed_world();
        w.fakes
            .audio
            .log
            .fail_next("set_default.communications", PlatformError::Os(5));
        assert!(matches!(
            SwitchOutput.run(&named("sony"), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Os(5)))
        ));
        assert_eq!(defaults(&w, "hp2"), Roles::default());
        assert!(defaults(&w, "spk").console && defaults(&w, "spk").multimedia);
        assert!(defaults(&w, "hp").communications);
    }

    #[test]
    fn a_restore_that_fails_says_so_and_keeps_the_switch_code() {
        let w = mixed_world();
        let log = &w.fakes.audio.log;
        // The switch is refused at the last role, and so is that role's restore, with another code.
        log.fail_next("set_default.communications", PlatformError::Os(5));
        log.fail_next("set_default.communications", PlatformError::Os(7));
        let Err(SkillError::Precondition(UserText(said))) =
            SwitchOutput.run(&named("sony"), &w.ctx())
        else {
            panic!("a sentence");
        };
        assert!(said.contains("couldn't be put back"), "{said}");
        assert!(said.contains("Headphones (Sony)"), "{said}");
        assert!(said.contains("os error 5"), "{said}");
        assert!(!said.contains("os error 7"), "{said}");
        assert!(defaults(&w, "spk").console && defaults(&w, "spk").multimedia);
    }

    #[test]
    fn verify_notices_a_role_left_behind() {
        let w = world();
        let out = SwitchOutput.run(&named("jabra"), &w.ctx()).unwrap();
        w.fakes.audio.state().devices[1].default_for.multimedia = false;
        assert!(matches!(
            SwitchOutput.verify(&out, &w.ctx()),
            Ok(Verified::No(_))
        ));
    }

    #[test]
    fn without_the_capability_or_after_a_cancel_nothing_runs() {
        let mut w = world();
        w.platform.caps.policy_config = false;
        assert!(matches!(
            SwitchOutput.check(&named("jabra"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        let w = world();
        w.cancel.cancel();
        assert!(matches!(
            SwitchOutput.run(&named("jabra"), &w.ctx()),
            Err(SkillError::Cancelled)
        ));
        assert!(w.fakes.audio.log.calls().is_empty());
    }

    #[test]
    fn undo_skips_a_role_with_no_earlier_default() {
        let w = world();
        let rec = UndoRecord::AudioDefault {
            console: "hp".into(),
            multimedia: String::new(),
            communications: String::new(),
        };
        SwitchOutput.undo(&rec, &w.ctx()).unwrap();
        assert_eq!(w.fakes.audio.log.calls().len(), 1);
        let only_console = Roles {
            console: true,
            ..Roles::default()
        };
        assert_eq!(defaults(&w, "hp"), only_console);
    }

    #[test]
    fn undo_reports_the_first_of_two_failures() {
        let w = world();
        let log = &w.fakes.audio.log;
        log.fail_next("set_default", PlatformError::NotFound);
        log.fail_next("set_default", PlatformError::Os(7));
        let rec = UndoRecord::AudioDefault {
            console: "hp".into(),
            multimedia: "hp".into(),
            communications: "hp".into(),
        };
        assert!(matches!(
            SwitchOutput.undo(&rec, &w.ctx()),
            Err(SkillError::Platform(PlatformError::NotFound))
        ));
    }

    #[test]
    fn undo_tries_every_role_and_reports_the_first_failure() {
        let w = world();
        w.fakes
            .audio
            .log
            .fail_next("set_default", PlatformError::NotFound);
        let rec = UndoRecord::AudioDefault {
            console: "gone".into(),
            multimedia: "hp".into(),
            communications: "hp".into(),
        };
        assert!(matches!(
            SwitchOutput.undo(&rec, &w.ctx()),
            Err(SkillError::Platform(PlatformError::NotFound))
        ));
        let r = defaults(&w, "hp");
        assert!(r.multimedia && r.communications);
    }
}
