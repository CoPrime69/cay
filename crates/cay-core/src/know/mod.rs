//! What Cay knows beyond names and settings: entities, statement memories and outcome notes, how
//! they are written and how they are found (docs/adr/0021-personal-memory.md). Everything that says
//! what a row is about is sealed; no type here prints a value in `Debug`.

pub mod extract;
pub mod notes;
pub mod retrieve;
pub mod secret;
pub mod writer;

use std::fmt;

use cay_skill_api::args::ArgValue;
use cay_skill_api::predicates::{Cardinality, Sensitivity};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::memory::DbError;

pub use notes::{FieldPattern, FieldSource, NoteField, NoteLinks};
pub use retrieve::{ContextBlock, MemIndex, MemLine, RetrievalPath, RetrievalQuery, Retriever};
pub use secret::{looks_like_code, looks_secret};
pub use writer::{ImportMemory, MemoryRowView, MemoryWriter, Writer};

/// The one line for a secret told to Cay.
pub const MEMORY_SECRET_REFUSED: &str = "I don't keep passwords, PINs, OTPs or card numbers.";

/// What Cay asks about a word that has the shape of a code but says nothing of what it opens.
pub const MEMORY_CODE_QUESTION: &str = "That looks like a code or a password. Should I keep it?";

/// A statement's text may be at most this many characters.
pub const MAX_STATEMENT_CHARS: usize = 200;

/// "Remember 'I like quiet coaches' as a note?"
pub fn note_question(text: &str) -> String {
    format!("Remember '{text}' as a note?")
}

/// "You said 3A before and sleeper now. Which should I remember?"
pub fn conflict_question(old: &str, new: &str) -> String {
    format!("You said {old} before and {new} now. Which should I remember?")
}

/// "From the booking page: your usual class is 3A?"
pub fn tainted_question(site: &str, text: &str) -> String {
    format!("From {site}: {text}?")
}

/// "I've noticed you usually pick morning trains. Remember that?"
pub fn learned_question(text: &str) -> String {
    format!("I've noticed you usually {text}. Remember that?")
}

/// A row's identity, which every sealed column of it is bound to. Plain in the file.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Uid(pub [u8; 16]);

impl fmt::Debug for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Uid(")?;
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))?;
        write!(f, ")")
    }
}

/// A person, project, organisation or trip, by row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntityId(pub i64);

/// A goal, by row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GoalId(pub i64);

/// What an entity is. Stored as a fixed word; never says who.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Person,
    Project,
    Org,
    Trip,
    Other,
}

impl EntityKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EntityKind::Person => "person",
            EntityKind::Project => "project",
            EntityKind::Org => "org",
            EntityKind::Trip => "trip",
            EntityKind::Other => "other",
        }
    }
}

/// What kind of statement a memory is. Sealed in the row's metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemKind {
    Preference,
    Fact,
    Relationship,
    Instruction,
    Note,
}

/// Where a memory came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemSource {
    Told,
    Confirmed,
    Learned,
    Imported,
}

impl MemSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MemSource::Told => "told",
            MemSource::Confirmed => "confirmed",
            MemSource::Learned => "learned",
            MemSource::Imported => "imported",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<MemSource> {
        match text {
            "told" => Some(MemSource::Told),
            "confirmed" => Some(MemSource::Confirmed),
            "learned" => Some(MemSource::Learned),
            "imported" => Some(MemSource::Imported),
            _ => None,
        }
    }
}

/// A memory's place in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemStatus {
    Active,
    Pending,
    Superseded,
    Retracted,
}

impl MemStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MemStatus::Active => "active",
            MemStatus::Pending => "pending",
            MemStatus::Superseded => "superseded",
            MemStatus::Retracted => "retracted",
        }
    }
}

/// Who changed memory, for `memory_audit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditSource {
    You,
    Cay,
    Import,
}

impl AuditSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            AuditSource::You => "you",
            AuditSource::Cay => "cay",
            AuditSource::Import => "import",
        }
    }
}

/// Something that could be remembered.
#[derive(Clone)]
pub struct Candidate {
    pub kind: MemKind,
    pub subject: Option<EntityId>,
    /// A predicate id. Any statement but a note must have one.
    pub predicate: Option<String>,
    pub value: Option<ArgValue>,
    /// What was said. The secret filter reads it, and only a note keeps it: a typed statement's text
    /// is made from its predicate and value, so a transcript can never be stored.
    pub text: String,
    pub source: MemSource,
    /// Proposed by a model call whose context held page, email, file or screen text.
    pub tainted: bool,
    pub origin: Option<(GoalId, u16)>,
    /// Said after an explicit "remember that ...".
    pub explicit: bool,
    /// Concerns only this task: a one-off date, "this time take the bus".
    pub this_task_only: bool,
    /// Unix milliseconds after which it no longer holds.
    pub valid_to: Option<i64>,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Candidate")
            .field("kind", &self.kind)
            .field("source", &self.source)
            .field("tainted", &self.tainted)
            .finish_non_exhaustive()
    }
}

