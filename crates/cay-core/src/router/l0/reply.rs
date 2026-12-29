//! The closed reply vocabulary: the one list of utterances that answer a card or pick from a numbered
//! list. It matches only a whole normalised utterance of at most [`MAX_REPLY_WORDS`] words, so
//! "haan, aur Rahul ko bhi bhej" is a new command, not a "yes". Nothing else is a reply.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The longest reply, in normalised words.
pub const MAX_REPLY_WORDS: usize = 4;

/// An answer to a card. Which card it applies to, and whether that card accepts it, is the card
/// layer's decision ("yes" never confirms a send).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Reply {
    /// "send it", "bhej do"; with a number ("send 2", "doosra bhejo") it names the card.
    Send(Option<u8>),
    /// "send" or "bhejo" alone, a word anyone near an open microphone may say: a session needs more.
    BareSend,
    /// "yes", "haan", "ok"; "yes 2" names the card.
    Yes(Option<u8>),
    /// A card's own verb ("delete it", "hata do", "delete 2"), which a voice session needs in place
    /// of a bare "yes".
    Verb(CardVerb, Option<u8>),
    /// "no", "nahi", "cancel", "ruko", "stop".
    No,
    /// "cancel all": every pending card.
    CancelAll,
    /// A bare number while no numbered list or badges show.
    Number(u8),
    /// "done", "bas", "that's all": ends a voice session.
    EndSession,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CardVerb {
    Delete,
    Like,
    Post,
    Click,
    Public,
}

/// What an entry of the vocabulary means before the precedence rule places a number.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Closed {
    Reply(Reply),
    /// A bare number: the pending list's item if a list is pending, else the badge, else a reply.
    Number(u8),
    /// "option 7": always the pending list.
    Option(u8),
    /// "click 7", "badge 7": always the overlay badge.
    Badge(u8),
}

const SEND: &[&str] = &[
    "send it",
    "yes send it",
    "ok send it",
    "bhej do",
    "haan bhej do",
    "bhej de",
    "send kar do",
    "send karo",
];
const BARE_SEND: &[&str] = &["send", "bhejo"];
const YES: &[&str] = &[
    "yes", "yeah", "yep", "haan", "ha", "ok", "okay", "do it", "karo",
];
const NO: &[&str] = &[
    "no",
    "nahi",
    "nope",
    "cancel",
    "cancel it",
    "ruko",
    "ruk jao",
    "stop",
    "stop it",
    "stop that",
    "never mind",
    "rehne do",
    "mat karo",
];
const END_SESSION: &[&str] = &[
    "done",
    "bas",
    "thats all",
    "thats it",
    "stop listening",
    "bas itna hi",
    "goodbye",
    "bye",
    "close yourself",
    "close cay",
    "go away",
];
const VERBS: &[(&str, CardVerb)] = &[
    ("delete", CardVerb::Delete),
    ("like", CardVerb::Like),
    ("post", CardVerb::Post),
    ("click", CardVerb::Click),
    ("public", CardVerb::Public),
];
const NUMBER_WORDS: [&str; 9] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
];
const ORDINALS: [&str; 9] = [
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
];
const HINDI_ORDINALS: [&str; 9] = [
    "pehla", "doosra", "teesra", "chautha", "paanchva", "chhatha", "saatva", "aathva", "nauva",
];
/// Cards and list items answer to 1-9 (the island's digit keys); badges and long lists to two digits.
const MAX_CARD_NUMBER: u8 = 9;
const MAX_LIST_NUMBER: u8 = 99;

/// Every entry, as normalised text, and its meaning. Built once; [`lookup`] reads it.
pub fn vocabulary() -> &'static HashMap<String, Closed> {
    static TABLE: OnceLock<HashMap<String, Closed>> = OnceLock::new();
    TABLE.get_or_init(build)
}

/// The meaning of a whole normalised utterance, if it is in the vocabulary.
pub fn lookup(words: &[&str]) -> Option<Closed> {
    if words.is_empty() || words.len() > MAX_REPLY_WORDS {
        return None;
    }
    vocabulary().get(&words.join(" ")).copied()
}

fn build() -> HashMap<String, Closed> {
    let mut t = HashMap::new();
    let mut add = |k: String, v: Closed| {
        let old = t.insert(k, v);
        debug_assert!(old.is_none(), "a reply entry is listed twice");
    };
    let reply = Closed::Reply;
    for s in SEND {
        add(s.to_string(), reply(Reply::Send(None)));
    }
    for s in BARE_SEND {
        add(s.to_string(), reply(Reply::BareSend));
    }
    for s in YES {
        add(s.to_string(), reply(Reply::Yes(None)));
    }
    for s in NO {
        add(s.to_string(), reply(Reply::No));
    }
    add("cancel all".into(), reply(Reply::CancelAll));
    for s in END_SESSION {
        add(s.to_string(), reply(Reply::EndSession));
    }
    for &(verb, v) in VERBS {
        add(format!("{verb} it"), reply(Reply::Verb(v, None)));
        add(format!("{verb} karo"), reply(Reply::Verb(v, None)));
    }
    add("hata do".into(), reply(Reply::Verb(CardVerb::Delete, None)));
    add(
        "make it public".into(),
        reply(Reply::Verb(CardVerb::Public, None)),
    );
    for n in 1..=MAX_LIST_NUMBER {
        add(n.to_string(), Closed::Number(n));
        add(format!("option {n}"), Closed::Option(n));
        add(format!("click {n}"), Closed::Badge(n));
        add(format!("badge {n}"), Closed::Badge(n));
    }
    for n in 1..=MAX_CARD_NUMBER {
        let i = usize::from(n - 1);
        let (word, ordinal, hindi) = (NUMBER_WORDS[i], ORDINALS[i], HINDI_ORDINALS[i]);
        for w in [word, ordinal, hindi] {
            add(w.to_string(), Closed::Number(n));
        }
        for w in [
            format!("number {n}"),
            format!("number {word}"),
            format!("the {ordinal}"),
            format!("{ordinal} one"),
            format!("the {ordinal} one"),
            format!("{ordinal} wala"),
            format!("{hindi} wala"),
            format!("{hindi} option"),
            format!("{ordinal} option"),
            format!("the {ordinal} option"),
        ] {
            add(w, Closed::Number(n));
        }
        add(format!("option {word}"), Closed::Option(n));
        add(format!("click {word}"), Closed::Badge(n));
        add(format!("badge {word}"), Closed::Badge(n));
        add(format!("{hindi} bhejo"), reply(Reply::Send(Some(n))));
        for num in [n.to_string(), word.to_string()] {
            add(format!("send {num}"), reply(Reply::Send(Some(n))));
            add(format!("yes {num}"), reply(Reply::Yes(Some(n))));
            for &(verb, v) in VERBS.iter().filter(|(_, v)| *v != CardVerb::Click) {
                add(format!("{verb} {num}"), reply(Reply::Verb(v, Some(n))));
            }
        }
    }
    t
}
