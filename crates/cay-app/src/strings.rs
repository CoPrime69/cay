//! The island's fixed strings, from `strings.toml`. Tests and the bench match on keys, not text.

use std::sync::OnceLock;

use toml::Table;

macro_rules! keys {
    ($($name:ident = $key:literal),* $(,)?) => {
        $(pub const $name: &str = $key;)*
        #[cfg(test)]
        const ALL: &[&str] = &[$($key),*];
    };
}

keys! {
    TYPE_PLACEHOLDER = "type_placeholder",
    CARD_SEND_BUTTON = "card_send_button",
    CARD_DELETE_BUTTON = "card_delete_button",
    CARD_YES_BUTTON = "card_yes_button",
    CARD_CANCEL = "card_cancel",
    CARD_NUMBERED_HEADER = "card_numbered_header",
    QUESTION_CHAT = "question_chat",
    DONE_GENERIC = "done_generic",
    UNDO_BUTTON = "undo_button",
    UNDO_RECEIPT_RECYCLE = "undo_receipt_recycle",
    NOT_SENT = "not_sent",
    ERROR_TIMEOUT = "error_timeout",
    ERROR_MODELS_UNAVAILABLE = "error_models_unavailable",
    ERROR_NO_SKILL = "error_no_skill",
    MISHEARD = "misheard",
    SPEECH_NOT_INSTALLED = "speech_not_installed",
    HEARD_NOTHING = "heard_nothing",
    MIC_UNAVAILABLE = "mic_unavailable",
    STATUS_LISTENING = "status_listening",
    STATUS_SESSION = "status_session",
    STATUS_WORKING = "status_working",
    STATUS_QUESTION = "status_question",
    STATUS_SEND = "status_send",
    STATUS_DELETE = "status_delete",
    STATUS_CONFIRM = "status_confirm",
    STATUS_UNDO = "status_undo",
    SAY_SOMETHING = "say_something",
    STEP_OF = "step_of",
    STATUS_GPU_TIER2 = "status_gpu_tier2",
    STATUS_GPU_BUSY = "status_gpu_busy",
    STATUS_MEMORY_LIMIT = "status_memory_limit",
    STOPPED = "stopped",
    NOT_DONE = "not_done",
    STOP_BUTTON = "stop_button",
    SEND_GLYPH = "send_glyph",
    CARD_NEEDS = "card_needs",
    NO_CARD = "no_card",
    HOTKEY_BUSY = "hotkey_busy",
    UNDOING = "undoing",
    KEEP_DISPLAY_TITLE = "keep_display_title",
    KEEP_DISPLAY_BODY = "keep_display_body",
    TRAY_OPEN = "tray_open",
    TRAY_PREVIEW = "tray_preview",
    TRAY_AGENTS = "tray_agents",
    TRAY_ENGLISH = "tray_english",
    TRAY_CLOUD = "tray_cloud",
    CLOUD_NO_KEY = "cloud_no_key",
    CLOUD_BAD_KEY = "cloud_bad_key",
    CLOUD_NO_CREDIT = "cloud_no_credit",
    CLOUD_UNREACHABLE = "cloud_unreachable",
    TRAY_QUIT = "tray_quit",
    AGENT_ASKS = "agent_asks",
    CARD_THEN = "card_then",
    STOPPED_HALFWAY = "stopped_halfway",
    LEARNED_PROJECTS = "learned_projects",
    NOTHING_TO_UNDO = "nothing_to_undo",
    ROUTINE_SAVED = "routine_saved",
    ROUTINE_EXISTS = "routine_exists",
    ROUTINE_TOO_FEW = "routine_too_few",
    ROUTINE_SECRET = "routine_secret",
    ROUTINE_UNKNOWN = "routine_unknown",
    ROUTINE_BUSY = "routine_busy",
    ROUTINE_NONE_SAVED = "routine_none_saved",
    ROUTINE_LIST = "routine_list",
    ROUTINE_FORGOT = "routine_forgot",
    ROUTINE_BAD_LINE = "routine_bad_line",
    ROUTINE_FILE = "routine_file",
    LATER_ASK = "later_ask",
    LATER_CLOSES = "later_closes",
    LATER_HALF_HOUR = "later_half_hour",
    LATER_HOUR = "later_hour",
    LATER_TWO_HOURS = "later_two_hours",
    CHAIN_WAITING = "chain_waiting",
    CHAIN_NO_APP = "chain_no_app",
    CHAIN_BAD_LINE = "chain_bad_line",
    CHAIN_DROPPED = "chain_dropped",
    CHAIN_NOT_SEEN = "chain_not_seen",
    CHAIN_NOT_ALONE = "chain_not_alone",
    AGENTS_BUSY = "agents_busy",
    PREVIEWED = "previewed",
    PREVIEW_ASKS = "preview_asks",
    PREVIEW_REST = "preview_rest",
    PREVIEW_NO_UNDO = "preview_no_undo",
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| {
        include_str!("../strings.toml")
            .parse()
            .expect("strings.toml parses; a test loads it")
    })
}

/// The string for `key` with each `{name}` filled in. A key missing from the file gives the key,
/// which a test rules out for every key above.
pub fn s(key: &str, args: &[(&str, &str)]) -> String {
    let mut text = table()
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or(key)
        .to_string();
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_a_string_and_every_string_a_key() {
        for key in ALL {
            assert!(table().contains_key(*key), "{key}");
        }
        for key in table().keys() {
            assert!(ALL.contains(&key.as_str()), "{key}");
        }
    }

    #[test]
    fn slots_are_filled() {
        assert_eq!(s(NO_CARD, &[("n", "2")]), "no card 2");
    }
}
