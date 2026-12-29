//! The island's state machine: what it shows, which input counts and when focus moves. Pure and
//! clock-injected, so every rule here runs without a window. It owns no OS object; `ui` carries out
//! its effects (docs/architecture.md, "Island").

mod field;
mod ring;

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};

use cay_core::exec::gate::ARM_DELAY;
use cay_platform::{
    Anchor, CardView, Chord, Control, ControlId, Icon, IslandInput, Key, MenuItem, Scene, Secret,
    StepState, StepView, TaskView, Trouble, View,
};
use cay_skill_api::card::{Card, CardBody, CardKind, Reply};
use cay_skill_api::ids::{CardId, TaskId};
use cay_skill_api::memory::MemoryId;
use cay_skill_api::skill::PreviewLine;

use self::field::TextField;
use crate::doctor::Picks;
use crate::donate::Wish;
use crate::keys::Provider;
use crate::prefs::Sounds;
use crate::settings::{Download, Link, State, Which};
use crate::strings::{self, s};

/// Done hides after this with no pointer over it.
pub const DONE_HIDE: Duration = Duration::from_secs(3);
/// A longer line stays this much per character instead (est., about 200 words a minute).
const READ_PER_CHAR: Duration = Duration::from_millis(60);

/// A pointer over a finished card keeps it this much longer, from when it came up or the pointer last
/// left. Not for good: one that only rests there isn't reading.
pub const HOVER_HOLD: Duration = Duration::from_secs(30);

fn done_hide(line: &str) -> Duration {
    DONE_HIDE.max(READ_PER_CHAR * line.chars().count() as u32)
}

/// Error hides after this with no pointer over it.
pub const ERROR_HIDE: Duration = Duration::from_secs(8);
/// Undo stays available for this long.
pub const UNDO_WINDOW: Duration = Duration::from_secs(30);

/// The tray menu's item ids; the first is also a left click on the icon.
pub const TRAY_OPEN: u32 = 1;
pub const TRAY_QUIT: u32 = 2;
pub const TRAY_PREVIEW: u32 = 3;
pub const TRAY_AGENTS: u32 = 4;
pub const TRAY_ENGLISH: u32 = 5;
pub const TRAY_CLOUD: u32 = 6;
pub const TRAY_SETTINGS: u32 = 7;
pub const TRAY_ERROR: u32 = 8;
pub const TRAY_NOT_GAME: u32 = 9;
pub const TRAY_FOLDED: u32 = 10;

/// What the tray menu turns on and off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    /// Say what would be done and do nothing.
    pub preview: bool,
    /// Let coding agents on this PC ask for tasks.
    pub agents: bool,
    /// The user speaks only English to Cay, never Hinglish.
    pub english: bool,
    /// OpenAI hears the user's commands, on the user's own key.
    pub cloud: bool,
    /// Write the timing log. It has no tray item.
    pub timings: bool,
    /// Write the debug log (`cay_skill_api::trail`). It has no tray item.
    pub debug_log: bool,
    /// Which cues play. It has no tray item.
    pub sounds: Sounds,
    /// The microphone closes after each command. It has no tray item, and nor has the next.
    pub one_command: bool,
    /// Nothing is said aloud.
    pub silent: bool,
}

/// `error`: there is a last error to show. `game`: what the island last went away for.
pub fn tray_menu(
    on: Switches,
    error: bool,
    game: Option<&str>,
    folded: &[CardKind],
) -> Vec<MenuItem> {
    let item = |id, key, checked| MenuItem {
        id,
        label: s(key, &[]),
        checked,
    };
    let mut items = vec![
        item(TRAY_OPEN, strings::TRAY_OPEN, false),
        item(TRAY_PREVIEW, strings::TRAY_PREVIEW, on.preview),
        item(TRAY_AGENTS, strings::TRAY_AGENTS, on.agents),
        item(TRAY_ENGLISH, strings::TRAY_ENGLISH, on.english),
        item(TRAY_CLOUD, strings::TRAY_CLOUD, on.cloud),
        item(TRAY_SETTINGS, strings::TRAY_SETTINGS, false),
        item(TRAY_QUIT, strings::TRAY_QUIT, false),
    ];
    if let Some(app) = game {
        items.insert(
            1,
            MenuItem {
                id: TRAY_NOT_GAME,
                label: s(strings::TRAY_NOT_GAME, &[("app", app)]),
                checked: false,
            },
        );
    }
    if error {
        items.insert(1, item(TRAY_ERROR, strings::TRAY_ERROR, false));
    }
    if !folded.is_empty() {
        items.insert(
            0,
            MenuItem {
                id: TRAY_FOLDED,
                label: cards_waiting(folded),
                checked: false,
            },
        );
    }
    items
}

/// What the folded cards are, in a few words.
fn cards_waiting(folded: &[CardKind]) -> String {
    let n = folded.len();
    let questions = folded.iter().filter(|k| **k == CardKind::Question).count();
    let key = match (n - questions, questions) {
        (1, 0) => strings::MESSAGE_WAITING,
        (_, 0) => strings::MESSAGES_WAITING,
        (0, 1) => strings::QUESTION_WAITING,
        (0, _) => strings::QUESTIONS_WAITING,
        _ => strings::THINGS_WAITING,
    };
    s(key, &[("n", &n.to_string())])
}

/// The menu before the first run is finished.
pub fn setup_menu() -> Vec<MenuItem> {
    let item = |id, key| MenuItem {
        id,
        label: s(key, &[]),
        checked: false,
    };
    vec![
        item(TRAY_SETTINGS, strings::TRAY_SETUP),
        item(TRAY_QUIT, strings::TRAY_QUIT),
    ]
}

const CONTROL_SEND: ControlId = ControlId(1);
/// Opens the folded cards.
const CONTROL_OPEN: ControlId = ControlId(5);
const CONTROL_STOP: ControlId = ControlId(2);
const CONTROL_UNDO: ControlId = ControlId(3);
const CONTROL_DETAILS: ControlId = ControlId(4);
/// Each task's own stop button, by its slot.
const TASK_BASE: u32 = 6;
/// A card's controls: its index times this, plus the offset below.
const CARD_CONTROLS: u32 = 16;
const CARD_BASE: u32 = 16;
const OFFSET_PRIMARY: u32 = 0;
const OFFSET_CANCEL: u32 = 1;
const OFFSET_OPTIONS: u32 = 2;
/// Opens the list of microphones; past any card's controls.
const CONTROL_MICS: ControlId = ControlId(0x1_0000);
/// Each row of that list: Windows' own choice, then the microphones that fit.
const MIC_BASE: u32 = CONTROL_MICS.0 + 1;
const MIC_ROWS: u32 = 9;
/// The line that says what is off normal.
const CONTROL_TROUBLE: ControlId = ControlId(0x2_0000);
/// Lists the tasks that run behind a card or the text box.
const CONTROL_TASKS: ControlId = ControlId(0x2_0001);
/// The line that says the microphone is open; ends the voice session.
const CONTROL_LIVE: ControlId = ControlId(0x2_0002);
/// How long that line shows what was heard (est.), and how much of it.
const HEARD_SHOWS: Duration = Duration::from_secs(4);
const HEARD_CHARS: usize = 40;

/// What "Show details" on an Error card opens: Cay's own words and numbers only, never anything the
/// user said, wrote or has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Details {
    pub code: String,
    /// The step's number and its skill's summary, if the failure was a step's.
    pub step: Option<(usize, Option<String>)>,
}

impl Details {
    fn lines(&self) -> Vec<String> {
        let step = self.step.as_ref().map(|(n, what)| {
            let n = n.to_string();
            match what {
                Some(w) => s(strings::DETAILS_STEP_WHAT, &[("n", &n), ("what", w)]),
                None => s(strings::DETAILS_STEP, &[("n", &n)]),
            }
        });
        let code = s(strings::DETAILS_CODE, &[("code", &self.code)]);
        step.into_iter().chain([code]).collect()
    }
}

