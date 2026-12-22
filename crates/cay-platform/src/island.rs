//! What the island draws and what its window reports (docs/architecture.md, "Island"). Behaviour
//! decides these values; a backend only draws them, so a new look never touches behaviour.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Instant;

use crate::page::PageInput;
use crate::types::{Key, Mods};

/// One frame's content. `version` comes back in [`IslandInput::Viewed`], so a report about an older
/// frame never counts for a newer one.
#[derive(Clone, Default, PartialEq)]
pub struct Scene {
    pub version: u64,
    /// A few words for the top row, such as "Quick question".
    pub status: String,
    /// A quiet note at its right, such as "step 2 of 4".
    pub hint: String,
    /// The control the keyboard is on, once Tab moved there; it has a ring. `None` with a text field
    /// means the keyboard is in the field.
    pub focus: Option<ControlId>,
    /// How many tasks run, under a card or the text box. A click on it lists them.
    pub tasks: Option<Control>,
    /// The microphone stays open in a voice session: the words under whatever shows, with a red dot. A
    /// click on them ends the session.
    pub live: Option<Control>,
    /// What is off normal, under whatever shows.
    pub trouble: Option<Box<Trouble>>,
    pub view: View,
}

/// Something off normal, such as "no mic".
#[derive(Clone, PartialEq)]
pub struct Trouble {
    /// A click on it opens the page of Settings that can mend it.
    pub line: Control,
    /// What it means and what to do, shown while the pointer or the keyboard is on the line.
    pub why: String,
}

/// What the island shows.
#[derive(Clone, Default, PartialEq)]
pub enum View {
    #[default]
    Empty,
    Listening {
        session: bool,
        transcript: String,
    },
    Typing {
        text: String,
        /// Byte offset of the caret in `text`.
        caret: usize,
        placeholder: String,
        send: Control,
        /// Opens the list of microphones.
        mic: Control,
    },
    /// The microphones to pick from, over the text box.
    Mics {
        /// Says which is in use, for a screen reader.
        title: String,
        rows: Vec<Control>,
        /// The row in use.
        on: usize,
    },
    Thinking {
        transcript: String,
    },
    /// A question or one or more cards waiting for an answer.
    Cards {
        header: Option<String>,
        cards: Vec<CardView>,
        /// A line under the cards, such as which reply a card needs.
        note: Option<String>,
        /// What the user has typed as a reply so far.
        reply_line: Option<String>,
    },
    /// Cards that waited long, as one line to open them again.
    Folded(Control),
    Progress {
        title: String,
        steps: Vec<StepView>,
        /// The other tasks under way.
        others: Vec<TaskView>,
        /// Stops this task, or all of them.
        stops: Vec<Control>,
        /// The user asked for all of it, so it isn't one line until the pointer is on it.
        open: bool,
    },
    Done {
        line: String,
        receipt: Option<String>,
        undo: Option<Control>,
    },
    Error {
        line: String,
        /// The lines of its details, while they are open.
        details: Vec<String>,
        /// Opens and closes them; `None` when there are none.
        toggle: Option<Control>,
    },
}

/// How loud the microphone is, shared by the thread that hears it and the one that draws it. One
/// number, so neither waits for the other, and no audio is in it.
#[derive(Clone, Debug, Default)]
pub struct Meter(Arc<AtomicU16>);

impl Meter {
    /// The RMS of the last few milliseconds of samples; 0 once nothing is heard any more.
    pub fn set(&self, rms: u16) {
        self.0.store(rms, Ordering::Relaxed);
    }

    pub fn get(&self) -> u16 {
        self.0.load(Ordering::Relaxed)
    }
}

impl View {
    /// What the user can press, in the order Tab goes: as it is read, top to bottom and left to right.
    pub fn controls(&self) -> Vec<ControlId> {
        match self {
            View::Empty | View::Listening { .. } | View::Thinking { .. } => Vec::new(),
            View::Typing { send, mic, .. } => vec![mic.id, send.id],
            View::Mics { rows, .. } => rows.iter().map(|c| c.id).collect(),
            View::Cards { cards, .. } => cards
                .iter()
                .flat_map(|c| c.options.iter().chain(&c.buttons))
                .map(|c| c.id)
                .collect(),
            View::Folded(open) => vec![open.id],
            View::Progress { others, stops, .. } => {
                let others = others.iter().map(|t| &t.stop);
                others.chain(stops).map(|c| c.id).collect()
            }
            View::Done { undo, .. } => undo.iter().map(|c| c.id).collect(),
            View::Error { toggle, .. } => toggle.iter().map(|c| c.id).collect(),
        }
    }
}

/// One card of a [`View::Cards`].
#[derive(Clone, Default, PartialEq)]
pub struct CardView {
    /// Its number when two or more wait.
    pub number: Option<u8>,
    /// A question is not about an app, so its icon isn't drawn.
    pub question: bool,
    pub icon: Icon,
    pub title: String,
    /// The full text or the preview lines.
    pub body: String,
    /// A question's numbered options.
    pub options: Vec<Control>,
    pub buttons: Vec<Control>,
}

