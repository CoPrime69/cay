//! Keeping the island away from a game that has the whole screen (docs/island-spec.md, "Game mode").
//! Looked at when a window comes to the front, when Windows says a program took or gave back the
//! screen, at a press and before a card: never on a timer.

use std::cell::Cell;
use std::path::Path;
use std::time::Instant;

use cay_core::exec::gate::ARM_DELAY;
use cay_core::input::Input;
use cay_platform::{Cue, NotifState, TrayIcon, WindowId};
use cay_skill_api::plan::PlanSource;

use super::worker::Job;
use super::{Coord, Running, UiEvent};
use crate::prefs;

#[derive(Default)]
pub(super) struct Front {
    /// The game's window in front and its process, whether or not it has the whole screen.
    game: Option<(WindowId, u32)>,
    pub(super) withheld: bool,
    /// When the island was last given back.
    back: Option<Instant>,
    /// The cue has said that something waits behind this game.
    cued: Cell<bool>,
    /// The last program the island went away for: its file name and its process.
    pub(super) last: Option<(String, u32)>,
    /// What the user said is no game, by file name in lower case.
    pub(super) not: Vec<String>,
}

/// Whether the island stays away: a game is in front and nothing else is on its screen. One in a window
/// leaves room for the island.
fn stays_away(game: bool, covers: bool, d3d: bool) -> bool {
    game && (covers || d3d)
}

/// Whether a spoken reply begun at `at` can mean a card. Not over a game, where none is seen, and
/// after it only once the cards are back and armed.
fn can_answer(withheld: bool, back: Option<Instant>, at: Instant) -> bool {
    !withheld && back.is_none_or(|b| at >= b + ARM_DELAY)
}

impl Front {
    pub(super) fn new(not: Vec<String>) -> Self {
        Self {
            not,
            ..Self::default()
        }
    }

    /// Whether the cue is due for something that waits behind the game: once for each game in front.
    fn cue(&self, waits: bool) -> bool {
        self.withheld && waits && !self.cued.replace(true)
    }
}

/// What a program is known by here.
pub(super) fn file_name(exe: &Path) -> String {
    let name = exe.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

impl Coord {
    /// The tray's "{app} isn't a game": from now on it is like any other program.
    pub(super) fn not_a_game(&mut self, now: Instant) {
        let Some((name, pid)) = self.front.last.take() else {
            return;
        };
        self.show_tray();
        self.front.not.push(name.to_lowercase());
        self.game_over(pid, now);
        self.keep_not_games();
    }

    /// Settings' "Remove": it may be a game again, from the next time it comes to the front.
    pub(super) fn may_be_a_game(&mut self, name: &str) {
        self.front.not.retain(|n| n != name);
        self.keep_not_games();
    }

    fn keep_not_games(&mut self) {
        let names = &self.front.not;
        let trouble = self.keep(
            prefs::NOT_GAMES,
            (!names.is_empty()).then(|| names.clone().into()),
        );
        self.show_settings(trouble);
    }

    /// This window is in front now. Cay's own never counts as a game.
    pub(super) fn now_in_front(&mut self, w: WindowId, now: Instant) {
        let game = if self.own_windows.contains(&w) {
            None
        } else {
            self.notice_game(w, now)
        };
        self.front.game = game.map(|pid| (w, pid));
        self.judge_front(now);
    }

    /// A program took the whole screen or gave it back, perhaps with no change of window.
    pub(super) fn look_at_front(&mut self, now: Instant) {
        if let Some(w) = self.platform.windows.foreground() {
            self.now_in_front(w, now);
        }
    }

    /// The game ended, whether or not a window has come to the front since.
    pub(super) fn game_gone(&mut self, pid: u32, now: Instant) {
        if self.front.game.is_some_and(|(_, p)| p == pid) {
            self.front.game = None;
            self.judge_front(now);
        }
    }

    /// Withholds the island or gives it back. With no game in front it asks Windows nothing.
    pub(super) fn judge_front(&mut self, now: Instant) {
        if self.locked {
            return;
        }
        let on = self.front.game.is_some_and(|(w, _)| {
            let covers = self.platform.windows.fullscreen(w) == Ok(true);
            let state = self.platform.shell.notification_state();
            stays_away(true, covers, state == Ok(NotifState::FullscreenD3d))
        });
        if on == self.front.withheld {
            return;
        }
        self.front.withheld = on;
        self.front.cued.set(false);
        if on {
            self.clear_outlines();
            let exe =
                |(w, pid)| Some((file_name(&self.platform.windows.process(w).ok()?.exe), pid));
            let last = self.front.game.and_then(exe);
            if last.is_some() && last != self.front.last {
                self.front.last = last;
                self.show_tray();
            }
            self.platform.tray.set_icon(TrayIcon::Dot);
        } else {
            self.front.back = Some(now);
            self.platform.tray.set_icon(TrayIcon::Idle);
        }
        self.tell(UiEvent::Withhold(on));
        self.cue_waiting(!self.cards.is_empty());
        self.machine_step(Input::GameFront(on), now);
    }

    pub(super) fn cue_waiting(&self, waits: bool) {
        if self.front.cue(waits) {
            self.cue(Cue::NeedsYou);
        }
    }

    pub(super) fn can_answer_cards(&self, at: Instant) -> bool {
        can_answer(self.front.withheld, self.front.back, at)
    }

    /// Over a game a rule command runs and shows nothing, as does an undo; what a model worked out waits.
    pub(super) fn ends_unseen(&self, t: &Running) -> bool {
        let ruled = match &t.job {
            Some(Job::Plan(p)) => p.source == PlanSource::L0,
            Some(Job::Undo(_)) => true,
            Some(Job::Goal(..)) | None => false,
        };
        self.front.withheld && ruled
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn only_a_game_with_the_whole_screen_keeps_the_island_away() {
        assert!(stays_away(true, true, false), "a borderless one");
        assert!(stays_away(true, false, true), "an exclusive one");
        assert!(!stays_away(true, false, false), "one in a window");
        assert!(!stays_away(false, true, false), "a film");
    }

    #[test]
    fn a_reply_counts_only_for_cards_that_are_back_and_armed() {
        let t = Instant::now();
        assert!(can_answer(false, None, t));
        assert!(!can_answer(true, None, t));
        assert!(!can_answer(false, Some(t), t));
        assert!(!can_answer(
            false,
            Some(t),
            t + ARM_DELAY - Duration::from_millis(1)
        ));
        assert!(can_answer(false, Some(t), t + ARM_DELAY));
    }

    #[test]
    fn the_cue_plays_once_for_each_game_and_never_without_one() {
        let mut f = Front::default();
        assert!(!f.cue(true));
        f.withheld = true;
        assert!(!f.cue(false));
        assert!(f.cue(true));
        assert!(!f.cue(true));
    }
}