/// What the coordinator tells the island.
pub enum UiEvent {
    /// Where the island opens next; what shows stays on its monitor.
    Anchor(Anchor),
    Listening {
        session: bool,
    },
    /// The capture ended with nothing to route, or the session did.
    ListeningEnded,
    /// What the user said in a session. `ignored`: it was not for Cay.
    Heard {
        said: String,
        ignored: bool,
    },
    OpenTextBox,
    /// A tap while a card shows: give it focus.
    FocusIsland,
    /// Words on their way to a skill; empty while speech is still being decoded.
    Thinking {
        transcript: String,
    },
    /// Show this card, or show it again if its id is already shown, armed anew.
    Card(Box<Card>),
    CardGone(CardId),
    /// The icon of the app this card is about has been read.
    Icon(CardId, Icon),
    /// A line under the cards.
    Note(String),
    /// What is off normal, by its string. It shows under whatever shows, and opens nothing by itself.
    Trouble(Option<&'static str>),
    /// The tasks whose card waited too long to stay open, every time that changes.
    Folded(Vec<(TaskId, CardKind)>),
    /// The microphones there are, asked for by `ListMics`.
    Mics(Mics),
    /// This task is over, however it went; what there is to say about it comes next.
    Ended(TaskId),
    /// What this task waits for, by its string, until it comes again with none.
    Waiting {
        task: TaskId,
        why: Option<&'static str>,
    },
    Progress {
        task: TaskId,
        title: String,
        steps: Vec<String>,
    },
    StepDone {
        task: TaskId,
        line: usize,
    },
    Done {
        task: TaskId,
        line: String,
        undo: bool,
    },
    Error {
        line: String,
    },
    /// The details of the `Error` that comes right after; an `Error` without them has none to show.
    Details(Details),
    /// The emergency stop fired.
    Stopped,
    Hide,
    /// A game has the whole screen, or no longer: nothing shows, and what comes waits.
    Withhold(bool),
    /// A task ended that shows nothing over a game.
    Quiet(TaskId),
    /// Open the Settings window, or bring it to the front.
    OpenSettings(Box<State>),
    /// What Settings shows has changed.
    Settings(Box<State>),
    /// How far a download is, for the Settings window.
    Download(Download),
}

// Lines and transcripts hold what the user said or typed, so `Debug` shows only the kind.
impl fmt::Debug for UiEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Anchor(_) => "Anchor",
            Self::Listening { .. } => "Listening",
            Self::ListeningEnded => "ListeningEnded",
            Self::Heard { .. } => "Heard",
            Self::OpenTextBox => "OpenTextBox",
            Self::FocusIsland => "FocusIsland",
            Self::Thinking { .. } => "Thinking",
            Self::Card(_) => "Card",
            Self::CardGone(_) => "CardGone",
            Self::Icon(..) => "Icon",
            Self::Note(_) => "Note",
            Self::Trouble(_) => "Trouble",
            Self::Progress { .. } => "Progress",
            Self::Waiting { .. } => "Waiting",
            Self::Ended(_) => "Ended",
            Self::Folded(_) => "Folded",
            Self::Mics(_) => "Mics",
            Self::StepDone { .. } => "StepDone",
            Self::Done { .. } => "Done",
            Self::Error { .. } => "Error",
            Self::Details(_) => "Details",
            Self::Stopped => "Stopped",
            Self::Hide => "Hide",
            Self::Withhold(_) => "Withhold",
            Self::Quiet(_) => "Quiet",
            Self::OpenSettings(_) => "OpenSettings",
            Self::Settings(_) => "Settings",
            Self::Download(_) => "Download",
        })
    }
}

/// What the island tells the coordinator. Each answer carries the time of the input that caused it,
/// so time spent in the channel never counts toward an arm delay.
#[derive(PartialEq)]
pub enum UiCommand {
    /// Enter on a typed line. `started`: its first key. `to_cards`: typed on a focused card, so it
    /// may be a reply; a line from the text box never is, since no card shows beside it.
    Line {
        text: String,
        started: Instant,
        at: Instant,
        to_cards: bool,
    },
    /// The card's button, Enter or its number.
    Press {
        card: CardId,
        at: Instant,
        held_when_shown: bool,
        full_text_shown: bool,
    },
    /// A question's option by number.
    Pick {
        n: u8,
        at: Instant,
    },
    /// Esc or the card's Cancel.
    Dismiss {
        card: CardId,
        at: Instant,
    },
    /// The text box closed with nothing routed.
    TextBoxClosed {
        esc: bool,
    },
    /// A click turned the listening island into the text box, so the capture stops.
    ListeningToTyping,
    /// The microphone may close.
    EndSession,
    /// Esc on a focused Thinking island.
    CancelThinking,
    Undo(TaskId),
    /// The tray's Preview only item.
    TogglePreview,
    /// The tray's coding agents item.
    ToggleAgents,
    /// The tray's English only item.
    ToggleEnglish,
    ToggleSessions,
    ToggleAloud,
    ToggleCloud,
    /// Ctrl+, or the tray's Settings item.
    OpenSettings,
    /// Open it on the page that can mend what is off normal, which this string names.
    Mend(&'static str),
    SettingsClosed,
    ToggleAutostart,
    SetHotkey(Which, Chord),
    DefaultHotkeys,
    /// The microphone list opened; `UiEvent::Mics` answers.
    ListMics,
    /// A microphone by its name; `None` follows Windows.
    SetMic(Option<String>),
    SetSounds(Sounds),
    /// The tray's "{app} isn't a game".
    NotAGame,
    /// Takes a program off that list.
    MayBeAGame(String),
    /// The tray's "Show the last error".
    ShowLastError,
    /// Who plans, as `crate::planner::Choice` reads it; `None` is nobody.
    SetPlanner(Option<String>),
    /// Something to keep in memory, in the place of the one given if it changes that.
    Remember(String, Option<MemoryId>),
    Forget(MemoryId),
    /// One of the user's keys, for Credential Manager.
    SaveKey(Provider, Secret),
    ForgetKey(Provider),
    /// A press on the voice donation page.
    Donate(Wish),
    Open(Link),
    /// Fetch what is missing: for these picks, or what suits this PC.
    Download(Option<Picks>),
    /// The first run is over.
    FinishSetup {
        autostart: bool,
    },
    /// The stop button.
    Stop,
    /// Show the folded cards again.
    Unfold,
    /// One task's own stop button.
    StopTask(TaskId),
    /// The island no longer needs focus: put it back where it was.
    ReleaseFocus,
    /// The island has been hidden for minutes.
    Dormant,
    /// A program took the whole screen or gave it back: see if it is a game.
    LookAtFront,
    Quit,
}

impl fmt::Debug for UiCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Line { .. } => "Line",
            Self::Press { .. } => "Press",
            Self::Pick { .. } => "Pick",
            Self::Dismiss { .. } => "Dismiss",
            Self::TextBoxClosed { .. } => "TextBoxClosed",
            Self::ListeningToTyping => "ListeningToTyping",
            Self::EndSession => "EndSession",
            Self::CancelThinking => "CancelThinking",
            Self::Undo(_) => "Undo",
            Self::TogglePreview => "TogglePreview",
            Self::ToggleAgents => "ToggleAgents",
            Self::ToggleEnglish => "ToggleEnglish",
            Self::ToggleSessions => "ToggleSessions",
            Self::ToggleAloud => "ToggleAloud",
            Self::ToggleCloud => "ToggleCloud",
            Self::OpenSettings => "OpenSettings",
            Self::Mend(_) => "Mend",
            Self::SettingsClosed => "SettingsClosed",
            Self::ToggleAutostart => "ToggleAutostart",
            Self::SetHotkey(..) => "SetHotkey",
            Self::DefaultHotkeys => "DefaultHotkeys",
            Self::ListMics => "ListMics",
            Self::SetMic(_) => "SetMic",
            Self::SetSounds(_) => "SetSounds",
            Self::ShowLastError => "ShowLastError",
            Self::NotAGame => "NotAGame",
            Self::MayBeAGame(_) => "MayBeAGame",
            Self::SetPlanner(_) => "SetPlanner",
            Self::Remember(..) => "Remember",
            Self::Forget(_) => "Forget",
            Self::SaveKey(..) => "SaveKey",
            Self::ForgetKey(_) => "ForgetKey",
            Self::Donate(_) => "Donate",
            Self::Open(_) => "Open",
            Self::Download(_) => "Download",
            Self::FinishSetup { .. } => "FinishSetup",
            Self::Stop => "Stop",
            Self::Unfold => "Unfold",
            Self::StopTask(_) => "StopTask",
            Self::ReleaseFocus => "ReleaseFocus",
            Self::Dormant => "Dormant",
            Self::LookAtFront => "LookAtFront",
            Self::Quit => "Quit",
        })
    }
}

/// What the UI thread must do, in order.
#[derive(Debug)]
pub enum Effect {
    Show(Anchor, Box<Scene>),
    Hide,
    TakeFocus,
    Send(UiCommand),
}

