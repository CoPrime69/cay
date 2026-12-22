//! What a step must wait for, and which answer ends the wait (docs/architecture.md, "Executor").

use std::time::{Duration, Instant};

use cay_skill_api::card::{Card, CardBody, CardKind, Fingerprint, Reply};
use cay_skill_api::class::ActionClass;
use cay_skill_api::ids::CardId;
use cay_skill_api::manifest::{SideEffect, UndoKind};
use cay_skill_api::text::UserText;

use super::StepContext;
use super::provenance::provenance_check;
use crate::router::l0::reply::{CardVerb, Reply as Heard};

/// Replies count only this long after a card is shown.
pub const ARM_DELAY: Duration = Duration::from_millis(300);
/// A "yes" card ends the task as "not done" after this. A send card never expires.
pub const YES_CARD_LIFE: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub enum Gate {
    /// No card. `offer_undo`: a local write with an undo, offered for 30 s.
    Run { offer_undo: bool },
    /// Waits for this card's reply.
    Card(Box<Card>),
    /// The step is dropped and this line shown.
    Refuse(UserText),
    /// Pay, buy or login: never done; the user takes over.
    HandBack(UserText),
}

/// The more supervised of two classes.
pub fn raise(a: ActionClass, b: ActionClass) -> ActionClass {
    if rank(b) > rank(a) { b } else { a }
}

fn rank(c: ActionClass) -> u8 {
    match c {
        ActionClass::Navigate => 0,
        ActionClass::LocalUndoable => 1,
        ActionClass::Unknown => 2,
        ActionClass::Public => 3,
        ActionClass::Destructive => 4,
        ActionClass::ExternalSend => 5,
        ActionClass::Forbidden => 6,
    }
}

/// The supervision table. `target` is what the step's re-verify will compare on confirm. Provenance
/// is checked first, so a card never exists for a step that fails it. Whether a bare "yes" counts
/// depends on how the reply arrives, so the voice-session rule lives in [`on_reply`].
pub fn gate_for(s: &StepContext, target: Fingerprint, id: CardId, now: Instant) -> Gate {
    let class = s.class();
    if class == ActionClass::Forbidden {
        return Gate::HandBack(UserText(
            "This one is yours to finish. I never pay, buy or log in.".into(),
        ));
    }
    if let Err(why) = provenance_check(s) {
        return Gate::Refuse(why);
    }
    let (kind, accepts, expires) = match class {
        ActionClass::Navigate => return Gate::Run { offer_undo: false },
        ActionClass::LocalUndoable => {
            return Gate::Run {
                offer_undo: s.manifest.undo != UndoKind::None,
            };
        }
        ActionClass::ExternalSend => (CardKind::Send, Reply::SendIt, None),
        ActionClass::Destructive => (CardKind::Delete, yes("delete"), Some(now + YES_CARD_LIFE)),
        ActionClass::Public => (CardKind::Public, public_reply(s), Some(now + YES_CARD_LIFE)),
        ActionClass::Unknown => (CardKind::Unknown, yes("click"), Some(now + YES_CARD_LIFE)),
        ActionClass::Forbidden => unreachable!("handed back above"),
    };
    // A declared send re-checks a chat: its header, its account and its compose box.
    let send_without_chat = s.manifest.side_effect == Some(SideEffect::ExternalSend)
        && !matches!(target, Fingerprint::Chat { .. });
    if target == Fingerprint::None || send_without_chat {
        return Gate::Refuse(UserText(
            "I can't re-check the target of this, so I won't do it.".into(),
        ));
    }
    let (title, body) = if class == ActionClass::ExternalSend {
        let full = s
            .preview
            .full_text
            .as_ref()
            .filter(|t| !t.0.trim().is_empty());
        let to = s
            .preview
            .target
            .as_ref()
            .filter(|t| !t.recipient.trim().is_empty());
        let (Some(full), Some(to)) = (full, to) else {
            return Gate::Refuse(UserText(
                "I can't show what this would send, so I won't send it.".into(),
            ));
        };
        let title = if to.account.trim().is_empty() {
            format!("{} → {}", to.channel, to.recipient)
        } else {
            format!("{} → {} ({})", to.channel, to.recipient, to.account)
        };
        (UserText(title), CardBody::FullText(full.clone()))
    } else {
        if s.preview.lines.is_empty() {
            return Gate::Refuse(UserText(
                "I can't show what this would do, so I won't do it.".into(),
            ));
        }
        (
            s.preview.title.clone(),
            CardBody::Preview(s.preview.lines.clone()),
        )
    };
    Gate::Card(Box::new(Card {
        id,
        task: s.task,
        kind,
        title,
        body,
        accepts,
        number: None,
        armed_at: now,
        target_fingerprint: target,
        expires,
    }))
}

fn yes(verb: &str) -> Reply {
    Reply::Yes {
        verb: format!("{verb} it"),
        verb_hi: format!("{verb} karo"),
    }
}

/// The manifest has no verb field, so the two shipped public skills are named here; any other
/// public skill says "post it", and a generic click stays "click it".
fn public_reply(s: &StepContext) -> Reply {
    if s.manifest.side_effect == Some(SideEffect::Runtime) {
        return yes("click");
    }
    match &*s.manifest.id.0 {
        "youtube.like" => yes("like"),
        "github.create_repo" => Reply::Yes {
            verb: "make it public".into(),
            verb_hi: "public karo".into(),
        },
        _ => yes("post"),
    }
}

/// A press of the card's own button, Enter, or a digit naming the card while the island has focus.
#[derive(Copy, Clone, Debug)]
pub struct Press {
    pub card: CardId,
    /// The key was already down or repeating when the card appeared.
    pub held_when_shown: bool,
    pub full_text_shown: bool,
    /// The setting that lets the Send button and Enter count as "send it".
    pub card_buttons_send: bool,
}

