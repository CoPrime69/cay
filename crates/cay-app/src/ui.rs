//! The UI thread's side of the island: feeds the state machine and carries out its effects. It sends
//! commands and never waits for an answer, so the UI thread never waits on a worker.

use std::time::Instant;

use cay_platform::{IslandHandler, IslandInput, Overlay};
use crossbeam_channel::{Receiver, Sender};

use crate::island::{Effect, Island, UiCommand, UiEvent};

pub struct UiDriver {
    island: Island,
    overlay: Box<dyn Overlay>,
    events: Receiver<UiEvent>,
    commands: Sender<UiCommand>,
    quit: bool,
}

impl UiDriver {
    pub fn new(
        overlay: Box<dyn Overlay>,
        events: Receiver<UiEvent>,
        commands: Sender<UiCommand>,
    ) -> UiDriver {
        UiDriver {
            island: Island::new(),
            overlay,
            events,
            commands,
            quit: false,
        }
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                // A frame the backend refuses leaves the last one up; nothing here can fix it.
                Effect::Show(anchor, scene) => {
                    let _ = self.overlay.show(anchor, scene);
                }
                Effect::Hide => self.overlay.hide(),
                Effect::TakeFocus => self.overlay.take_focus(),
                Effect::Send(c) => {
                    self.quit |= c == UiCommand::Quit;
                    // The coordinator gone means the app is ending.
                    let _ = self.commands.send(c);
                }
            }
        }
    }
}

impl IslandHandler for UiDriver {
    fn on_input(&mut self, input: IslandInput, now: Instant) {
        let effects = self.island.on_input(input, now);
        self.apply(effects);
    }

    fn on_wake(&mut self, now: Instant) {
        while let Ok(e) = self.events.try_recv() {
            let effects = self.island.on_event(e, now);
            self.apply(effects);
        }
        let effects = self.island.on_wake(now);
        self.apply(effects);
    }

    fn next_wake(&self) -> Option<Instant> {
        self.island.next_wake()
    }

    fn done(&self) -> bool {
        self.quit
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::fakes::FakeOverlay;
    use cay_platform::{IslandInput, View};
    use crossbeam_channel::unbounded;

    use super::*;
    use crate::island::{DONE_HIDE, TRAY_OPEN, TRAY_QUIT};
    use cay_skill_api::ids::TaskId;

    fn driver() -> (UiDriver, FakeOverlay, Sender<UiEvent>, Receiver<UiCommand>) {
        let overlay = FakeOverlay::default();
        let (ev_tx, ev_rx) = unbounded();
        let (cmd_tx, cmd_rx) = unbounded();
        let d = UiDriver::new(Box::new(overlay.clone()), ev_rx, cmd_tx);
        (d, overlay, ev_tx, cmd_rx)
    }

    #[test]
    fn events_are_drained_on_a_wake_and_reach_the_overlay() {
        let (mut d, overlay, ev, _cmd) = driver();
        ev.send(UiEvent::Listening { session: false }).unwrap();
        d.on_wake(Instant::now());
        let shown = overlay.state().shown.clone().unwrap();
        assert!(matches!(shown.1.view, View::Listening { .. }));
    }

    #[test]
    fn the_tray_takes_focus_through_the_overlay() {
        let (mut d, overlay, _ev, _cmd) = driver();
        d.on_input(IslandInput::Tray(TRAY_OPEN), Instant::now());
        assert!(overlay.log.calls().iter().any(|c| c == "take_focus()"));
    }

    #[test]
    fn quit_ends_the_loop_and_tells_the_coordinator() {
        let (mut d, _o, _ev, cmd) = driver();
        assert!(!d.done());
        d.on_input(IslandInput::Tray(TRAY_QUIT), Instant::now());
        assert!(d.done());
        assert_eq!(cmd.try_recv().unwrap(), UiCommand::Quit);
    }

    #[test]
    fn a_timer_hides_done() {
        let (mut d, overlay, ev, _cmd) = driver();
        let now = Instant::now();
        ev.send(UiEvent::Done {
            task: TaskId(1),
            line: "Done".into(),
            undo: false,
        })
        .unwrap();
        d.on_wake(now);
        assert_eq!(d.next_wake(), Some(now + DONE_HIDE));
        d.on_wake(now + DONE_HIDE);
        assert_eq!(overlay.state().shown, None);
    }
}
