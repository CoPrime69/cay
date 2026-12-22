//! What the user chose in Settings, in `settings.toml` in Cay's data folder, one `key = value` a line,
//! for the user to read and edit too. A change writes its own line and leaves the rest of the file as it
//! is, comments and keys this version doesn't know included. No secret is ever written here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml::Table;

use crate::args::{Options, chord};
use crate::planner::Choice;

/// The keys, each with its default when its line is missing.
pub const HOTKEY: &str = "hotkey";
pub const STOP: &str = "stop";
pub const MICROPHONE: &str = "microphone";
pub const ENGLISH_ONLY: &str = "english_only";
pub const CLOUD_SPEECH: &str = "cloud_speech";
/// Each press hears one command, instead of beginning a voice session.
pub const ONE_COMMAND: &str = "one_command";
/// Say nothing aloud in a voice session.
pub const SILENT: &str = "silent";
pub const CODING_AGENTS: &str = "coding_agents";
/// Who plans what no single command does, as `crate::planner::Choice` reads it.
pub const PLANNER: &str = "planner";
/// `"all"`, `"safety"` or `"none"`: see [`Sounds`].
pub const SOUNDS: &str = "sounds";
/// Programs the user said are not games, by file name.
pub const NOT_GAMES: &str = "not_games";
/// Write the debug log, which holds what the user says. No switch in the app turns it on.
pub const DEBUG_LOG: &str = "debug_log";
/// Whether the first run was finished; no line at all before it began.
pub const SETUP_DONE: &str = "setup_done";

/// Which sound cues play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sounds {
    #[default]
    All,
    /// Only Stop and Needs you.
    Safety,
    None,
}

impl Sounds {
    pub const EVERY: [Sounds; 3] = [Sounds::All, Sounds::Safety, Sounds::None];

    /// As the file says it.
    pub fn name(self) -> &'static str {
        match self {
            Sounds::All => "all",
            Sounds::Safety => "safety",
            Sounds::None => "none",
        }
    }

    fn named(name: &str) -> Option<Sounds> {
        Self::EVERY.into_iter().find(|s| s.name() == name)
    }
}

pub fn file(data: &Path) -> PathBuf {
    data.join("settings.toml")
}

/// Puts what the file says over the shipped options. A line that makes no sense counts as missing, so a
/// slip while editing never keeps Cay from starting.
pub fn apply(file: &Path, o: &mut Options) {
    let Some(t) = fs::read_to_string(file).ok().and_then(|t| read(&t)) else {
        return;
    };
    let text = |key| t.get(key).and_then(|v| v.as_str());
    let on = |key| t.get(key).and_then(|v| v.as_bool());
    let hotkey = text(HOTKEY).and_then(chord).unwrap_or(o.hotkey);
    let stop = text(STOP).and_then(chord).unwrap_or(o.stop);
    if hotkey != stop {
        (o.hotkey, o.stop) = (hotkey, stop);
    }
    o.mic = text(MICROPHONE).map(str::to_owned).or(o.mic.take());
    o.planner = text(PLANNER).and_then(Choice::read).or(o.planner.take());
    o.switches.english = on(ENGLISH_ONLY).unwrap_or(o.switches.english);
    o.switches.cloud = on(CLOUD_SPEECH).unwrap_or(o.switches.cloud);
    o.switches.one_command = on(ONE_COMMAND).unwrap_or(o.switches.one_command);
    o.switches.silent = on(SILENT).unwrap_or(o.switches.silent);
    o.switches.agents = on(CODING_AGENTS).unwrap_or(o.switches.agents);
    o.switches.debug_log = on(DEBUG_LOG).unwrap_or(o.switches.debug_log);
    o.switches.sounds = text(SOUNDS)
        .and_then(Sounds::named)
        .unwrap_or(o.switches.sounds);
    o.not_games = t
        .get(NOT_GAMES)
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| Some(v.as_str()?.to_lowercase()))
        .collect();
    o.setup_done = on(SETUP_DONE);
}

fn read(text: &str) -> Option<Table> {
    toml::from_str(text).ok()
}