#[derive(Copy, Clone, Debug)]
pub enum Answer {
    /// A whole utterance or typed line in the closed reply vocabulary. `in_session`: heard on an
    /// open session mic, where another person may be talking.
    Said {
        reply: Heard,
        in_session: bool,
    },
    Pressed(Press),
    /// Esc, or the card's Cancel.
    Dismissed(CardId),
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ReplyEffect {
    Ignore,
    /// Re-verify this one card's target; act on a match.
    Confirm(CardId),
    /// A question's option.
    Pick(CardId, u8),
    Cancel(CardId),
    CancelAll,
    /// Show the pending cards as a numbered list ending with "Cancel all".
    AskNumber,
    /// Say which reply this card needs.
    NeedsReply(CardId),
    NoSuchCard(u8),
    /// Route the utterance as a new command.
    NotAReply,
}

/// Applies one answer to the cards the island shows. Expired cards do not count. Pure: the caller
/// acts on the effect.
pub fn on_reply(answer: Answer, cards: &[Card], now: Instant) -> ReplyEffect {
    let pending: Vec<&Card> = cards
        .iter()
        .filter(|c| c.expires.is_none_or(|e| now < e))
        .collect();
    let armed = |c: &Card| now >= c.armed_at + ARM_DELAY;
    let find = |id: CardId| pending.iter().find(|c| c.id == id).copied();
    match answer {
        Answer::Dismissed(id) => match find(id) {
            Some(c) if armed(c) => ReplyEffect::Cancel(id),
            _ => ReplyEffect::Ignore,
        },
        Answer::Pressed(p) => match find(p.card) {
            Some(c) if armed(c) && !p.held_when_shown => match c.accepts {
                Reply::SendIt if p.card_buttons_send && p.full_text_shown => {
                    ReplyEffect::Confirm(p.card)
                }
                Reply::Yes { .. } => ReplyEffect::Confirm(p.card),
                Reply::SendIt | Reply::Number(_) | Reply::Words(_) | Reply::Any => {
                    ReplyEffect::Ignore
                }
            },
            _ => ReplyEffect::Ignore,
        },
        Answer::Said { reply, in_session } => {
            if pending.is_empty() || reply == Heard::EndSession {
                return ReplyEffect::NotAReply;
            }
            // Any unarmed card holds the reply: it may have been meant for what just appeared.
            if !pending.iter().all(|c| armed(c)) {
                return ReplyEffect::Ignore;
            }
            said(reply, in_session, &pending)
        }
    }
}

fn said(reply: Heard, in_session: bool, pending: &[&Card]) -> ReplyEffect {
    if reply == Heard::CancelAll {
        return ReplyEffect::CancelAll;
    }
    let number = match reply {
        Heard::Send(n) | Heard::Yes(n) | Heard::Verb(_, n) => n,
        Heard::Number(n) => Some(n),
        Heard::BareSend | Heard::No | Heard::CancelAll | Heard::EndSession => None,
    };
    if let Some(n) = number {
        if let Heard::Number(_) = reply {
            let open: Vec<_> = pending.iter().filter(|c| has_option(c, n)).collect();
            if let [only] = open[..] {
                return ReplyEffect::Pick(only.id, n);
            }
        }
        let Some(c) = pending.iter().find(|c| c.number == Some(n)) else {
            return ReplyEffect::NoSuchCard(n);
        };
        return match (accepts(c, reply, in_session), &c.accepts) {
            (false, _) => ReplyEffect::NeedsReply(c.id),
            (true, Reply::Number(_) | Reply::Words(_)) => ReplyEffect::Pick(c.id, n),
            (true, _) => ReplyEffect::Confirm(c.id),
        };
    }
    let fitting: Vec<_> = pending
        .iter()
        .filter(|c| accepts(c, reply, in_session))
        .collect();
    match fitting[..] {
        [] => ReplyEffect::NeedsReply(pending[0].id),
        [only] if reply == Heard::No => ReplyEffect::Cancel(only.id),
        [only] => ReplyEffect::Confirm(only.id),
        _ => ReplyEffect::AskNumber,
    }
}

/// "Yes" never confirms a send, and neither does a bare number: only "send it" does. In a session a
/// bare "yes", "send" or number confirms nothing either, as anyone nearby may say one: "send it" and the
/// card's own verb do.
fn accepts(c: &Card, reply: Heard, in_session: bool) -> bool {
    match (&c.accepts, reply) {
        (_, Heard::No) => true,
        (Reply::SendIt, Heard::Send(_)) => true,
        (Reply::SendIt, Heard::BareSend) => !in_session,
        (Reply::Yes { .. }, Heard::Yes(_) | Heard::Number(_)) => !in_session,
        (Reply::Words(_), Heard::Yes(_)) => !in_session,
        (Reply::Yes { verb, .. }, Heard::Verb(v, _)) => *verb == verb_phrase(v),
        (_, Heard::Number(n)) => has_option(c, n),
        _ => false,
    }
}

fn has_option(c: &Card, n: u8) -> bool {
    match &c.accepts {
        Reply::Number(r) => r.contains(&n),
        Reply::Words(options) => (1..=*options).contains(&n),
        Reply::SendIt | Reply::Yes { .. } | Reply::Any => false,
    }
}

fn verb_phrase(v: CardVerb) -> &'static str {
    match v {
        CardVerb::Delete => "delete it",
        CardVerb::Like => "like it",
        CardVerb::Post => "post it",
        CardVerb::Click => "click it",
        CardVerb::Public => "make it public",
    }
}