/// The microphones the user can pick from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mics {
    /// What Windows uses, if it has one.
    pub default: Option<String>,
    pub names: Vec<String>,
    /// The one in use, by its place in `names`; `None` follows Windows.
    pub picked: Option<usize>,
}

impl Mics {
    fn rows(&self) -> Vec<String> {
        let default = match &self.default {
            Some(name) => s(strings::MIC_MENU_DEFAULT, &[("name", name)]),
            None => s(strings::SET_MIC_DEFAULT, &[]),
        };
        let names = self.names.iter().cloned();
        std::iter::once(default)
            .chain(names)
            .take(MIC_ROWS as usize)
            .collect()
    }

    fn on(&self) -> usize {
        self.picked.map_or(0, |i| i + 1)
    }
}

/// What the user drives directly; it stays on top of everything else.
enum Open {
    None,
    Listening,
    Typing(TextField),
    /// The tasks under way, over the cards, or over the text box with what was typed in it.
    Tasks(Option<TextField>),
}

/// A task under way.
struct Run {
    task: TaskId,
    title: String,
    steps: Vec<(String, bool)>,
    /// Which of the task buttons is its own, for as long as it runs: the rows move up when a task
    /// ends, and a click on its way must not stop another.
    slot: u32,
    /// It has ended, and what came of it is on its way.
    over: bool,
}

/// What shows when nothing is open and no card waits.
enum Base {
    Hidden,
    Thinking {
        transcript: String,
    },
    Progress(Run),
    Done {
        task: TaskId,
        line: String,
        undo_until: Option<Instant>,
        since: Instant,
    },
    Error {
        line: String,
        details: Option<Details>,
        /// They are showing.
        open: bool,
        since: Instant,
    },
}

/// A card and when the user could first see it.
struct Shown {
    card: Box<Card>,
    /// Its app's icon, once read; until then it has a letter.
    icon: Option<Icon>,
    /// `None` while it waits behind the text box or the listening island. Its first frame's time
    /// once that frame has been presented.
    shown_at: Option<Instant>,
    /// That frame has been presented. Nothing counts before: the window may take long to draw it.
    framed: bool,
    /// Keys down when it appeared; they count for nothing until they come up.
    held: HashSet<Key>,
    full_seen: bool,
}

/// A voice session, whose microphone stays open whatever shows.
#[derive(Default)]
struct Live {
    /// The line for what was last heard, and until when it shows.
    heard: Option<(String, Instant)>,
}

/// What each status means and what to do about it.
fn why(status: &str) -> &'static str {
    match status {
        strings::STATUS_NO_MIC => strings::WHY_NO_MIC,
        strings::STATUS_PLANNER_OFF => strings::WHY_PLANNER_OFF,
        strings::STATUS_PLANNER_SIGNED_OUT => strings::WHY_PLANNER_SIGNED_OUT,
        strings::STATUS_PLANNER_KEY => strings::WHY_PLANNER_KEY,
        strings::STATUS_PLANNER_LIMIT => strings::WHY_PLANNER_LIMIT,
        strings::STATUS_PLANNER_MISSING => strings::WHY_PLANNER_MISSING,
        strings::STATUS_PLANNER_UNREACHABLE => strings::WHY_PLANNER_UNREACHABLE,
        strings::STATUS_MEMORY_LIMIT => strings::WHY_MEMORY_LIMIT,
        strings::STATUS_CARD_FAILED => strings::WHY_CARD_FAILED,
        _ => strings::WHY_GPU_BUSY,
    }
}

pub struct Island {
    open: Open,
    base: Base,
    live: Option<Live>,
    /// The line the last frame had for it.
    live_shown: Option<String>,
    cards: Vec<Shown>,
    note: Option<String>,
    /// The tasks that run while something else shows, the latest last.
    behind: Vec<Run>,
    /// The tasks whose card is folded away.
    folded: Vec<(TaskId, CardKind)>,
    /// What each waiting task waits for.
    waits: Vec<(TaskId, &'static str)>,
    /// A reply being typed on a focused card, and its first key's time.
    reply: Option<(TextField, Instant)>,
    /// The list of microphones, open over the text box.
    mics: Option<Mics>,
    /// The control Tab moved to.
    ring: Option<ring::Ring>,
    /// The ring in the last frame asked for.
    ring_shown: Option<ControlId>,
    /// And what it said the task waits for.
    wait_shown: Option<&'static str>,
    /// What is off normal, and what the last frame said of it.
    trouble: Option<&'static str>,
    trouble_shown: Option<&'static str>,
    /// How many tasks the last frame said run behind what shows.
    tasks_shown: usize,
    /// For the `Error` that comes next.
    details: Option<Details>,
    focused: bool,
    /// Focus was asked for by a click on the Thinking island or an Error card.
    click_focus: bool,
    release_sent: bool,
    pointer: bool,
    /// Keys seen going down and not yet up.
    down: HashSet<Key>,
    /// The last line sent, for ↑.
    last_line: Option<String>,
    anchor: Anchor,
    /// Where the next opening goes.
    next_anchor: Anchor,
    version: u64,
    /// What is on screen; `None` while hidden.
    on_screen: Option<View>,
    /// A game has the whole screen.
    withheld: bool,
    /// What ended behind it, shown one after the other when the island is back.
    later: VecDeque<Base>,
    /// Focus asked for while withheld, as by a click on the tray that takes the game away.
    focus_due: bool,
}

impl Default for Island {
    fn default() -> Self {
        Self::new()
    }
}

impl Island {
    pub fn new() -> Island {
        Island {
            open: Open::None,
            base: Base::Hidden,
            live: None,
            live_shown: None,
            cards: Vec::new(),
            note: None,
            behind: Vec::new(),
            folded: Vec::new(),
            waits: Vec::new(),
            reply: None,
            mics: None,
            ring: None,
            ring_shown: None,
            wait_shown: None,
            trouble: None,
            trouble_shown: None,
            tasks_shown: 0,
            details: None,
            focused: false,
            click_focus: false,
            release_sent: false,
            pointer: false,
            down: HashSet::new(),
            last_line: None,
            anchor: Anchor::Primary,
            next_anchor: Anchor::Primary,
            version: 0,
            on_screen: None,
            withheld: false,
            later: VecDeque::new(),
            focus_due: false,
        }
    }

    /// What shows now, drawn or not.
    pub fn scene(&self) -> Scene {
        self.scene_of(self.view())
    }

    /// When `on_wake` must next run; `None` means nothing is timed.
    pub fn next_wake(&self) -> Option<Instant> {
        let heard = self.live.as_ref().and_then(|l| l.heard.as_ref());
        let heard = heard.map(|(_, until)| *until);
        if !matches!(self.open, Open::None) || !self.cards.is_empty() {
            return heard;
        }
        let undo_ends = match &self.base {
            Base::Done { undo_until, .. } => *undo_until,
            _ => None,
        };
        self.hides_at()
            .into_iter()
            .chain(undo_ends)
            .chain(heard)
            .min()
    }

    /// When a finished card goes by itself.
    fn hides_at(&self) -> Option<Instant> {
        let held = if self.pointer {
            HOVER_HOLD
        } else {
            Duration::ZERO
        };
        match &self.base {
            Base::Done { since, line, .. } => Some(*since + done_hide(line) + held),
            Base::Error { since, .. } if !self.focused => Some(*since + ERROR_HIDE + held),
            _ => None,
        }
    }

    /// The time from `next_wake` came, or something else woke the UI thread.
    pub fn on_wake(&mut self, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let on_top = matches!(self.open, Open::None) && self.cards.is_empty();
        if on_top && self.hides_at().is_some_and(|at| now >= at) {
            self.base = Base::Hidden;
        }
        if let Some(live) = &mut self.live {
            live.heard.take_if(|(_, until)| now >= *until);
        }
        if let Base::Done { undo_until, .. } = &mut self.base
            && undo_until.is_some_and(|u| now >= u)
        {
            *undo_until = None;
        }
        self.settle(now, &mut out);
        out
    }

