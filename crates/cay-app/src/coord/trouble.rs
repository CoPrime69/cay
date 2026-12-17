//! The one line on the island that says what is off normal. It is worked out whenever the island hears
//! of anything, so nothing watches for it.

use std::cell::Cell;

use cay_core::model::{Lifecycle, Tier};

use super::Coord;
use crate::island::UiEvent;
use crate::strings;

#[derive(Default)]
pub(super) struct Troubles {
    /// The last capture could not open a microphone.
    pub no_mic: bool,
    /// The last request fitted no command, and nobody plans.
    pub unplanned: bool,
    /// Why the models are slower, by its string.
    pub slow: Option<&'static str>,
    told: Cell<Option<&'static str>>,
}

impl Troubles {
    /// Loading decides the tier anew, and a line about it comes right after.
    pub fn models_now(&mut self, to: Lifecycle) {
        let over_memory = self.slow == Some(strings::STATUS_MEMORY_LIMIT);
        match to {
            Lifecycle::Warming { .. } | Lifecycle::Active { tier: Tier::Gpu1 } => self.slow = None,
            // Going over the memory limit can unload them all, and that is the news.
            Lifecycle::Dormant if !over_memory => self.slow = None,
            _ => {}
        }
    }
}

impl Coord {
    fn trouble(&self) -> Option<&'static str> {
        let t = &self.troubles;
        let planner = match &self.planner {
            Some(p) => p.minds.trouble.get(),
            None => t.unplanned.then_some(strings::STATUS_PLANNER_OFF),
        };
        let mic = t.no_mic.then_some(strings::STATUS_NO_MIC);
        mic.or(planner).or(t.slow)
    }

    pub(super) fn tell_trouble(&self) {
        let now = self.trouble();
        if self.troubles.told.replace(now) != now {
            // The UI thread gone means the app is ending.
            if self.ui.events.send(UiEvent::Trouble(now)).is_ok() {
                (self.ui.wake)();
            }
        }
    }
}
