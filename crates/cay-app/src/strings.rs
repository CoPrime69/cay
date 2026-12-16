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
    TRAY_SETTINGS = "tray_settings",
    SET_TITLE = "set_title",
    SET_GENERAL = "set_general",
    SET_HOTKEYS = "set_hotkeys",
    SET_VOICE = "set_voice",
    SET_AGENTS = "set_agents",
    SET_MODELS = "set_models",
    SET_ABOUT = "set_about",
    SET_DONATION = "set_donation",
    DONATE_FAILED = "donate_failed",
    DONATE_ADULT = "donate_adult",
    DONATE_IN_INDIA = "donate_in_india",
    DONATE_TICK_BOTH = "donate_tick_both",
    DONATE_KEEP = "donate_keep",
    DONATE_AGREE = "donate_agree",
    DONATE_ON = "donate_on",
    DONATE_ON_DETAIL = "donate_on_detail",
    DONATE_OFF = "donate_off",
    DONATE_SURE = "donate_sure",
    DONATE_SURE_DETAIL = "donate_sure_detail",
    DONATE_DELETE_ALL = "donate_delete_all",
    DONATE_READ = "donate_read",
    DONATE_READ_ABOUT = "donate_read_about",
    DONATE_READY = "donate_ready",
    DONATE_LISTENING = "donate_listening",
    DONATE_RECORD = "donate_record",
    DONATE_DONE = "donate_done",
    DONATE_ANOTHER = "donate_another",
    DONATE_SKIP = "donate_skip",
    DONATE_CLIPS = "donate_clips",
    DONATE_NONE = "donate_none",
    DONATE_COMMAND = "donate_command",
    DONATE_CLIP = "donate_clip",
    DONATE_SHOW = "donate_show",
    DONATE_HIDE = "donate_hide",
    DONATE_PLAY_IT = "donate_play_it",
    DONATE_PLAY = "donate_play",
    DONATE_DELETE_IT = "donate_delete_it",
    DONATE_DELETE = "donate_delete",
    DONATE_MORE = "donate_more",
    AGE_NOW = "age_now",
    AGE_MINUTE = "age_minute",
    AGE_MINUTES = "age_minutes",
    AGE_HOUR = "age_hour",
    AGE_HOURS = "age_hours",
    AGE_DAY = "age_day",
    AGE_DAYS = "age_days",
    SET_CHANGE = "set_change",
    SET_DEFAULTS = "set_defaults",
    SET_REMOVE = "set_remove",
    SET_SAVE = "set_save",
    SET_OPEN = "set_open",
    SET_NOT_KEPT = "set_not_kept",
    SET_NOT_OPENED = "set_not_opened",
    SET_AUTOSTART = "set_autostart",
    SET_AUTOSTART_DETAIL = "set_autostart_detail",
    SET_AUTOSTART_FAILED = "set_autostart_failed",
    SET_PREVIEW = "set_preview",
    SET_PREVIEW_DETAIL = "set_preview_detail",
    SET_HOTKEY = "set_hotkey",
    SET_HOTKEY_DETAIL = "set_hotkey_detail",
    SET_STOP = "set_stop",
    SET_STOP_DETAIL = "set_stop_detail",
    SET_KEY_NONE = "set_key_none",
    SET_KEY_PRESS = "set_key_press",
    SET_KEY_PLAIN = "set_key_plain",
    SET_KEY_BUSY = "set_key_busy",
    SET_KEY_TAKEN = "set_key_taken",
    SET_CLOUD = "set_cloud",
    SET_CLOUD_ABOUT = "set_cloud_about",
    SET_CLOUD_ON = "set_cloud_on",
    SET_CLOUD_DETAIL = "set_cloud_detail",
    SET_KEY = "set_key",
    SET_KEY_DETAIL = "set_key_detail",
    SET_KEY_PASTE = "set_key_paste",
    SET_KEY_BAD = "set_key_bad",
    SET_KEY_STUCK = "set_key_stuck",
    SET_LANGUAGE = "set_language",
    SET_ENGLISH = "set_english",
    SET_ENGLISH_DETAIL = "set_english_detail",
    SET_MIC = "set_mic",
    SET_MIC_DEFAULT = "set_mic_default",
    SET_MIC_GONE = "set_mic_gone",
    SET_AGENTS_ON = "set_agents_on",
    SET_AGENTS_DETAIL = "set_agents_detail",
    SET_MODELS_ABOUT = "set_models_about",
    SET_INSTALLED = "set_installed",
    SET_MISSING = "set_missing",
    PART_SMALL_ROUTER = "part_small_router",
    PART_SMALL_ROUTER_DOES = "part_small_router_does",
    PART_ROUTER = "part_router",
    PART_ROUTER_DOES = "part_router_does",
    PART_SPEECH = "part_speech",
    PART_SPEECH_DOES = "part_speech_does",
    PART_CPU = "part_cpu",
    PART_GPU = "part_gpu",
    PART_BUILD_DOES = "part_build_does",
    TRAY_SETUP = "tray_setup",
    SET_KEY_HELD = "set_key_held",
    SET_DOWNLOAD_BUTTON = "set_download_button",
    SETUP_TITLE = "setup_title",
    SETUP_WELCOME = "setup_welcome",
    SETUP_WHAT = "setup_what",
    SETUP_PRIVATE = "setup_private",
    SETUP_START = "setup_start",
    SETUP_NEXT = "setup_next",
    SETUP_BACK = "setup_back",
    SETUP_FINISH = "setup_finish",
    SETUP_PC = "setup_pc",
    SETUP_GPU_DETAIL = "setup_gpu_detail",
    SETUP_NO_GPU = "setup_no_gpu",
    SETUP_NO_GPU_DETAIL = "setup_no_gpu_detail",
    SETUP_SIZE = "setup_size",
    SETUP_PICKED = "setup_picked",
    SETUP_CUSTOMISE = "setup_customise",
    SETUP_DOWNLOAD = "setup_download",
    SETUP_RETRY = "setup_retry",
    SETUP_NEEDED = "setup_needed",
    SETUP_NEEDED_DETAIL = "setup_needed_detail",
    SETUP_NEEDED_END = "setup_needed_end",
    SETUP_GRAPHICS = "setup_graphics",
    SETUP_GRAPHICS_DETAIL = "setup_graphics_detail",
    SETUP_SPEECH = "setup_speech",
    SETUP_SPEECH_DETAIL = "setup_speech_detail",
    SETUP_SPEECH_SLOW = "setup_speech_slow",
    SETUP_CUDA = "setup_cuda",
    SETUP_DOWNLOADING = "setup_downloading",
    SETUP_GO_ON = "setup_go_on",
    SETUP_STARTING = "setup_starting",
    SETUP_PROGRESS = "setup_progress",
    SETUP_CHECKING = "setup_checking",
    SETUP_FAILED = "setup_failed",
    SETUP_HERE = "setup_here",
    SETUP_HERE_DETAIL = "setup_here_detail",
    SETUP_ALMOST = "setup_almost",
    SETUP_WAITING = "setup_waiting",
    SETUP_WAITING_DETAIL = "setup_waiting_detail",
    SETUP_NOT_STARTED = "setup_not_started",
    SETUP_READY = "setup_ready",
    SETUP_TRY_SAY = "setup_try_say",
    SETUP_TRY_TYPE = "setup_try_type",
    SETUP_TRAY = "setup_tray",
    SETUP_AUTOSTART_DETAIL = "setup_autostart_detail",
    SETUP_STARTED = "setup_started",
    SET_VERSION = "set_version",
    SET_LICENCE = "set_licence",
    SET_SOURCE = "set_source",
    SET_SOURCE_DETAIL = "set_source_detail",
    SET_DATA = "set_data",
    SET_DATA_DETAIL = "set_data_detail",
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