    pub fn on_event(&mut self, e: UiEvent, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        let details = self.details.take();
        match e {
            UiEvent::Anchor(a) => self.next_anchor = a,
            UiEvent::Listening { session: true } => {
                self.clear_finished();
                self.open = Open::None;
                self.live = Some(Live::default());
            }
            UiEvent::Listening { session: false } => {
                self.clear_finished();
                self.live = None;
                self.open = Open::Listening;
            }
            UiEvent::ListeningEnded => {
                self.live = None;
                if matches!(self.open, Open::Listening) {
                    self.open = Open::None;
                }
            }
            UiEvent::Heard { said, ignored } => {
                if let Some(live) = &mut self.live {
                    let mut short: String = said.chars().take(HEARD_CHARS).collect();
                    if short.len() < said.len() {
                        short.push('…');
                    }
                    let key = if ignored {
                        strings::LIVE_IGNORED
                    } else {
                        strings::LIVE_HEARD
                    };
                    live.heard = Some((s(key, &[("said", &short)]), now + HEARD_SHOWS));
                }
            }
            UiEvent::OpenTextBox => self.open_text_box(&mut out),
            UiEvent::FocusIsland => {
                self.close_tasks();
                if !self.cards.is_empty() {
                    self.take_focus(&mut out);
                } else if matches!(self.base, Base::Error { .. }) {
                    self.click_focus = true;
                    self.take_focus(&mut out);
                }
            }
            UiEvent::Thinking { transcript } => {
                self.click_focus &= matches!(self.base, Base::Thinking { .. });
                self.put(Base::Thinking { transcript });
            }
            UiEvent::Card(card) => {
                let id = card.id;
                self.note = None;
                if matches!(self.open, Open::Tasks(None)) {
                    self.close_tasks();
                }
                let shown = Shown {
                    card,
                    icon: None,
                    shown_at: None,
                    framed: false,
                    held: HashSet::new(),
                    full_seen: false,
                };
                match self.cards.iter_mut().find(|c| c.card.id == id) {
                    Some(c) => {
                        let icon = c.icon.take();
                        *c = Shown { icon, ..shown };
                    }
                    None => self.cards.push(shown),
                }
            }
            UiEvent::CardGone(id) => {
                self.note = None;
                let before = self.cards.len();
                self.cards.retain(|c| c.card.id != id);
                if self.cards.is_empty() {
                    self.reply = None;
                }
                // The rest moved, so a click on its way may land on one it was not meant for.
                if self.cards.len() != before {
                    for c in &mut self.cards {
                        c.shown_at = None;
                        c.framed = false;
                    }
                }
            }
            // One for a card that has gone came too late.
            UiEvent::Icon(id, icon) => {
                if let Some(c) = self.cards.iter_mut().find(|c| c.card.id == id) {
                    c.icon = Some(icon);
                }
            }
            UiEvent::Note(line) => self.note = Some(line),
            UiEvent::Trouble(key) => self.trouble = key,
            UiEvent::Waiting { task, why } => {
                self.waits.retain(|(t, _)| *t != task);
                self.waits.extend(why.map(|w| (task, w)));
            }
            UiEvent::Progress { task, title, steps } => {
                let steps = steps.into_iter().map(|l| (l, false)).collect();
                if let Some(run) = self.run(task) {
                    (run.title, run.steps) = (title, steps);
                } else {
                    let slot = (0..).find(|n| self.runs().all(|r| r.slot != *n));
                    self.put(Base::Progress(Run {
                        task,
                        title,
                        steps,
                        slot: slot.unwrap_or_default(),
                        over: false,
                    }));
                }
            }
            UiEvent::Folded(cards) => self.folded = cards,
            // One for a text box that has closed came too late.
            UiEvent::Mics(mics) => {
                if matches!(self.open, Open::Typing(_)) {
                    self.ring = self.ring_at(ControlId(MIC_BASE + mics.on() as u32));
                    self.mics = Some(mics);
                }
            }
            UiEvent::Ended(task) => {
                self.end(task);
            }
            UiEvent::StepDone { task, line } => {
                if let Some(run) = self.run(task)
                    && let Some(step) = run.steps.get_mut(line)
                {
                    step.1 = true;
                }
            }
            UiEvent::Done { task, line, undo } if self.withheld => {
                self.ended_unseen(Some(task));
                self.wait(Base::Done {
                    task,
                    line,
                    undo_until: undo.then_some(now + UNDO_WINDOW),
                    since: now,
                });
            }
            UiEvent::Error { line } if self.withheld => {
                self.ended_unseen(None);
                self.click_focus = false;
                self.wait(Base::Error {
                    line,
                    details,
                    open: false,
                    since: now,
                });
            }
            UiEvent::Quiet(task) => self.ended_unseen(Some(task)),
            UiEvent::Withhold(on) => {
                self.withheld = on;
                if on {
                    // The window has gone already, and what was typed on a card with it.
                    self.on_screen = None;
                    self.reply = None;
                    self.ring = None;
                } else if std::mem::take(&mut self.focus_due) {
                    out.push(Effect::TakeFocus);
                }
            }
            UiEvent::Done { task, line, undo } => {
                self.end(task);
                self.put(Base::Done {
                    task,
                    line,
                    undo_until: undo.then_some(now + UNDO_WINDOW),
                    since: now,
                });
            }
            UiEvent::Error { line } => {
                self.click_focus = false;
                self.put(Base::Error {
                    line,
                    details,
                    open: false,
                    since: now,
                });
            }
            UiEvent::Details(d) => self.details = Some(d),
            UiEvent::Stopped => {
                let showing =
                    !self.withheld && (!self.cards.is_empty() || self.runs().next().is_some());
                self.behind.clear();
                self.folded.clear();
                self.open = Open::None;
                self.cards.clear();
                self.reply = None;
                self.base = if showing {
                    Base::Done {
                        task: TaskId(0),
                        line: s(strings::STOPPED, &[]),
                        undo_until: None,
                        since: now,
                    }
                } else {
                    Base::Hidden
                };
            }
            UiEvent::Hide => {
                self.open = Open::None;
                self.base = Base::Hidden;
            }
            UiEvent::OpenSettings(_) | UiEvent::Settings(_) | UiEvent::Download(_) => {}
        }
        self.settle(now, &mut out);
        out
    }

    pub fn on_input(&mut self, input: IslandInput, now: Instant) -> Vec<Effect> {
        let mut out = Vec::new();
        match input {
            IslandInput::Key { key, mods, repeat } => {
                if self.focused {
                    let first = self.down.insert(key);
                    let repeat = repeat || !first;
                    if !self.ring_key(key, mods, repeat, now, &mut out) {
                        self.on_key(key, mods.ctrl, mods.alt, repeat, now, &mut out);
                    }
                }
            }
            IslandInput::KeyUp(key) => {
                self.down.remove(&key);
                for c in &mut self.cards {
                    c.held.remove(&key);
                }
            }
            IslandInput::Char { c, repeat } => {
                if self.focused && !self.ring_char(c) {
                    self.on_char(c, repeat, now, &mut out);
                }
            }
            IslandInput::Control(id) => self.on_control(id, now, &mut out),
            IslandInput::ClickBody => self.on_click_body(&mut out),
            IslandInput::SetText(text) => {
                if let Open::Typing(field) = &mut self.open
                    && self.mics.is_none()
                {
                    field.set(&text, now);
                }
            }
            IslandInput::Pointer(on) => {
                self.pointer = on;
                // A pointer that leaves gives the card its time again.
                if !on {
                    match &mut self.base {
                        Base::Done { since, .. } | Base::Error { since, .. } => *since = now,
                        _ => {}
                    }
                }
            }
            IslandInput::Focus { focused, held } => {
                self.focused = focused;
                if focused {
                    self.release_sent = false;
                    self.down.extend(held.iter().copied());
                    for c in &mut self.cards {
                        c.held.extend(held.iter().copied());
                    }
                } else {
                    self.down.clear();
                    // Their keys may come up unseen now; a new focus reads what is down again.
                    for c in &mut self.cards {
                        c.held.clear();
                    }
                    self.click_focus = false;
                    self.ring = None;
                    // As when a pointer leaves.
                    if let Base::Error { since, .. } = &mut self.base {
                        *since = now;
                    }
                    self.close_tasks();
                    if matches!(self.open, Open::Typing(_)) {
                        self.open = Open::None;
                        out.push(Effect::Send(UiCommand::TextBoxClosed { esc: false }));
                    }
                }
            }
            IslandInput::Viewed { version, at_end } => {
                // A frame of what is on top of the cards says nothing about them: `settle` below
                // clears this for a card that is behind something.
                if version == self.version {
                    for c in &mut self.cards {
                        if !c.framed {
                            c.framed = true;
                            c.shown_at = Some(now);
                        }
                        c.full_seen |= at_end;
                    }
                }
            }
            IslandInput::Tray(TRAY_OPEN) => {
                if self.cards.is_empty() {
                    self.open_text_box(&mut out);
                } else {
                    self.take_focus(&mut out);
                }
            }
            IslandInput::Tray(TRAY_FOLDED) => out.push(Effect::Send(UiCommand::Unfold)),
            IslandInput::Tray(TRAY_ERROR) => out.push(Effect::Send(UiCommand::ShowLastError)),
            IslandInput::Tray(TRAY_NOT_GAME) => out.push(Effect::Send(UiCommand::NotAGame)),
            IslandInput::Tray(TRAY_QUIT) => out.push(Effect::Send(UiCommand::Quit)),
            IslandInput::Tray(TRAY_PREVIEW) => out.push(Effect::Send(UiCommand::TogglePreview)),
            IslandInput::Tray(TRAY_AGENTS) => out.push(Effect::Send(UiCommand::ToggleAgents)),
            IslandInput::Tray(TRAY_ENGLISH) => out.push(Effect::Send(UiCommand::ToggleEnglish)),
            IslandInput::Tray(TRAY_CLOUD) => out.push(Effect::Send(UiCommand::ToggleCloud)),
            IslandInput::Tray(TRAY_SETTINGS) => out.push(Effect::Send(UiCommand::OpenSettings)),
            IslandInput::Tray(_) => {}
            IslandInput::Dormant => out.push(Effect::Send(UiCommand::Dormant)),
            IslandInput::ScreenTaken => out.push(Effect::Send(UiCommand::LookAtFront)),
            // The Settings window is not the island's (`crate::ui`).
            IslandInput::Page(_) => {}
        }
        self.settle(now, &mut out);
        out
    }

