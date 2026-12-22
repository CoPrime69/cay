//! `cay.exe`'s command line. A flag counts for one run and over what Settings saved (`crate::prefs`).

use std::path::PathBuf;

use cay_platform::{Chord, Key, Mods};

use crate::island::Switches;
use crate::planner::Choice;

pub const DEFAULT_HOTKEY: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: false,
        shift: false,
        win: false,
    },
    key: Key::Space,
};

pub const DEFAULT_STOP: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: true,
        shift: true,
        win: false,
    },
    key: Key::Backspace,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub hotkey: Chord,
    pub stop: Chord,
    /// Part of the name of the microphone to use.
    pub mic: Option<String>,
    pub projects: Option<PathBuf>,
    /// Where models live, instead of `%LOCALAPPDATA%\Cay`.
    pub data_dir: Option<PathBuf>,
    /// Who plans what no single command does (`crate::planner`). `None`: nobody, as shipped.
    pub planner: Option<Choice>,
    /// What the tray's switches start as.
    pub switches: Switches,
    /// Programs that are never taken for a game, by file name in lower case; no flag sets it.
    pub not_games: Vec<String>,
    /// Whether the first run was finished, if it ever began (`crate::prefs`); no flag sets it.
    pub setup_done: Option<bool>,
}

/// `cay doctor [--fetch-models] [--data-dir <folder>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DoctorOptions {
    pub fetch: bool,
    pub data_dir: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            hotkey: DEFAULT_HOTKEY,
            mic: None,
            stop: DEFAULT_STOP,
            projects: None,
            data_dir: None,
            planner: None,
            switches: Switches::default(),
            not_games: Vec::new(),
            setup_done: None,
        }
    }
}

/// Reads what follows `cay doctor`. `None` for anything else, so a mistyped flag fetches nothing.
pub fn parse_doctor(args: impl IntoIterator<Item = String>) -> Option<DoctorOptions> {
    let mut o = DoctorOptions::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--fetch-models" => o.fetch = true,
            "--data-dir" => o.data_dir = Some(args.next()?.into()),
            _ => return None,
        }
    }
    Some(o)
}

/// Reads `--hotkey <chord>`, `--stop <chord>`, `--projects <folder>`, `--data-dir <folder>`,
/// `--mic <name>`, `--planner <who, or off>`, `--speech <hinglish or english>`, and `--cloud-speech`, `--preview`, `--agents`,
/// `--timings` and `--debug-log`, each `on` or
/// `off`. `None` for anything else, so a mistyped test chord can never fall back to the user's real hotkey.
pub fn parse(args: impl IntoIterator<Item = String>) -> Option<Options> {
    parse_over(Options::default(), args)
}

/// The same, over options other than the shipped ones.
pub fn parse_over(mut o: Options, args: impl IntoIterator<Item = String>) -> Option<Options> {
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let value = args.next()?;
        match flag.as_str() {
            "--hotkey" => o.hotkey = chord(&value)?,
            "--stop" => o.stop = chord(&value)?,
            "--mic" => o.mic = Some(value),
            "--projects" => o.projects = Some(value.into()),
            "--data-dir" => o.data_dir = Some(value.into()),
            "--speech" => {
                o.switches.english = match value.as_str() {
                    "hinglish" => false,
                    "english" => true,
                    _ => return None,
                }
            }
            "--planner" if value == "off" => o.planner = None,
            "--planner" => o.planner = Some(Choice::read(&value)?),
            "--cloud-speech" => o.switches.cloud = on(&value)?,
            "--preview" => o.switches.preview = on(&value)?,
            "--agents" => o.switches.agents = on(&value)?,
            "--debug-log" => o.switches.debug_log = on(&value)?,
            "--timings" => o.switches.timings = on(&value)?,
            _ => return None,
        }
    }
    (o.hotkey != o.stop).then_some(o)
}

