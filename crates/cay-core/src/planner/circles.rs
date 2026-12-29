//! Notices a goal that goes in circles: a step may change the screen every time and still lead only back
//! to where the goal was before, by "back", by scrolling up again, or by the same wrong link.

use super::line::Line;
use super::way::thing;

/// How often a step may be taken again from a window it led back to before the goal ends.
const AGAIN: u32 = 3;

/// A window the goal has been at, and what was done from it.
struct Been {
    text: String,
    /// The things to use, and those of them that hold or are set to something, without their numbers.
    things: Vec<String>,
    set: Vec<String>,
    did: Vec<String>,
}

impl Been {
    /// Nothing is told apart by its number or the cursor. A few things may differ, as a page's
    /// suggestions do, but not its text, nor what a box holds: a sum or a counter is new each time.
    fn is(&self, other: &Been) -> bool {
        let both = |a: &Been, b: &Been| a.things.iter().filter(|t| b.things.contains(t)).count();
        let nearly = |a: &Been, b: &Been| both(a, b) * 10 >= a.things.len() * 9;
        self.text == other.text
            && self.set == other.set
            && nearly(self, other)
            && nearly(other, self)
    }
}

#[derive(Default)]
pub(super) struct Circles {
    been: Vec<Been>,
    /// Where in `been` the goal is now, once a window with anything in it was seen.
    now: Option<usize>,
    /// It was at this window before, and something else came between.
    back: bool,
    /// The last step was new here, and is in what was done from it.
    noted: bool,
    /// The step that was last refused as one taken before.
    refused: Option<String>,
    again: u32,
}

impl Circles {
    pub fn look(&mut self, list: &str, text: &str) {
        self.refused = None;
        if list.is_empty() {
            // Nothing has loaded yet, which says nothing about where it is.
            self.now = None;
            return;
        }
        let lines = list.lines().filter_map(|l| l.split_once(' '));
        let lines = lines.map(|(_, l)| l.replace(" @focused", ""));
        let (set, things) = lines.partition(|l| l.contains("\" = \"") || l.contains("\" ["));
        let here = Been {
            text: text.to_owned(),
            things,
            set,
            did: Vec::new(),
        };
        let at = self.been.iter().position(|b| b.is(&here));
        self.back = at.is_some() && at != self.now;
        self.now = Some(at.unwrap_or_else(|| {
            self.been.push(here);
            self.been.len() - 1
        }));
    }

    /// Everything starts anew: the goal is another one now.
    pub fn forget(&mut self) {
        *self = Circles::default();
    }

    /// The last step did not happen.
    pub fn missed(&mut self) {
        if std::mem::take(&mut self.noted)
            && let Some(b) = self.now.and_then(|i| self.been.get_mut(i))
        {
            b.did.pop();
        }
    }

    /// What to tell the model of what it did from here before.
    pub fn note(&self) -> Option<String> {
        let did = &self.been.get(self.now?)?.did;
        (self.back && !did.is_empty()).then(|| {
            format!(
                "You were at this same window before, and this led back to it: {}. Do something else now: \
                 another thing in the list, another search, or ask.",
                did.join("; ")
            )
        })
    }

    /// Notes the step the model chose here. `Err`: it was taken from here before and led back, which is
    /// said once, since some goals do want the same thing twice.
    pub fn step(&mut self, list: &str, step: &Line) -> Result<(), String> {
        self.noted = false;
        let Some(i) = self.now else { return Ok(()) };
        let name = |n: u8| {
            let mut all = list.lines().filter_map(thing);
            all.find(|t| t.0 == n)
                .map(|(_, role, name, _)| format!("{role} \"{name}\""))
        };
        let said = match step {
            Line::Click(n) => name(*n).map(|t| format!("clicked {t}")),
            Line::Type { at, text, .. } => name(*at).map(|t| format!("typed \"{text}\" into {t}")),
            Line::Scroll { down } => {
                Some(format!("scrolled {}", if *down { "down" } else { "up" }))
            }
            Line::Back => Some("went back".into()),
            Line::Open { what, .. } => Some(format!("opened {what}")),
            _ => None,
        };
        let Some(said) = said else { return Ok(()) };
        let did = &mut self.been[i].did;
        if !did.contains(&said) {
            did.push(said);
            self.noted = true;
            return Ok(());
        }
        if !self.back || self.refused.as_ref() == Some(&said) {
            return Ok(());
        }
        self.again += 1;
        let why = format!(
            "You {said} from this same window before, and it led back here. Do something else."
        );
        self.refused = Some(said);
        Err(why)
    }

    /// It keeps choosing what led it back.
    pub fn stuck(&self) -> bool {
        self.again >= AGAIN
    }
}
