//! Turning Wi-Fi and Bluetooth on and off.

use std::sync::OnceLock;

use cay_platform::{Platform, PlatformError, RadioState};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, RadioKind, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

/// Reads "turn off the Wi-Fi" in any order: which radio, on or off, and which word said so, counted
/// from 0. `None` for a line that says anything more.
pub fn parse(text: &str) -> Option<(RadioKind, bool, usize)> {
    const REST: &[&str] = &[
        "turn", "switch", "put", "the", "my", "please", "do", "karo", "kar", "back", "fi",
    ];
    let (mut kind, mut on) = (None, None);
    let mut last = String::new();
    for (i, word) in text.split_whitespace().enumerate() {
        let word = word.to_lowercase().replace(['-', '.', ',', '!', '?'], "");
        match word.as_str() {
            "wifi" | "wi" if kind.is_none() => kind = Some(RadioKind::Wifi),
            "bluetooth" if kind.is_none() => kind = Some(RadioKind::Bluetooth),
            "on" | "chalu" | "enable" if on.is_none() => on = Some((true, i)),
            "off" | "band" | "disable" if on.is_none() => on = Some((false, i)),
            "fi" if last != "wi" => return None,
            w if REST.contains(&w) => {}
            _ => return None,
        }
        last = word;
    }
    let (on, at) = on?;
    Some((kind?, on, at))
}

/// Switches one radio.
pub struct Switch(pub RadioKind);

fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

fn name(kind: RadioKind) -> &'static str {
    match kind {
        RadioKind::Wifi => "Wi-Fi",
        RadioKind::Bluetooth => "Bluetooth",
    }
}

fn state(kind: RadioKind, p: &Platform) -> Result<RadioState, SkillError> {
    let read = match kind {
        RadioKind::Wifi => p.radios.wifi_state(),
        RadioKind::Bluetooth => p.radios.bluetooth_state(),
    };
    read.map_err(|e| match e {
        PlatformError::NotFound => fail(format!("This PC has no {}.", name(kind))),
        e => e.into(),
    })
}

fn set(kind: RadioKind, on: bool, p: &Platform) -> Result<(), SkillError> {
    let done = match kind {
        RadioKind::Wifi => p.radios.set_wifi(on),
        RadioKind::Bluetooth => p.radios.set_bluetooth(on),
    };
    done.map_err(|e| match e {
        PlatformError::Denied => fail(format!("Windows didn't let me switch {}.", name(kind))),
        e => e.into(),
    })
}

fn wanted(args: &Args) -> Result<bool, SkillError> {
    match args.get("state").map(|a| a.value()) {
        Some(ArgValue::Enum(v)) if v == "on" => Ok(true),
        Some(ArgValue::Enum(v)) if v == "off" => Ok(false),
        _ => Err(fail("On or off?".into())),
    }
}

fn word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

