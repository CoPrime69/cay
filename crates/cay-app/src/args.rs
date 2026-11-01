//! `cay.exe`'s command line. Settings have no file yet, so the hotkeys and the projects folder can be
//! set here; the defaults are the shipped ones.

use std::path::PathBuf;

use cay_platform::{Chord, Key, Mods};

pub const DEFAULT_HOTKEY: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: true,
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
    pub projects: Option<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            hotkey: DEFAULT_HOTKEY,
            stop: DEFAULT_STOP,
            projects: None,
        }
    }
}

/// Reads `--hotkey <chord>`, `--stop <chord>` and `--projects <folder>`. `None` for anything else, so a
/// mistyped test chord can never fall back to the user's real hotkey.
pub fn parse(args: impl IntoIterator<Item = String>) -> Option<Options> {
    let mut o = Options::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let value = args.next()?;
        match flag.as_str() {
            "--hotkey" => o.hotkey = chord(&value)?,
            "--stop" => o.stop = chord(&value)?,
            "--projects" => o.projects = Some(value.into()),
            _ => return None,
        }
    }
    (o.hotkey != o.stop).then_some(o)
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
    fn the_two_hotkeys_must_differ() {
        assert_eq!(parsed(&["--hotkey", "ctrl+f1", "--stop", "ctrl+f1"]), None);
    }
}
