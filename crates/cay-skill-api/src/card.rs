//! Cards: what the island shows when a step needs the user's answer before it runs.

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Instant;

use crate::ids::{CardId, ElemId, ListVersion, TaskId};
use crate::plan::PlanLine;
use crate::skill::PreviewLine;
use crate::text::UserText;

#[derive(Clone, Debug)]
pub struct Card {
    pub id: CardId,
    pub task: TaskId,
    pub kind: CardKind,
    pub title: UserText,
    pub body: CardBody,
    /// The only replies that answer it.
    pub accepts: Reply,
    /// Its number when several cards are pending.
    pub number: Option<u8>,
    /// When it started counting replies; keys and speech before it are ignored.
    pub armed_at: Instant,
    /// What the target looked like when the card was built; the step stops if it changed.
    pub target_fingerprint: Fingerprint,
    pub expires: Option<Instant>,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CardKind {
    Send,
    Email,
    Delete,
    Public,
    /// A click the classifier could not place.
    Unknown,
    /// Numbered guesses at what the user meant.
    Guesses,
    Question,
    Preview,
}

#[derive(Clone, Debug)]
pub enum CardBody {
    /// The whole text that will leave as the user, never cut.
    FullText(UserText),
    Preview(Vec<PreviewLine>),
    Options(Vec<UserText>),
    Guesses(Vec<Guess>),
}

/// One numbered guess: the `PlanLine` it would run, how it reads, and the router's confidence.
#[derive(Clone, Debug)]
pub struct Guess {
    pub line: PlanLine,
    pub rendered: UserText,
    pub p: f32,
}

/// The replies a card accepts; anything else the user says is a new command.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Reply {
    /// Only "send it"; "yes" never confirms a send.
    SendIt,
    /// "yes", or in a voice session the card's own verb in English and Hindi.
    Yes {
        verb: String,
        verb_hi: String,
    },
    Number(RangeInclusive<u8>),
    Any,
}

/// The target as it was when the card was built. Names are hashed, so a fingerprint holds no recipient
/// or account in clear.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Fingerprint {
    Chat {
        channel: String,
        recipient_hash: [u8; 32],
        account_hash: [u8; 32],
        compose_empty: bool,
    },
    /// Each path and its size.
    Paths(Vec<(PathBuf, u64)>),
    Element {
        id: ElemId,
        version: ListVersion,
        name_hash: [u8; 32],
    },
    Repo {
        name: String,
        visibility: String,
    },
    None,
}