    #[cfg(test)]
    fn shown_cards(&self) -> Vec<CardId> {
        self.cards
            .iter()
            .filter(|c| c.shown_at.is_some())
            .map(|c| c.card.id)
            .collect()
    }

    fn open_text_box(&mut self, out: &mut Vec<Effect>) {
        self.clear_finished();
        self.close_tasks();
        if !matches!(self.open, Open::Typing(_)) {
            self.open = Open::Typing(TextField::default());
        }
        self.take_focus(out);
    }

    fn take_focus(&mut self, out: &mut Vec<Effect>) {
        if self.withheld {
            self.focus_due = true;
        } else {
            out.push(Effect::TakeFocus);
        }
    }

    /// A task, or a command that became none, ended behind a game: it is no longer under way, and an
    /// older one waiting there can no longer be undone.
    fn ended_unseen(&mut self, ended: Option<TaskId>) {
        if !matches!(&self.base, Base::Progress(run) if !run.over && ended != Some(run.task)) {
            self.base = Base::Hidden;
        }
        if ended.is_some() {
            for b in &mut self.later {
                if let Base::Done { undo_until, .. } = b {
                    *undo_until = None;
                }
            }
        }
    }

    /// Keeps what ended for later. The same thing said twice is said once.
    fn wait(&mut self, b: Base) {
        let said = |b: &Base| match b {
            Base::Done { line, .. } | Base::Error { line, .. } => Some(line.clone()),
            _ => None,
        };
        self.later.retain(|old| said(old) != said(&b));
        self.later.push_back(b);
    }

    /// What waited behind a game, once nothing else shows.
    fn show_waiting(&mut self, now: Instant) {
        let free = matches!((&self.open, &self.base), (Open::None, Base::Hidden));
        if self.withheld || !free || !self.cards.is_empty() {
            return;
        }
        let Some(mut next) = self.later.pop_front() else {
            return;
        };
        match &mut next {
            Base::Done {
                since, undo_until, ..
            } => {
                *since = now;
                undo_until.take_if(|u| now >= *u);
            }
            Base::Error { since, .. } => *since = now,
            _ => {}
        }
        self.base = next;
    }

    /// A new command hides what the last one finished with.
    fn clear_finished(&mut self) {
        if matches!(self.base, Base::Done { .. } | Base::Error { .. }) {
            self.base = Base::Hidden;
        }
    }

    fn on_key(
        &mut self,
        key: Key,
        ctrl: bool,
        alt: bool,
        repeat: bool,
        now: Instant,
        out: &mut Vec<Effect>,
    ) {
        if key == Key::Char(',') && ctrl && !alt {
            if !repeat {
                out.push(Effect::Send(UiCommand::OpenSettings));
            }
            return;
        }
        if self.mics.is_some() {
            match key {
                Key::Escape => self.close_mics(),
                Key::Down | Key::Up if !ctrl && !alt => self.tab(key == Key::Up),
                _ => {}
            }
            return;
        }
        if matches!(self.open, Open::Tasks(_)) {
            if key == Key::Escape {
                self.close_tasks();
            }
            return;
        }
        if let Open::Typing(field) = &mut self.open {
            match key {
                Key::Char('m') if alt && !ctrl => {
                    if !repeat {
                        out.push(Effect::Send(UiCommand::ListMics));
                    }
                }
                Key::Enter if !ctrl && !alt && !repeat => self.send_line(now, out),
                Key::Escape => {
                    self.open = Open::None;
                    out.push(Effect::Send(UiCommand::TextBoxClosed { esc: true }));
                }
                Key::Up => {
                    if let Some(last) = &self.last_line {
                        field.set(last, now);
                    }
                }
                Key::Char('z') if ctrl => field.undo(),
                other => field.key(other),
            }
            return;
        }
        if self.on_top_cards() {
            self.on_card_key(key, ctrl || alt, repeat, now, out);
            return;
        }
        if key == Key::Escape && self.focused {
            match self.base {
                Base::Thinking { .. } => {
                    out.push(Effect::Send(UiCommand::CancelThinking));
                    self.base = Base::Hidden;
                }
                Base::Done { .. } | Base::Error { .. } => self.base = Base::Hidden,
                _ => {}
            }
        }
    }

    fn on_card_key(
        &mut self,
        key: Key,
        modified: bool,
        repeat: bool,
        now: Instant,
        out: &mut Vec<Effect>,
    ) {
        if let Some((field, _)) = &mut self.reply {
            match key {
                Key::Enter if !repeat && !modified => self.send_reply(now, out),
                Key::Escape => self.reply = None,
                other => field.key(other),
            }
            return;
        }
        // Enter and Esc answer one card only: with several, say the number.
        let [only] = self.cards.as_slice() else {
            return;
        };
        let id = only.card.id;
        match key {
            Key::Enter if !modified => self.press(id, Key::Enter, repeat, now, out),
            Key::Escape if self.armed(only, now) => {
                out.push(Effect::Send(UiCommand::Dismiss { card: id, at: now }));
            }
            _ => {}
        }
    }

    fn on_char(&mut self, c: char, repeat: bool, now: Instant, out: &mut Vec<Effect>) {
        if self.mics.is_some() {
            let digit = c.to_digit(10).filter(|n| (1..=MIC_ROWS).contains(n));
            if let Some(n) = digit.filter(|_| !repeat) {
                self.on_control(ControlId(MIC_BASE + n - 1), now, out);
            }
            return;
        }
        if let Open::Typing(field) = &mut self.open {
            field.insert(c, now);
            return;
        }
        if !self.on_top_cards() || repeat {
            return;
        }
        if let Some((field, _)) = &mut self.reply {
            field.insert(c, now);
            return;
        }
        let digit = c.to_digit(10).filter(|n| (1..=9).contains(n));
        // The number of "Chat about this", the row after the choices.
        if let [only] = self.cards.as_slice()
            && let n @ 1.. = choices(&only.card)
            && digit == u32::try_from(n + 1).ok()
        {
            if self.armed(only, now) {
                self.reply = Some((TextField::default(), now));
            }
            return;
        }
        // An answer in words may start with a number that is no option's.
        let words =
            |c: &Shown| matches!(&c.card.accepts, Reply::Words(n) if Some(u32::from(*n)) < digit);
        let words = matches!(self.cards.as_slice(), [only] if words(only));
        if let Some(n) = digit.filter(|_| !words) {
            self.number(n as u8, now, out);
        } else if !c.is_whitespace() {
            let mut field = TextField::default();
            field.insert(c, now);
            self.reply = Some((field, now));
        }
    }

    /// A number answers the card with that number, or a question's option.
    fn number(&mut self, n: u8, now: Instant, out: &mut Vec<Effect>) {
        let key = Key::Char(char::from(b'0' + n));
        if let Some(id) = self
            .cards
            .iter()
            .find(|c| c.card.number == Some(n))
            .map(|c| c.card.id)
        {
            self.press(id, key, false, now, out);
            return;
        }
        let open = self.cards.iter().find(|c| match &c.card.accepts {
            Reply::Number(r) => r.contains(&n),
            Reply::Words(options) => (1..=*options).contains(&n),
            _ => false,
        });
        if let Some(c) = open
            && self.armed(c, now)
            && !c.held.contains(&key)
        {
            out.push(Effect::Send(UiCommand::Pick { n, at: now }));
        }
    }