/// Writes one key's line, or takes it out, which is the default. A file that can't be read back stays as
/// it is: what is wrong in it is the user's to put right.
pub fn set(file: &Path, key: &str, value: Option<toml::Value>) -> io::Result<()> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "settings.toml can't be read");
    let text = match fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    read(&text).ok_or_else(bad)?;
    let line = value.as_ref().map(|v| match v {
        // A JSON string is also a TOML one, and so is a list of them.
        toml::Value::String(_) | toml::Value::Array(_) => {
            format!("{key} = {}\n", serde_json::json!(v))
        }
        toml::Value::Boolean(b) => format!("{key} = {b}\n"),
        _ => String::new(),
    });
    let is_it = |l: &&str| l.split_once('=').is_some_and(|(k, _)| k.trim() == key);
    let mut line = line.as_deref();
    let mut new = String::new();
    for old in text.split_inclusive('\n') {
        new.push_str(if is_it(&old) {
            line.take().unwrap_or_default()
        } else {
            old
        });
    }
    // At the top: after a `[table]` the line would belong to it.
    if let Some(line) = line {
        new.insert_str(0, line);
    }
    if read(&new).ok_or_else(bad)?.get(key) != value.as_ref() {
        return Err(bad());
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let next = file.with_extension("toml.new");
    fs::write(&next, new)?;
    fs::rename(next, file)
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    fn temp(name: &str, text: Option<&str>) -> PathBuf {
        let d = env::temp_dir().join(format!("cay-prefs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        if let Some(t) = text {
            fs::write(file(&d), t).unwrap();
        }
        file(&d)
    }

    fn applied(file: &Path) -> Options {
        let mut o = Options::default();
        apply(file, &mut o);
        o
    }

    #[test]
    fn no_file_is_the_defaults_and_a_choice_comes_back() {
        let f = temp("round", None);
        assert_eq!(applied(&f), Options::default());
        set(&f, CLOUD_SPEECH, Some(true.into())).unwrap();
        set(&f, MICROPHONE, Some("USB \"Headset\"".into())).unwrap();
        set(&f, HOTKEY, Some("ctrl+alt+space".into())).unwrap();
        let o = applied(&f);
        assert!(o.switches.cloud && !o.switches.agents);
        assert_eq!(o.mic.as_deref(), Some("USB \"Headset\""));
        assert_eq!(Some(o.hotkey), chord("ctrl+alt+space"));
        set(&f, CLOUD_SPEECH, None).unwrap();
        assert!(!applied(&f).switches.cloud);
    }

    #[test]
    fn the_debug_log_is_off_until_its_line_says_so() {
        let f = temp("debug", Some("coding_agents = true\n"));
        assert!(!applied(&f).switches.debug_log);
        set(&f, DEBUG_LOG, Some(true.into())).unwrap();
        assert!(applied(&f).switches.debug_log);
    }

    #[test]
    fn the_sounds_are_all_safety_or_none() {
        for (name, sounds) in [
            ("all", Sounds::All),
            ("safety", Sounds::Safety),
            ("none", Sounds::None),
            ("loud", Sounds::All),
        ] {
            let f = temp("sounds", Some(&format!("sounds = \"{name}\"\n")));
            assert_eq!(applied(&f).switches.sounds, sounds, "{name}");
        }
    }

    #[test]
    fn a_change_leaves_every_other_line_alone() {
        let f = temp(
            "keep",
            Some("# mine\nenglish_only = true\nlater = 3\n\n[table]\nx = 1\n"),
        );
        set(&f, ENGLISH_ONLY, Some(false.into())).unwrap();
        set(&f, CODING_AGENTS, Some(true.into())).unwrap();
        assert_eq!(
            fs::read_to_string(&f).unwrap(),
            "coding_agents = true\n# mine\nenglish_only = false\nlater = 3\n\n[table]\nx = 1\n"
        );
    }

    #[test]
    fn a_broken_file_is_neither_used_nor_overwritten() {
        let f = temp("broken", Some("hotkey = ctrl\n"));
        assert_eq!(applied(&f), Options::default());
        assert!(set(&f, CLOUD_SPEECH, Some(true.into())).is_err());
        assert_eq!(fs::read_to_string(&f).unwrap(), "hotkey = ctrl\n");
    }

    #[test]
    fn a_line_that_makes_no_sense_counts_as_missing() {
        let f = temp("odd", Some("hotkey = \"q\"\ncoding_agents = \"yes\"\n"));
        assert_eq!(applied(&f), Options::default());
        // Two actions on one chord would leave the stop without a key.
        let f = temp("same", Some("hotkey = \"ctrl+alt+shift+backspace\"\n"));
        assert_eq!(applied(&f), Options::default());
    }
}