fn on(value: &str) -> Option<bool> {
    match value {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// A chord such as `ctrl+alt+f23`. It needs a modifier or a function key, so a plain letter can never
/// become global.
pub fn chord(text: &str) -> Option<Chord> {
    let mut mods = Mods::default();
    let lower = text.to_lowercase();
    let mut parts: Vec<&str> = lower.split('+').collect();
    let key = parts.pop()?;
    for m in parts {
        match m {
            "ctrl" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            "win" => mods.win = true,
            _ => return None,
        }
    }
    let key = match key {
        "space" => Key::Space,
        "backspace" => Key::Backspace,
        k if k.len() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) => {
            Key::Char(k.chars().next()?)
        }
        k => Key::F(
            k.strip_prefix('f')?
                .parse()
                .ok()
                .filter(|n| (1..=24).contains(n))?,
        ),
    };
    let modified = mods != Mods::default();
    (modified || matches!(key, Key::F(_))).then_some(Chord { mods, key })
}

/// A chord as [`chord`] reads it.
pub fn chord_text(c: Chord) -> String {
    let mut parts = Vec::new();
    for (on, name) in [
        (c.mods.ctrl, "ctrl"),
        (c.mods.alt, "alt"),
        (c.mods.shift, "shift"),
        (c.mods.win, "win"),
    ] {
        if on {
            parts.push(name.to_string());
        }
    }
    parts.push(match c.key {
        Key::Char(k) => k.to_string(),
        Key::F(n) => format!("f{n}"),
        other => format!("{other:?}").to_lowercase(),
    });
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(a: &[&str]) -> Option<Options> {
        parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn no_arguments_give_the_shipped_hotkeys() {
        assert_eq!(parsed(&[]), Some(Options::default()));
    }

    #[test]
    fn preview_is_on_or_off_and_nothing_else() {
        assert!(parsed(&["--preview", "on"]).unwrap().switches.preview);
        assert!(!parsed(&["--preview", "off"]).unwrap().switches.preview);
        assert_eq!(parsed(&["--preview", "yes"]), None);
    }

    #[test]
    fn speech_is_hinglish_with_english_unless_told_english() {
        let english = |v| parsed(&["--speech", v]).map(|o| o.switches.english);
        assert!(!Options::default().switches.english);
        assert_eq!(english("english"), Some(true));
        assert_eq!(english("hinglish"), Some(false));
        assert_eq!(english("hindi"), None);
    }

    #[test]
    fn a_test_chord_and_a_projects_folder_are_read() {
        let o = parsed(&[
            "--hotkey",
            "ctrl+alt+shift+f23",
            "--stop",
            "ctrl+alt+shift+f24",
            "--projects",
            "C:/t",
        ])
        .unwrap();
        assert_eq!(o.hotkey.key, Key::F(23));
        assert!(o.hotkey.mods.ctrl && o.hotkey.mods.alt && o.hotkey.mods.shift);
        assert_eq!(chord("ctrl+space"), Some(DEFAULT_HOTKEY));
        for c in [o.hotkey, o.stop, DEFAULT_HOTKEY, DEFAULT_STOP] {
            assert_eq!(chord(&chord_text(c)), Some(c));
        }
        assert_eq!(o.stop.key, Key::F(24));
        assert_eq!(o.projects, Some("C:/t".into()));
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            &["--nope", "x"][..],
            &["--hotkey"],
            &["--hotkey", "hyper+f1"],
            &["--hotkey", "ctrl+f99"],
            &["--hotkey", "ctrl+alt+"],
        ] {
            assert_eq!(parsed(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_plain_key_can_never_become_global() {
        assert_eq!(chord("a"), None);
        assert_eq!(chord("space"), None);
        assert!(chord("f23").is_some());
    }

    #[test]
    fn doctor_takes_only_its_own_flags() {
        let d = |a: &[&str]| parse_doctor(a.iter().map(|s| s.to_string()));
        assert_eq!(d(&[]), Some(DoctorOptions::default()));
        let o = d(&["--fetch-models", "--data-dir", "C:/d"]).unwrap();
        assert!(o.fetch);
        assert_eq!(o.data_dir, Some("C:/d".into()));
        assert_eq!(d(&["--fetch"]), None);
        assert_eq!(d(&["--data-dir"]), None);
        assert_eq!(d(&["--hotkey", "f1"]), None);
    }

    #[test]
    fn the_two_hotkeys_must_differ() {
        assert_eq!(parsed(&["--hotkey", "ctrl+f1", "--stop", "ctrl+f1"]), None);
    }
}