    fn on_control(&mut self, id: ControlId, now: Instant, out: &mut Vec<Effect>) {
        match id {
            CONTROL_SEND => {
                if matches!(self.open, Open::Typing(_)) {
                    self.send_line(now, out);
                }
            }
            CONTROL_MICS => {
                if matches!(self.open, Open::Typing(_)) && self.mics.is_none() {
                    out.push(Effect::Send(UiCommand::ListMics));
                    self.take_focus(out);
                }
            }
            ControlId(n) if (MIC_BASE..MIC_BASE + MIC_ROWS).contains(&n) => {
                let Some(mics) = &self.mics else {
                    return;
                };
                let row = (n - MIC_BASE) as usize;
                if row >= mics.rows().len() {
                    return;
                }
                if row != mics.on() {
                    let name = row.checked_sub(1).map(|i| mics.names[i].clone());
                    out.push(Effect::Send(UiCommand::SetMic(name)));
                }
                self.close_mics();
            }
            CONTROL_TASKS => {
                let typed = match std::mem::replace(&mut self.open, Open::None) {
                    Open::Typing(field) => Some(field),
                    Open::None if !self.cards.is_empty() => None,
                    other => {
                        self.open = other;
                        return;
                    }
                };
                self.open = Open::Tasks(typed);
                self.ring = None;
                self.take_focus(out);
            }
            CONTROL_STOP => {
                let listed = matches!(self.open, Open::Tasks(_));
                if listed || matches!(self.base, Base::Progress(_)) {
                    out.push(Effect::Send(UiCommand::Stop));
                }
            }
            ControlId(n) if (TASK_BASE..CARD_BASE).contains(&n) => {
                let run = self.runs().find(|r| r.slot == n - TASK_BASE);
                if let Some(run) = run.filter(|r| !r.over) {
                    out.push(Effect::Send(UiCommand::StopTask(run.task)));
                }
            }
            CONTROL_OPEN => out.push(Effect::Send(UiCommand::Unfold)),
            CONTROL_LIVE => out.push(Effect::Send(UiCommand::EndSession)),
            CONTROL_TROUBLE => {
                out.extend(self.trouble.map(|key| Effect::Send(UiCommand::Mend(key))));
            }
            CONTROL_UNDO => {
                if let Base::Done {
                    task,
                    undo_until: Some(_),
                    ..
                } = self.base
                {
                    out.push(Effect::Send(UiCommand::Undo(task)));
                    self.base = Base::Hidden;
                }
            }
            CONTROL_DETAILS => {
                if let Base::Error {
                    details: Some(_),
                    open,
                    since,
                    ..
                } = &mut self.base
                {
                    *open = !*open;
                    // There is more to read now, or the user is at it.
                    *since = now;
                }
            }
            ControlId(n) if n >= CARD_BASE && self.on_top_cards() => {
                let (index, offset) = (
                    (n - CARD_BASE) / CARD_CONTROLS,
                    (n - CARD_BASE) % CARD_CONTROLS,
                );
                let Some(c) = self.cards.get(index as usize) else {
                    return;
                };
                if !self.armed(c, now) {
                    return;
                }
                let card = c.card.id;
                match offset {
                    OFFSET_PRIMARY => out.push(Effect::Send(UiCommand::Press {
                        card,
                        at: now,
                        held_when_shown: false,
                        full_text_shown: c.full_seen,
                    })),
                    OFFSET_CANCEL => out.push(Effect::Send(UiCommand::Dismiss { card, at: now })),
                    // "Chat about this", the last one.
                    option if (option - OFFSET_OPTIONS) as usize == choices(&c.card) => {
                        self.reply
                            .get_or_insert_with(|| (TextField::default(), now));
                        out.push(Effect::TakeFocus);
                    }
                    option => out.push(Effect::Send(UiCommand::Pick {
                        n: (option - OFFSET_OPTIONS + 1) as u8,
                        at: now,
                    })),
                }
            }
            _ => {}
        }
    }

    /// Back to the text box and what was typed in it.
    /// Back to what the list of tasks was opened over.
    fn close_tasks(&mut self) {
        if let Open::Tasks(typed) = &mut self.open {
            self.open = typed.take().map_or(Open::None, Open::Typing);
            self.ring = None;
        }
    }

    fn close_mics(&mut self) {
        self.mics = None;
        self.ring = None;
    }

    /// Only a click into a card, an error or the listening or Thinking island moves focus.
    fn on_click_body(&mut self, out: &mut Vec<Effect>) {
        self.ring = None;
        if matches!(self.open, Open::Tasks(_)) {
            self.close_tasks();
        } else if matches!(self.open, Open::Listening) {
            self.open = Open::Typing(TextField::default());
            out.push(Effect::TakeFocus);
            out.push(Effect::Send(UiCommand::ListeningToTyping));
        } else if self.on_top_cards() || matches!(self.open, Open::Typing(_)) {
            out.push(Effect::TakeFocus);
        } else if matches!(self.base, Base::Thinking { .. } | Base::Error { .. }) {
            self.click_focus = true;
            out.push(Effect::TakeFocus);
        } else if matches!(self.base, Base::Done { .. }) {
            self.base = Base::Hidden;
        } else if self.shows_folded() {
            out.push(Effect::Send(UiCommand::Unfold));
        } else if self.live.is_some() && matches!(self.base, Base::Hidden) {
            // The session goes on beside the text box.
            self.open_text_box(out);
        }
    }

    fn press(&mut self, id: CardId, key: Key, repeat: bool, now: Instant, out: &mut Vec<Effect>) {
        let Some(c) = self.cards.iter().find(|c| c.card.id == id) else {
            return;
        };
        if !self.armed(c, now) {
            return;
        }
        let key_held = repeat || c.held.contains(&key);
        if key_held {
            return;
        }
        out.push(Effect::Send(UiCommand::Press {
            card: id,
            at: now,
            held_when_shown: false,
            full_text_shown: c.full_seen,
        }));
    }

    /// Armed from the later of when the card was built and when its first frame was presented.
    fn armed(&self, c: &Shown, now: Instant) -> bool {
        c.framed
            && c.shown_at
                .is_some_and(|at| now >= at.max(c.card.armed_at) + ARM_DELAY)
    }

    fn send_line(&mut self, now: Instant, out: &mut Vec<Effect>) {
        let Open::Typing(field) = &self.open else {
            return;
        };
        if field.text().trim().is_empty() {
            return;
        }
        let text = field.text().to_string();
        let started = field.started().unwrap_or(now);
        self.open = Open::None;
        self.last_line = Some(text.clone());
        self.base = Base::Thinking {
            transcript: text.clone(),
        };
        out.push(Effect::Send(UiCommand::Line {
            text,
            started,
            at: now,
            to_cards: false,
        }));
    }

    fn send_reply(&mut self, now: Instant, out: &mut Vec<Effect>) {
        let Some((field, started)) = self.reply.take() else {
            return;
        };
        if field.text().trim().is_empty() {
            return;
        }
        out.push(Effect::Send(UiCommand::Line {
            text: field.text().to_string(),
            started,
            at: now,
            to_cards: true,
        }));
    }

    fn on_top_cards(&self) -> bool {
        matches!(self.open, Open::None) && !self.cards.is_empty()
    }

    /// Every task under way, the one that shows first.
    fn runs(&self) -> impl Iterator<Item = &Run> {
        let front = match &self.base {
            Base::Progress(run) => Some(run),
            _ => None,
        };
        front.into_iter().chain(self.behind.iter().rev())
    }

    fn run(&mut self, task: TaskId) -> Option<&mut Run> {
        let front = match &mut self.base {
            Base::Progress(run) => Some(run),
            _ => None,
        };
        let mut all = front.into_iter().chain(&mut self.behind);
        all.find(|r| r.task == task)
    }

    /// Whether what shows keeps the keyboard.
    fn wants_focus(&self) -> bool {
        matches!(self.open, Open::Typing(_) | Open::Tasks(_))
            || self.on_top_cards()
            || (self.click_focus && matches!(self.base, Base::Thinking { .. } | Base::Error { .. }))
    }

