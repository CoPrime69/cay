//! When a sound cue plays (docs/island-spec.md, "Sounds"). The sounds themselves are the platform's.

use std::time::{Duration, Instant};

use cay_platform::{Cue, NotifState};
use cay_skill_api::ids::CardId;

use super::Coord;
use crate::prefs::Sounds;

/// A card nobody answered asks once more after this (est.).
const NUDGE: Duration = Duration::from_secs(10);

/// Whether the setting, and what is going on, let a cue play. `game`: one has the screen.
/// `listening`: the microphone is open, and would take the two notes of Done for speech.
fn plays(sounds: Sounds, cue: Cue, game: bool, listening: bool) -> bool {
    let wanted = match sounds {
        Sounds::All => true,
        Sounds::Safety => matches!(cue, Cue::Stop | Cue::NeedsYou),
        Sounds::None => false,
    };
    wanted && (!game || cue == Cue::NeedsYou) && !(listening && cue == Cue::Done)
}

impl Coord {
    /// Plays a cue if it may. The island has been told first, since the audio device can be slow.
    pub(super) fn cue(&self, cue: Cue) {
        let listening = self.capture.is_some() || self.reading.is_some();
        // Whether a game has the screen is asked only for a cue that could play.
        if plays(self.sounds, cue, false, listening)
            && plays(self.sounds, cue, self.game_in_front(), listening)
        {
            self.platform.audio.play_cue(cue);
        }
    }

    fn game_in_front(&self) -> bool {
        let windows = &self.platform.windows;
        let front = || windows.process(windows.foreground()?).ok();
        self.platform.shell.notification_state() == Ok(NotifState::FullscreenD3d)
            || front().is_some_and(|p| self.chains.is_game(p.pid))
    }

    /// Whether the user is at the island already.
    fn in_front(&self) -> bool {
        let front = self.platform.windows.foreground();
        front.is_some_and(|w| self.own_windows.contains(&w))
    }

    /// A new card waits: says so if the user is elsewhere, and once more later if it still does.
    pub(super) fn needs_you(&mut self, card: CardId, now: Instant) {
        if self.in_front() || self.sounds == Sounds::None {
            return;
        }
        self.cue(Cue::NeedsYou);
        self.nudge = Some((card, now + NUDGE));
    }

    pub(super) fn next_nudge(&self) -> Option<Instant> {
        let (card, at) = self.nudge?;
        self.has_card(card).then_some(at)
    }

    pub(super) fn nudge_again(&mut self, now: Instant) {
        if let Some((card, _)) = self.nudge.take_if(|(_, at)| now >= *at)
            && self.has_card(card)
            && !self.in_front()
        {
            self.cue(Cue::NeedsYou);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Cue; 5] = [Cue::Listen, Cue::Heard, Cue::Done, Cue::NeedsYou, Cue::Stop];

    fn playing(sounds: Sounds, game: bool, listening: bool) -> Vec<Cue> {
        let mut cues = ALL.to_vec();
        cues.retain(|c| plays(sounds, *c, game, listening));
        cues
    }

    #[test]
    fn the_setting_a_game_and_an_open_microphone_each_leave_their_cues() {
        assert_eq!(playing(Sounds::All, false, false), ALL);
        let safety = [Cue::NeedsYou, Cue::Stop];
        assert_eq!(playing(Sounds::Safety, false, false), safety);
        assert_eq!(playing(Sounds::None, false, false), []);
        assert_eq!(playing(Sounds::All, true, false), [Cue::NeedsYou]);
        assert_eq!(playing(Sounds::None, true, false), []);
        let open = [Cue::Listen, Cue::Heard, Cue::NeedsYou, Cue::Stop];
        assert_eq!(playing(Sounds::All, false, true), open);
    }
}
