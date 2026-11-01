//! The text box's editing: the text, the caret and its own undo.

use std::time::Instant;

use cay_platform::Key;

/// How many earlier states Ctrl+Z can go back.
const UNDO_DEPTH: usize = 64;

#[derive(Default)]
pub(super) struct TextField {
    text: String,
    /// A byte offset on a character boundary.
    caret: usize,
    undo: Vec<(String, usize)>,
    /// When the line's first key was typed; empty text has none.
    started: Option<Instant>,
}

impl TextField {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn started(&self) -> Option<Instant> {
        self.started
    }

    pub fn insert(&mut self, c: char, now: Instant) {
        if c.is_control() {
            return;
        }
        self.remember();
        self.text.insert(self.caret, c);
        self.caret += c.len_utf8();
        self.started.get_or_insert(now);
    }

    /// Replaces the whole text, as ↑ and an accessibility client do.
    pub fn set(&mut self, text: &str, now: Instant) {
        self.remember();
        self.text = text.chars().filter(|c| !c.is_control()).collect();
        self.caret = self.text.len();
        self.started = (!self.text.is_empty()).then_some(now);
    }

    pub fn undo(&mut self) {
        if let Some((text, caret)) = self.undo.pop() {
            self.text = text;
            self.caret = caret;
            if self.text.is_empty() {
                self.started = None;
            }
        }
    }

    pub fn key(&mut self, key: Key) {
        match key {
            Key::Backspace => {
                if let Some(c) = self.text[..self.caret].chars().next_back() {
                    self.remember();
                    self.caret -= c.len_utf8();
                    self.text.remove(self.caret);
                }
            }
            Key::Delete => {
                if self.caret < self.text.len() {
                    self.remember();
                    self.text.remove(self.caret);
                }
            }
            Key::Left => {
                if let Some(c) = self.text[..self.caret].chars().next_back() {
                    self.caret -= c.len_utf8();
                }
            }
            Key::Right => {
                if let Some(c) = self.text[self.caret..].chars().next() {
                    self.caret += c.len_utf8();
                }
            }
            Key::Home => self.caret = 0,
            Key::End => self.caret = self.text.len(),
            _ => {}
        }
        if self.text.is_empty() {
            self.started = None;
        }
    }

    fn remember(&mut self) {
        if self.undo.len() == UNDO_DEPTH {
            self.undo.remove(0);
        }
        self.undo.push((self.text.clone(), self.caret));
    }
}