    /// Brings the screen and focus into line with the state. While the island has focus and a key is
    /// down, nothing moves: a key that repeats after focus left would land in the other app.
    fn settle(&mut self, now: Instant, out: &mut Vec<Effect>) {
        if !matches!(self.open, Open::Typing(_)) {
            self.mics = None;
        }
        self.show_waiting(now);
        // One that works goes before one whose card is folded.
        let works = |r: &Run| self.folded.iter().all(|(t, _)| *t != r.task);
        let next = self.behind.iter().rposition(works);
        match &mut self.base {
            Base::Hidden if !self.behind.is_empty() => {
                let run = self.behind.remove(next.unwrap_or(self.behind.len() - 1));
                self.base = Base::Progress(run);
            }
            Base::Progress(run) if !works(run) => {
                if let Some(i) = next {
                    std::mem::swap(run, &mut self.behind[i]);
                }
            }
            _ => {}
        }
        if self.runs().next().is_none() {
            self.close_tasks();
        }
        // A line that comes or goes can move a card's buttons, so a click on its way may land on another.
        let tasks = self.tasks_behind();
        let live = self.live_line();
        if (tasks > 0) != (self.tasks_shown > 0)
            || self.trouble.is_some() != self.trouble_shown.is_some()
            || live.is_some() != self.live_shown.is_some()
        {
            for c in &mut self.cards {
                c.shown_at = None;
                c.framed = false;
            }
        }
        let on_top = self.on_top_cards() && !self.withheld;
        // A card that goes back on top starts again: it may have changed nothing, but it was gone.
        let mut needs_frame = false;
        for c in &mut self.cards {
            if !on_top {
                c.shown_at = None;
                c.framed = false;
                c.full_seen = false;
            } else if c.shown_at.is_none() {
                c.shown_at = Some(now);
                c.held = self.down.clone();
                needs_frame = true;
            }
        }
        let view = self.view();
        let visible = view != View::Empty && !self.withheld;
        if !visible {
            // Windows doesn't say that the pointer left a window that went away under it.
            self.pointer = false;
        }
        let wants_focus = self.wants_focus();
        let ringed = self.ringed(&view).filter(|_| wants_focus);
        let waiting = self.waiting();
        if ringed.is_none() {
            self.ring = None;
        }
        let key_down = self.focused && !self.down.is_empty();
        if self.focused && !wants_focus && !key_down && !self.release_sent {
            self.release_sent = true;
            self.click_focus = false;
            out.push(Effect::Send(UiCommand::ReleaseFocus));
        }
        if visible {
            if self.on_screen.is_none() {
                self.anchor = self.next_anchor;
            }
            if self.on_screen.as_ref() != Some(&view)
                || needs_frame
                || self.ring_shown != ringed
                || self.wait_shown != waiting
                || self.trouble_shown != self.trouble
                || self.tasks_shown != tasks
                || self.live_shown != live
            {
                self.version += 1;
                self.ring_shown = ringed;
                self.wait_shown = waiting;
                self.trouble_shown = self.trouble;
                self.tasks_shown = tasks;
                self.live_shown = live;
                self.on_screen = Some(view.clone());
                out.insert(0, Effect::Show(self.anchor, Box::new(self.scene_of(view))));
            }
        } else if self.on_screen.is_some() && !key_down {
            self.on_screen = None;
            out.push(Effect::Hide);
        }
    }

    fn waits_for(&self, task: TaskId) -> Option<&'static str> {
        let found = self.waits.iter().find(|(t, _)| *t == task);
        found.map(|(_, why)| *why)
    }

    /// The string for what the task that shows waits for.
    fn waiting(&self) -> Option<&'static str> {
        match &self.base {
            Base::Progress(run) => self.waits_for(run.task),
            _ => None,
        }
    }

    fn folded_for(&self, task: TaskId) -> Vec<CardKind> {
        let of = self.folded.iter().filter(|(t, _)| *t == task);
        of.map(|(_, kind)| *kind).collect()
    }

    /// Whether the line for the folded cards shows, with nothing else to show.
    fn shows_folded(&self) -> bool {
        matches!(self.open, Open::None)
            && self.cards.is_empty()
            && !self.folded.is_empty()
            && match &self.base {
                Base::Hidden => true,
                Base::Progress(run) => !self.folded_for(run.task).is_empty(),
                _ => false,
            }
    }

    /// Where a task stands in a few words: what it waits for, or the step it is on.
    fn stands(&self, run: &Run) -> String {
        let folded = self.folded_for(run.task);
        if !folded.is_empty() {
            return cards_waiting(&folded);
        }
        if let Some(why) = self.waits_for(run.task) {
            return s(why, &[]);
        }
        let m = run.steps.len();
        if m < 2 {
            return String::new();
        }
        let done = run.steps.iter().filter(|(_, done)| *done).count();
        let n = (done + 1).min(m).to_string();
        s(strings::STEP_OF, &[("n", &n), ("m", &m.to_string())])
    }

    /// This task is over. Its line stays until what came of it takes its place.
    fn end(&mut self, task: TaskId) {
        self.behind.retain(|r| r.task != task);
        if let Some(run) = self.run(task) {
            run.over = true;
        }
    }

    /// Shows this in place of what shows. A task that still runs comes back when it goes.
    fn put(&mut self, next: Base) {
        let old = std::mem::replace(&mut self.base, next);
        if let Base::Progress(run) = old
            && !run.over
        {
            self.behind.push(run);
        }
    }

    /// The view with the few words over it and beside it.
    fn scene_of(&self, view: View) -> Scene {
        let word = |key| s(key, &[]);
        let status = match &view {
            View::Listening { session: true, .. } => word(strings::STATUS_SESSION),
            View::Listening { .. } => word(strings::STATUS_LISTENING),
            View::Mics { .. } => word(strings::SET_MIC),
            View::Progress { .. } => word(strings::STATUS_WORKING),
            View::Done { undo: Some(_), .. } => word(strings::STATUS_UNDO),
            View::Cards {
                header: Some(header),
                ..
            } => header.clone(),
            View::Cards { .. } => self
                .cards
                .first()
                .map(|c| word(status_of(c.card.kind)))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let hint = match &view {
            View::Listening { session: true, .. } => word(strings::SAY_SOMETHING),
            View::Progress { others, .. } => {
                let stands = match &self.base {
                    Base::Progress(run) => self.stands(run),
                    _ => String::new(),
                };
                let more = match others.len() {
                    0 => String::new(),
                    n => s(strings::MORE_TASKS, &[("n", &n.to_string())]),
                };
                let words = [stands, more];
                let words = words.into_iter().filter(|w| !w.is_empty());
                words.collect::<Vec<_>>().join(" · ")
            }
            _ => String::new(),
        };
        Scene {
            version: self.version,
            status,
            hint,
            focus: self.ringed(&view),
            tasks: self.tasks_for(&view).map(|n| Control {
                id: CONTROL_TASKS,
                label: if n == 1 {
                    s(strings::TASK_RUNNING, &[])
                } else {
                    s(strings::TASKS_RUNNING, &[("n", &n.to_string())])
                },
                primary: false,
            }),
            live: self.live_for(&view).map(|label| Control {
                id: CONTROL_LIVE,
                label,
                primary: false,
            }),
            trouble: self.trouble_for(&view).map(|key| {
                Box::new(Trouble {
                    line: Control {
                        id: CONTROL_TROUBLE,
                        label: s(key, &[]),
                        primary: false,
                    },
                    why: s(why(key), &[]),
                })
            }),
            view,
        }
    }

    /// How many tasks run that no card on the island is about.
    fn tasks_behind(&self) -> usize {
        let asks = |r: &Run| self.cards.iter().any(|c| c.card.task == r.task);
        self.runs().filter(|r| !r.over && !asks(r)).count()
    }

    fn tasks_for(&self, view: &View) -> Option<usize> {
        let over = matches!(view, View::Cards { .. } | View::Typing { .. });
        Some(self.tasks_behind()).filter(|n| over && *n > 0)
    }

    /// What the line about the open microphone says.
    fn live_line(&self) -> Option<String> {
        let live = self.live.as_ref()?;
        let heard = live.heard.as_ref().map(|(line, _)| line.clone());
        Some(heard.unwrap_or_else(|| s(strings::LIVE, &[])))
    }

    fn live_for(&self, view: &View) -> Option<String> {
        self.live_line().filter(|_| *view != View::Empty)
    }

    /// The list of microphones has no room to spare, and is there to mend one of them.
    fn trouble_for(&self, view: &View) -> Option<&'static str> {
        self.trouble
            .filter(|_| !matches!(view, View::Empty | View::Mics { .. }))
    }

    /// A task with the others under way. `open`: the user asked for the list.
    fn progress(&self, run: &Run, open: bool) -> View {
        let stop = |id, key| Control {
            id,
            label: s(key, &[]),
            primary: false,
        };
        let of = |run: &Run| ControlId(TASK_BASE + run.slot);
        let others: Vec<TaskView> = self
            .runs()
            .skip(1)
            .filter(|r| of(r).0 < CARD_BASE)
            .map(|r| TaskView {
                title: r.title.clone(),
                note: self.stands(r),
                stop: stop(of(r), strings::STOP_BUTTON),
            })
            .collect();
        let stops = if others.is_empty() && open {
            // Stopping all of it would take the card behind the list too.
            vec![stop(of(run), strings::STOP_BUTTON)]
        } else if others.is_empty() {
            vec![stop(CONTROL_STOP, strings::STOP_BUTTON)]
        } else {
            vec![
                stop(of(run), strings::STOP_THIS),
                stop(CONTROL_STOP, strings::STOP_ALL),
            ]
        };
        let steps = &run.steps;
        let running = steps.iter().position(|(_, done)| !done);
        View::Progress {
            title: run.title.clone(),
            steps: steps
                .iter()
                .enumerate()
                .map(|(i, (line, done))| StepView {
                    line: line.clone(),
                    state: if *done {
                        StepState::Done
                    } else if Some(i) == running {
                        StepState::Running
                    } else {
                        StepState::Todo
                    },
                })
                .collect(),
            others,
            stops,
            open,
        }
    }

    fn view(&self) -> View {
        if let Some(mics) = &self.mics {
            let rows = mics.rows();
            let name = mics.picked.and_then(|i| mics.names.get(i));
            let name = name.or(mics.default.as_ref()).unwrap_or(&rows[0]);
            let control = |(i, label): (usize, &String)| Control {
                id: ControlId(MIC_BASE + i as u32),
                label: label.clone(),
                primary: false,
            };
            return View::Mics {
                title: s(strings::MIC_CHEVRON_NAME, &[("name", name)]),
                rows: rows.iter().enumerate().map(control).collect(),
                on: mics.on(),
            };
        }
        match &self.open {
            Open::Listening => {
                return View::Listening {
                    session: false,
                    transcript: String::new(),
                };
            }
            Open::Typing(field) => {
                return View::Typing {
                    text: field.text().to_string(),
                    caret: field.caret(),
                    placeholder: s(strings::TYPE_PLACEHOLDER, &[]),
                    send: Control {
                        id: CONTROL_SEND,
                        label: s(strings::SEND_GLYPH, &[]),
                        primary: true,
                    },
                    mic: Control {
                        id: CONTROL_MICS,
                        label: s(strings::MIC_BUTTON, &[]),
                        primary: false,
                    },
                };
            }
            Open::Tasks(_) => {
                if let Some(run) = self.runs().next() {
                    return self.progress(run, true);
                }
            }
            Open::None => {}
        }
        if !self.cards.is_empty() {
            return View::Cards {
                header: (self.cards.len() >= 2).then(|| {
                    s(
                        strings::CARD_NUMBERED_HEADER,
                        &[("n", &self.cards.len().to_string())],
                    )
                }),
                cards: self
                    .cards
                    .iter()
                    .enumerate()
                    .map(|(i, c)| card_view(i, c))
                    .collect(),
                note: self.note.clone().or_else(|| {
                    let words = |c: &Shown| matches!(c.card.accepts, Reply::Words(_));
                    let hint = match &self.reply {
                        Some((f, _)) => f.text().is_empty(),
                        None => self.cards.iter().any(words),
                    };
                    hint.then(|| s(strings::QUESTION_HINT, &[]))
                }),
                reply_line: self.reply.as_ref().map(|(f, _)| f.text().to_string()),
            };
        }
        if self.shows_folded() {
            return View::Folded(Control {
                id: CONTROL_OPEN,
                label: {
                    let kinds: Vec<CardKind> = self.folded.iter().map(|(_, k)| *k).collect();
                    cards_waiting(&kinds)
                },
                primary: false,
            });
        }
        match &self.base {
            Base::Hidden if self.live.is_some() => View::Listening {
                session: true,
                transcript: String::new(),
            },
            Base::Hidden => View::Empty,
            Base::Thinking { transcript } => View::Thinking {
                transcript: transcript.clone(),
            },
            Base::Progress(run) => self.progress(run, false),
            Base::Done {
                line, undo_until, ..
            } => View::Done {
                line: line.clone(),
                receipt: None,
                undo: undo_until.map(|_| Control {
                    id: CONTROL_UNDO,
                    label: s(strings::UNDO_BUTTON, &[]),
                    primary: true,
                }),
            },
            Base::Error {
                line,
                details,
                open,
                ..
            } => View::Error {
                line: line.clone(),
                details: details
                    .as_ref()
                    .filter(|_| *open)
                    .map_or_else(Vec::new, Details::lines),
                toggle: details.as_ref().map(|_| Control {
                    id: CONTROL_DETAILS,
                    label: s(
                        if *open {
                            strings::DETAILS_HIDE
                        } else {
                            strings::DETAILS_SHOW
                        },
                        &[],
                    ),
                    primary: false,
                }),
            },
        }
    }
}

