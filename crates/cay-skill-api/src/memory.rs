//! What skills and the agent loop may read from and keep in Cay's memory. Two shapes hold everything: a
//! name the user has for something of theirs, which skills look up by kind, and a note in their words.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ids::{AliasId, SkillId, TaskId};
use crate::skill::UndoRecord;

/// The kind of a name for anything no skill looks up, such as a person: its target is the user's own
/// words, "Mata Z on WhatsApp".
pub const NAME: &str = "name";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemoryId {
    Name(i64),
    Note([u8; 16]),
    Way(i64),
}

/// Something to keep. Its `Debug` hides every word.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Learn {
    /// The user's name for something: for a `folder`, "thesis" and a path; for a `steam_account`, "main"
    /// and the account. The kind is whatever the skills that look it up agree on.
    Name {
        kind: String,
        spoken: String,
        target: String,
        /// "Not this one".
        not: bool,
    },
    /// Anything else worth keeping, as said.
    Note(String),
    /// How something the user asked for was done.
    Way(Way),
}

/// How a goal was reached, to go that way again (ADR-0029). It holds the user's own words and a fixed list
/// of words for controls, never what a page or a model wrote.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Way {
    /// What the user asked for, as said.
    pub goal: String,
    /// What they said besides, to put it right or to answer a question.
    pub also: Vec<String>,
    /// The commands it comes down to, when Cay does it without a window.
    pub commands: Vec<String>,
    /// Else the steps, from the first.
    pub steps: Vec<Went>,
    /// The steps reach the goal; if not, they are only its start.
    pub whole: bool,
}

/// One step of a [`Way`]. Things are found again by role and name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Went {
    /// An app or an address, and the browser profile it was opened in.
    Open {
        what: String,
        account: Option<String>,
    },
    /// A web search.
    Search(String),
    /// Text in a search box, and Enter after it.
    Type {
        role: String,
        name: String,
        text: String,
        enter: bool,
    },
    Click {
        role: String,
        name: String,
    },
    /// Kept the window's text for later.
    Keep,
    FullScreen(bool),
}

impl fmt::Display for Went {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Went::Open {
                what,
                account: Some(who),
            } => write!(f, "open {what} as {who}"),
            Went::Open { what, .. } => write!(f, "open {what}"),
            Went::Search(words) => write!(f, "search the web for \"{words}\""),
            Went::Type { name, text, .. } => write!(f, "type \"{text}\" in {name}"),
            Went::Click { name, .. } => write!(f, "click {name}"),
            Went::Keep => write!(f, "read it"),
            Went::FullScreen(true) => write!(f, "go full screen"),
            Went::FullScreen(false) => write!(f, "leave full screen"),
        }
    }
}

// The user's words.
impl fmt::Debug for Way {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Way")
            .field("steps", &self.steps.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Learn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Learn::Name { .. } => "Name(..)",
            Learn::Note(_) => "Note(..)",
            Learn::Way(_) => "Way(..)",
        })
    }
}

impl Learn {
    /// The row as a sentence to the user.
    pub fn shown(&self) -> String {
        match self {
            Learn::Name {
                kind,
                spoken,
                target,
                not,
            } => {
                let not = if *not { " not" } else { "" };
                if kind == NAME {
                    return format!("{spoken} is{not} {target}");
                }
                let kind = kind.replace('_', " ");
                format!("your {spoken} {kind} is{not} {target}")
            }
            Learn::Note(text) => text.clone(),
            Learn::Way(way) => {
                let steps = way.steps.iter().map(ToString::to_string);
                let mut steps: Vec<String> = way.commands.iter().cloned().chain(steps).collect();
                if !way.whole && !steps.is_empty() {
                    steps.push("then work it out".into());
                }
                let mut out = format!("\"{}\"", way.goal);
                if !way.also.is_empty() {
                    out.push_str(&format!(" (you said: {})", way.also.join("; ")));
                }
                if !steps.is_empty() {
                    out.push_str(&format!(": {}", steps.join(", ")));
                }
                out
            }
        }
    }

    /// A sentence that "remember that" keeps as this same thing, for the user to change. None says that
    /// a name is not somebody.
    pub fn said(&self) -> Option<String> {
        match self {
            Learn::Name { not: true, .. } => None,
            Learn::Name {
                kind,
                spoken,
                target,
                ..
            } if kind == NAME => Some(format!("{spoken} is saved as {target}")),
            Learn::Name {
                kind,
                spoken,
                target,
                ..
            } => {
                let kind = kind.replace('_', " ");
                Some(format!("my {spoken} {kind} is {target}"))
            }
            Learn::Note(text) => Some(text.clone()),
            Learn::Way(way) => Some(way.also.join("; ")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRow {
    pub id: MemoryId,
    pub what: Learn,
}

/// What was kept, and the rows it took the place of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub id: MemoryId,
    pub replaced: Vec<MemoryRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotKept {
    /// It has a password, a card number or the like in it.
    Secret,
    /// It has the shape of a code.
    Code,
    /// The user turned learning off, and did not ask for this one.
    Off,
    Unavailable,
}

/// A past step that can still be undone.
#[derive(Debug, Clone)]
pub struct PastStep {
    pub id: i64,
    pub skill: SkillId,
    pub record: UndoRecord,
}

/// Cay's memory. Everything is on this PC and sealed on disk. The defaults are a memory that holds
/// nothing and keeps nothing.
pub trait MemoryView: Send + Sync {
    /// A saved fact by key.
    fn fact(&self, _key: &str) -> Option<String> {
        None
    }
    /// The names of one kind: id, spoken form, target, and whether it is a "not this one" row.
    fn aliases(&self, _kind: &str) -> Vec<(AliasId, String, String, bool)> {
        Vec::new()
    }
    /// Where the user keeps an app's things, optionally for one account.
    fn place(&self, _app: &str, _account: Option<&str>) -> Option<String> {
        None
    }
    /// Keeps something. `told`: the user asked for it, so it is kept whatever the learning setting is.
    fn learn(&self, _what: &Learn, _told: bool) -> Result<Kept, NotKept> {
        Err(NotKept::Unavailable)
    }
    /// All of it, for the user to see.
    fn rows(&self) -> Vec<MemoryRow> {
        Vec::new()
    }
    /// What bears on these words, best first, as sentences for a prompt or an answer.
    fn about(&self, _words: &str) -> Vec<String> {
        Vec::new()
    }
    /// Whether it was there.
    fn forget(&self, _id: &MemoryId) -> bool {
        false
    }
    /// Deletes everything and the keys it was sealed with. An error means some may remain.
    fn forget_everything(&self) -> Result<(), NotKept> {
        Err(NotKept::Unavailable)
    }
    /// Turns learning from what the user does on or off.
    fn set_learning(&self, _on: bool) -> Result<(), NotKept> {
        Err(NotKept::Unavailable)
    }

    /// Logs how to undo a step, so it can be undone after a restart.
    fn log_step(&self, _task: TaskId, _skill: &SkillId, _record: &UndoRecord) -> Option<i64> {
        None
    }
    /// The latest task's steps that can still be undone, the last first.
    fn past_steps(&self) -> Vec<PastStep> {
        Vec::new()
    }
    fn step_undone(&self, _id: i64) {}

    /// Nothing is running: the keys are dropped until the next use.
    fn rest(&self) {}
}