impl Skill for Switch {
    fn manifest(&self) -> &Manifest {
        static WIFI: OnceLock<Manifest> = OnceLock::new();
        static BLUETOOTH: OnceLock<Manifest> = OnceLock::new();
        match self.0 {
            RadioKind::Wifi => {
                crate::manifest(&WIFI, include_str!("../../../skills/net.wifi.toml"))
            }
            RadioKind::Bluetooth => crate::manifest(
                &BLUETOOTH,
                include_str!("../../../skills/net.bluetooth.toml"),
            ),
        }
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let on = wanted(args)?;
        if on && state(self.0, ctx.platform)? == RadioState::Disabled {
            return Err(fail(format!(
                "{} is off by a switch on this PC, so I can't turn it on.",
                name(self.0)
            )));
        }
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

    fn preview(&self, args: &Args, _: &Ctx) -> Result<Preview, SkillError> {
        Ok(Preview {
            title: UserText(format!("Turn {} {}", name(self.0), word(wanted(args)?))),
            lines: Vec::new(),
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let on = wanted(args)?;
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        let was_on = state(self.0, ctx.platform)? == RadioState::On;
        if was_on != on {
            set(self.0, on, ctx.platform)?;
        }
        Ok(Outcome {
            summary: UserText(format!("{} is {}", name(self.0), word(on))),
            output: None,
            undo: (was_on != on).then_some(UndoRecord::Radio {
                kind: self.0,
                was_on,
            }),
            verify_hint: Some(word(on).into()),
        })
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let on = out.verify_hint.as_deref() == Some("on");
        if (state(self.0, ctx.platform)? == RadioState::On) == on {
            Ok(Verified::Yes)
        } else {
            let name = name(self.0);
            let line = format!("{name} didn't turn {}.", word(on));
            Ok(Verified::No(UserText(line)))
        }
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        match rec {
            UndoRecord::Radio { kind, was_on } if *kind == self.0 => {
                set(*kind, *was_on, ctx.platform)
            }
            _ => Err(fail("There is nothing to undo.".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{World, args, said};

    fn to(state: &str) -> Args {
        args(vec![("state", ArgValue::Enum(state.into()), said())])
    }

    const KINDS: [RadioKind; 2] = [RadioKind::Wifi, RadioKind::Bluetooth];

    #[test]
    fn a_switch_is_read_in_any_order_and_nothing_more_is() {
        for (text, want) in [
            ("turn Wi-Fi off", (RadioKind::Wifi, false, 2)),
            ("Turn off the wifi.", (RadioKind::Wifi, false, 1)),
            ("wi fi on please", (RadioKind::Wifi, true, 2)),
            ("bluetooth band karo", (RadioKind::Bluetooth, false, 1)),
            ("enable my Bluetooth", (RadioKind::Bluetooth, true, 0)),
        ] {
            assert_eq!(parse(text), Some(want), "{text}");
        }
        for text in [
            "is wifi on",
            "don't turn wifi off",
            "turn wifi and bluetooth off",
            "turn off the lights",
            "wifi",
            "",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn looking_switches_nothing() {
        let w = World::new();
        for kind in KINDS {
            Switch(kind).check(&to("off"), &w.ctx()).unwrap();
            let p = Switch(kind).preview(&to("off"), &w.ctx()).unwrap();
            assert_eq!(p.title.0, format!("Turn {} off", name(kind)));
        }
        assert!(w.fakes.radios.log.calls().is_empty());
    }

    #[test]
    fn each_switches_its_own_radio_and_undo_puts_it_back() {
        for kind in KINDS {
            let w = World::new();
            let s = Switch(kind);
            let out = s.run(&to("off"), &w.ctx()).unwrap();
            assert!(matches!(s.verify(&out, &w.ctx()).unwrap(), Verified::Yes));
            assert_eq!(state(kind, &w.platform).unwrap(), RadioState::Off);
            assert_eq!(w.fakes.radios.log.calls().len(), 1);
            s.undo(&out.undo.unwrap(), &w.ctx()).unwrap();
            assert_eq!(state(kind, &w.platform).unwrap(), RadioState::On);
        }
    }

    #[test]
    fn one_already_there_is_left_alone() {
        let w = World::new();
        let out = Switch(RadioKind::Wifi).run(&to("on"), &w.ctx()).unwrap();
        assert_eq!(out.undo, None);
        assert!(w.fakes.radios.log.calls().is_empty());
    }

    #[test]
    fn a_radio_off_by_a_switch_says_so() {
        let w = World::new();
        w.fakes.radios.state().wifi = RadioState::Disabled;
        let e = Switch(RadioKind::Wifi).check(&to("on"), &w.ctx());
        assert!(matches!(e, Err(SkillError::Precondition(u)) if u.0.contains("switch")));
    }

    #[test]
    fn a_change_that_did_not_take_fails_verify() {
        let w = World::new();
        let s = Switch(RadioKind::Wifi);
        let out = s.run(&to("off"), &w.ctx()).unwrap();
        w.fakes.radios.state().wifi = RadioState::On;
        assert!(matches!(s.verify(&out, &w.ctx()).unwrap(), Verified::No(_)));
    }
}
