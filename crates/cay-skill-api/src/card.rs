//! Cards: what the island shows when a step needs the user's answer before it runs.

use std::fmt;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Instant;

use crate::ids::{CardId, ElemId, ListVersion, TaskId};
use crate::plan::PlanLine;
use crate::skill::PreviewLine;
use crate::text::{Redacted, UserText};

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
    /// A planner's question: any words of the user's, or the number of one of this many options.
    Words(u8),
    Any,
}

/// The target as it was when the card was built. A chat's recipient and account are kept only as
/// hashes; `Debug` prints no name, hash or path.
#[derive(Clone, PartialEq, Eq)]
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

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chat {
                channel,
                compose_empty,
                ..
            } => f
                .debug_struct("Chat")
                .field("channel", channel)
                .field("recipient_hash", &Redacted)
                .field("account_hash", &Redacted)
                .field("compose_empty", compose_empty)
                .finish(),
            Self::Paths(_) => f.debug_tuple("Paths").field(&Redacted).finish(),
            Self::Element { id, version, .. } => f
                .debug_struct("Element")
                .field("id", id)
                .field("version", version)
                .field("name_hash", &Redacted)
                .finish(),
            Self::Repo { visibility, .. } => f
                .debug_struct("Repo")
                .field("name", &Redacted)
                .field("visibility", visibility)
                .finish(),
            Self::None => f.write_str("None"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::args::{Arg, ArgProvenance, ArgValue, Args};
    use crate::ids::{AliasId, ShortId, SkillId};

    #[test]
    fn debug_hides_names_hashes_paths_and_guessed_arguments() {
        let arg = Arg::new(
            ArgValue::Alias(AliasId(1), "Mom".into()),
            ArgProvenance::Alias(AliasId(1)),
        )
        .unwrap();
        let line = PlanLine {
            skill: SkillId("whatsapp.send".into()),
            args: Args(BTreeMap::from([("to".into(), arg)])),
            refs: Vec::new(),
        };
        let card = Card {
            id: CardId(1),
            task: TaskId(1),
            kind: CardKind::Guesses,
            title: UserText("Mom".into()),
            body: CardBody::Guesses(vec![Guess {
                line,
                rendered: UserText("Mom".into()),
                p: 0.5,
            }]),
            accepts: Reply::Number(1..=1),
            number: None,
            armed_at: Instant::now(),
            target_fingerprint: Fingerprint::Chat {
                channel: "WhatsApp".into(),
                recipient_hash: [7; 32],
                account_hash: [7; 32],
                compose_empty: true,
            },
            expires: None,
        };
        let shown = [
            format!("{card:?}"),
            format!("{:?}", Fingerprint::Paths(vec![("C:/Mom".into(), 1)])),
            format!(
                "{:?}",
                Fingerprint::Repo {
                    name: "Mom".into(),
                    visibility: "private".into(),
                }
            ),
            format!(
                "{:?}",
                Fingerprint::Element {
                    id: ElemId(ShortId(1)),
                    version: ListVersion(1),
                    name_hash: [7; 32],
                }
            ),
        ];
        for s in shown {
            assert!(!s.contains("Mom") && !s.contains("7, 7"), "{s}");
        }
    }
}