fn control(index: usize, offset: u32, label: String, primary: bool) -> Control {
    Control {
        id: ControlId(CARD_BASE + index as u32 * CARD_CONTROLS + offset),
        label,
        primary,
    }
}

/// What the top row of a card says it is.
fn status_of(kind: CardKind) -> &'static str {
    match kind {
        CardKind::Send | CardKind::Email | CardKind::Public => strings::STATUS_SEND,
        CardKind::Delete => strings::STATUS_DELETE,
        CardKind::Question | CardKind::Guesses => strings::STATUS_QUESTION,
        CardKind::Preview | CardKind::Unknown => strings::STATUS_CONFIRM,
    }
}

/// How many answers a card lists.
fn choices(card: &Card) -> usize {
    match &card.body {
        CardBody::Options(list) => list.len(),
        CardBody::Guesses(list) => list.len(),
        CardBody::FullText(_) | CardBody::Preview(_) => 0,
    }
}

fn reply_label(card: &Card) -> Option<String> {
    match &card.accepts {
        Reply::SendIt => Some(s(strings::CARD_SEND_BUTTON, &[])),
        Reply::Yes { verb, .. } => Some(match card.kind {
            CardKind::Delete => s(strings::CARD_DELETE_BUTTON, &[]),
            _ if verb.is_empty() => s(strings::CARD_YES_BUTTON, &[]),
            _ => capitalised(verb),
        }),
        Reply::Number(_) | Reply::Words(_) | Reply::Any => None,
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn card_view(index: usize, shown: &Shown) -> CardView {
    let card = &shown.card;
    let letter = || Icon::Letter(card.title.0.chars().next().unwrap_or('?'));
    let body = match &card.body {
        CardBody::FullText(text) => text.0.clone(),
        CardBody::Preview(lines) => lines
            .iter()
            .map(preview_line)
            .collect::<Vec<_>>()
            .join("\n"),
        CardBody::Options(_) | CardBody::Guesses(_) => String::new(),
    };
    let mut options: Vec<String> = match &card.body {
        CardBody::Options(list) => list.iter().map(|o| o.0.clone()).collect(),
        CardBody::Guesses(list) => list.iter().map(|g| g.rendered.0.clone()).collect(),
        _ => Vec::new(),
    };
    if !options.is_empty() {
        options.push(s(strings::QUESTION_CHAT, &[]));
    }
    let mut buttons = vec![control(
        index,
        OFFSET_CANCEL,
        s(strings::CARD_CANCEL, &[]),
        false,
    )];
    if let Some(label) = reply_label(card) {
        buttons.push(control(index, OFFSET_PRIMARY, label, true));
    }
    CardView {
        number: card.number,
        question: card.kind == CardKind::Question,
        icon: shown.icon.clone().unwrap_or_else(letter),
        title: card.title.0.clone(),
        body,
        options: options
            .into_iter()
            .enumerate()
            .map(|(i, label)| control(index, OFFSET_OPTIONS + i as u32, label, false))
            .collect(),
        buttons,
    }
}

fn preview_line(line: &PreviewLine) -> String {
    match line {
        PreviewLine::Kv(k, v) => format!("{k}: {v}"),
        PreviewLine::Path(path, size) => format!("{} ({})", path.display(), human_size(*size)),
        PreviewLine::Warning(w) => w.clone(),
        PreviewLine::Diff { before, after } => format!("{before} → {after}"),
    }
}

fn human_size(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if bytes >= MB {
        format!("{} MB", bytes / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

#[cfg(test)]
mod tests;
