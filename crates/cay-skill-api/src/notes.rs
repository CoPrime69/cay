//! App notes: optional facts about one app's screen, as data. Cay works an app with no note at all, and
//! a note can neither run code nor lower what the executor checks (docs/skills.md, "App notes").

use serde::Deserialize;

/// How text goes into a box.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    Type,
    Paste,
}

/// The key that sends what a compose box holds.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendKey {
    Enter,
    CtrlEnter,
}

/// One app. A window's title picks it, so the title's owner picks it too: every field here is safe for
/// a page to choose, since none of them changes who a send goes to or what the card asks for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppNote {
    /// Text the window's title holds.
    pub title_contains: String,
    /// The name the card shows, in place of one taken from the title.
    pub channel: Option<String>,
    pub send_key: Option<SendKey>,
    pub entry: Option<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesFile {
    app: Vec<AppNote>,
}

/// Parses a notes file: a list of `[[app]]` tables.
pub fn parse_notes(text: &str) -> Result<Vec<AppNote>, String> {
    toml::from_str::<NotesFile>(text)
        .map(|f| f.app)
        .map_err(|e| e.to_string())
}

/// The shipped notes.
pub const SHIPPED_NOTES: &str = include_str!("../../../skills/app_notes.txt");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_notes_parse() {
        let notes = parse_notes(SHIPPED_NOTES).unwrap();
        let gmail = notes.iter().find(|n| n.title_contains == "Gmail").unwrap();
        assert_eq!(gmail.send_key, Some(SendKey::CtrlEnter));
    }

    #[test]
    fn a_note_can_only_hold_data() {
        assert!(parse_notes("[[app]]\ntitle_contains = \"X\"\nrun = \"calc\"").is_err());
        let one = parse_notes("[[app]]\ntitle_contains = \"X\"\nentry = \"paste\"").unwrap();
        assert_eq!(one[0].entry, Some(Entry::Paste));
        assert_eq!(one[0].channel, None);
    }
}