/// A card's app icon.
#[derive(Clone, PartialEq)]
pub enum Icon {
    /// The app has no icon on this PC: a tile with its first letter.
    Letter(char),
    /// `size` by `size` pixels, BGRA with premultiplied alpha, read from the app at run time.
    Pixels { size: u32, bgra: Arc<[u8]> },
}

impl fmt::Debug for Icon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Icon")
    }
}

impl Default for Icon {
    fn default() -> Self {
        Icon::Letter(' ')
    }
}

/// Something the user can press. The backend draws it and reports its id; it never knows what the
/// control does.
#[derive(Clone, Default, PartialEq)]
pub struct Control {
    pub id: ControlId,
    pub label: String,
    pub primary: bool,
}

/// A control within one scene.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ControlId(pub u32);

/// Another task under way, in a [`View::Progress`].
#[derive(Clone, PartialEq)]
pub struct TaskView {
    pub title: String,
    /// The step it is on, or what it waits for.
    pub note: String,
    pub stop: Control,
}

/// One line of a [`View::Progress`].
#[derive(Clone, PartialEq)]
pub struct StepView {
    pub line: String,
    pub state: StepState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Todo,
    Running,
    Done,
}

// The island's text can quote the command, a recipient or a draft, so `Debug` shows only the view's
// kind and the frame's version.
impl fmt::Debug for View {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            View::Empty => "Empty",
            View::Listening { .. } => "Listening",
            View::Typing { .. } => "Typing",
            View::Mics { .. } => "Mics",
            View::Thinking { .. } => "Thinking",
            View::Cards { .. } => "Cards",
            View::Folded(_) => "Folded",
            View::Progress { .. } => "Progress",
            View::Done { .. } => "Done",
            View::Error { .. } => "Error",
        })
    }
}

impl fmt::Debug for Scene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scene")
            .field("version", &self.version)
            .field("view", &self.view)
            .finish()
    }
}

/// What the island's window reports to the UI thread's handler.
#[derive(Clone, PartialEq)]
pub enum IslandInput {
    /// A key went down while the island has focus. `repeat`: it was already down.
    Key { key: Key, mods: Mods, repeat: bool },
    /// A key came up while the island has focus.
    KeyUp(Key),
    /// A character was typed while the island has focus.
    Char { c: char, repeat: bool },
    /// A control was pressed by a click or through accessibility.
    Control(ControlId),
    /// A click on the island outside any control.
    ClickBody,
    /// An accessibility client set the text field.
    SetText(String),
    /// Whether the pointer is over the island.
    Pointer(bool),
    /// The island gained or lost keyboard focus. `held`: the keys already down when it gained it.
    Focus { focused: bool, held: Vec<Key> },
    /// Frame `version` has been drawn; `at_end`: all of its scrolling body has been in view.
    Viewed { version: u64, at_end: bool },
    /// A tray menu item, by its id. A left click on the icon is the first item.
    Tray(u32),
    /// Cay's ordinary window reported something.
    Page(PageInput),
    /// Hidden for long enough that the island gave its drawing device back.
    Dormant,
    /// A program took the whole screen or gave it back.
    ScreenTaken,
}

// `Char`, a character key and `SetText` hold what the user typed.
impl fmt::Debug for IslandInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key { mods, repeat, .. } => f
                .debug_struct("Key")
                .field("mods", mods)
                .field("repeat", repeat)
                .finish(),
            Self::KeyUp(_) => f.write_str("KeyUp"),
            Self::Char { repeat, .. } => f.debug_struct("Char").field("repeat", repeat).finish(),
            Self::Control(id) => f.debug_tuple("Control").field(id).finish(),
            Self::ClickBody => f.write_str("ClickBody"),
            Self::SetText(_) => f.write_str("SetText"),
            Self::Pointer(on) => f.debug_tuple("Pointer").field(on).finish(),
            Self::Focus { focused, held } => f
                .debug_struct("Focus")
                .field("focused", focused)
                .field("held", &held.len())
                .finish(),
            Self::Viewed { version, at_end } => f
                .debug_struct("Viewed")
                .field("version", version)
                .field("at_end", at_end)
                .finish(),
            Self::Tray(id) => f.debug_tuple("Tray").field(id).finish(),
            Self::Page(p) => f.debug_tuple("Page").field(p).finish(),
            Self::Dormant => f.write_str("Dormant"),
            Self::ScreenTaken => f.write_str("ScreenTaken"),
        }
    }
}

/// The app's side of the UI thread's message loop. Every call is on the UI thread and must return
/// without waiting on any other thread.
pub trait IslandHandler {
    /// The window reported something.
    fn on_input(&mut self, input: IslandInput, now: Instant);
    /// Another thread woke the loop, or the time from [`IslandHandler::next_wake`] came.
    fn on_wake(&mut self, now: Instant);
    /// When to call [`IslandHandler::on_wake`] with nothing else to do; `None` means never, so an
    /// idle island causes no wakeups.
    fn next_wake(&self) -> Option<Instant>;
    /// Whether the loop should end.
    fn done(&self) -> bool;
}
