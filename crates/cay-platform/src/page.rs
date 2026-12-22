//! An ordinary window of Cay's, such as Settings: what it shows and what it reports. The app decides
//! every word and what a press means; a backend only draws the page and sends back ids.

use std::fmt;

use crate::island::{Control, ControlId};
use crate::types::{Key, Mods, Secret};

/// One window's content. A new page replaces the one on screen in place.
#[derive(Clone, Default, PartialEq)]
pub struct Page {
    /// The title bar's text.
    pub title: String,
    /// Width and height inside the frame, in 96ths of an inch.
    pub size: (u16, u16),
    /// The groups at the left; `primary` marks the one shown. Empty for a page without them.
    pub nav: Vec<Control>,
    pub blocks: Vec<Block>,
    /// The buttons at the bottom right, which never scroll away.
    pub footer: Vec<Control>,
    /// The next key is an answer ([`PageInput::Key`]), not something for the window to act on.
    pub capture: bool,
}

/// One part of a page, from top to bottom.
#[derive(Clone, PartialEq)]
pub enum Block {
    Heading(String),
    Text(String),
    /// The small line over a group of rows.
    Section(String),
    Row(Row),
    Field(Field),
    /// Keys drawn as keycaps.
    Keys(Vec<String>),
}

/// A card with a title, a quiet line under it and something at its right.
#[derive(Clone, Default, PartialEq)]
pub struct Row {
    pub title: String,
    pub detail: String,
    pub dot: Option<Dot>,
    /// 0.0 to 1.0.
    pub progress: Option<f32>,
    pub end: End,
}

/// What is at a row's right.
#[derive(Clone, Default, PartialEq)]
pub enum End {
    #[default]
    Nothing,
    Text(String),
    Button(Control),
    /// More than one, from left to right.
    Buttons(Vec<Control>),
    /// On or off; the whole row presses it.
    Switch {
        id: ControlId,
        on: bool,
    },
    /// One of several rows of which one is picked; the whole row presses it.
    Pick {
        id: ControlId,
        on: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Good,
    Attention,
    Bad,
}

/// A box to type or paste into, with its button. What is typed never comes back until it is sent.
/// The box stays the same one, and keeps what is typed, for as long as its button's id does.
#[derive(Clone, Default, PartialEq)]
pub struct Field {
    pub label: String,
    /// Show dots in place of what is typed.
    pub secret: bool,
    /// What is in it when it appears.
    pub text: String,
    /// Pressing it, or Enter in the box, sends the text.
    pub button: Control,
}

/// What a page's window reports.
#[derive(Clone, PartialEq, Eq)]
pub enum PageInput {
    Press(ControlId),
    /// A field's text, sent with its button's id.
    Submit {
        id: ControlId,
        text: Secret,
    },
    /// A key while the page asked for one. Modifiers alone are not reported.
    Key {
        key: Key,
        mods: Mods,
    },
    /// The user closed the window.
    Closed,
}

// A key can be part of what the user types, and `Submit` holds it.
impl fmt::Debug for PageInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Press(id) => f.debug_tuple("Press").field(id).finish(),
            Self::Submit { id, .. } => f.debug_tuple("Submit").field(id).finish(),
            Self::Key { .. } => f.write_str("Key"),
            Self::Closed => f.write_str("Closed"),
        }
    }
}