/// Why a candidate was not kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    ThisTaskOnly,
    Duplicate,
    /// A tainted instruction, relationship, recipient, address or account: never even offered.
    TaintedForbiddenKind,
    /// The setting is "don't learn" and this was not an explicit "remember".
    LearningOff,
}

/// What the writer did with a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteDecision {
    Stored(Uid),
    Superseded {
        new: Uid,
        old: Uid,
    },
    /// Kept but unused until confirmed: never retrieved.
    Pending(Uid),
    /// Two told values disagree within 30 days: ask once which stands. Nothing was written.
    AskConflict {
        existing: Uid,
    },
    /// It maps to no predicate: ask whether to keep it as a note. Nothing was written.
    AskNote,
    /// What would be kept word for word looks like a code: ask [`MEMORY_CODE_QUESTION`], and only a
    /// Yes goes to [`Writer::keep_code`]. Nothing was written.
    AskCode,
    Dropped(DropReason),
    RefusedSecret,
}

/// A memory operation that failed. Carries no content.
#[derive(Debug, Error)]
pub enum KnowError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("not a known predicate")]
    UnknownPredicate,
    #[error("the value does not fit its predicate or template")]
    BadValue,
    #[error("no such row in that state")]
    NotFound,
    /// The key is not held: in Dormant, take the one-use key path.
    #[error("the store's keys are not held")]
    Sealed,
    #[error("that is a secret, and Cay does not keep it")]
    Secret,
}

impl From<rusqlite::Error> for KnowError {
    fn from(e: rusqlite::Error) -> Self {
        KnowError::Db(DbError::Sqlite(e))
    }
}

/// A memory's sealed metadata.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Meta {
    pub kind: MemKind,
    pub domain: String,
    pub predicate: Option<String>,
    pub many: bool,
    pub sensitive: bool,
    pub valid_to: Option<i64>,
    /// Confirmed after coming from untrusted text: usable, but never a recipient or an account.
    pub from_untrusted: bool,
}

impl Meta {
    pub(crate) fn from_spec(cardinality: Cardinality, sensitivity: Sensitivity) -> (bool, bool) {
        (
            cardinality == Cardinality::Many,
            sensitivity == Sensitivity::Sensitive,
        )
    }
}

/// A typed value as sealed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum StoredValue {
    Text(String),
    Enum(String),
    Int(i64),
}

impl StoredValue {
    pub(crate) fn from_arg(v: &ArgValue) -> Option<StoredValue> {
        match v {
            ArgValue::Text(t) => Some(StoredValue::Text(t.clone())),
            ArgValue::Enum(t) => Some(StoredValue::Enum(t.clone())),
            ArgValue::Int(n) => Some(StoredValue::Int(*n)),
            _ => None,
        }
    }

    pub(crate) fn show(&self) -> String {
        match self {
            StoredValue::Text(t) | StoredValue::Enum(t) => t.clone(),
            StoredValue::Int(n) => n.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_are_the_ones_the_user_should_see() {
        assert_eq!(
            MEMORY_SECRET_REFUSED,
            "I don't keep passwords, PINs, OTPs or card numbers."
        );
        assert_eq!(
            conflict_question("3A", "sleeper"),
            "You said 3A before and sleeper now. Which should I remember?"
        );
        assert_eq!(
            note_question("quiet coaches"),
            "Remember 'quiet coaches' as a note?"
        );
        assert_eq!(tainted_question("site", "x"), "From site: x?");
        assert_eq!(
            learned_question("pick mornings"),
            "I've noticed you usually pick mornings. Remember that?"
        );
    }

    #[test]
    fn a_candidates_debug_shows_nothing_said() {
        let c = Candidate {
            kind: MemKind::Note,
            subject: None,
            predicate: Some("travel.seat".into()),
            value: Some(ArgValue::Enum("window".into())),
            text: "marker words".into(),
            source: MemSource::Told,
            tainted: false,
            origin: None,
            explicit: true,
            this_task_only: false,
            valid_to: None,
        };
        let shown = format!("{c:?}");
        assert!(
            !shown.contains("marker") && !shown.contains("window"),
            "{shown}"
        );
    }
}
