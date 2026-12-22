//! The UI thread's side of the island and the Settings window: feeds both and carries out what they ask. It sends
//! commands and never waits for an answer, so the UI thread never waits on a worker.

use std::time::Instant;

use cay_platform::{IslandHandler, IslandInput, Overlay, PageInput};
use crossbeam_channel::{Receiver, Sender};

use crate::island::{Effect, Island, TRAY_QUIT, UiCommand, UiEvent};
use crate::settings::{Act, Window};

pub struct UiDriver {
    island: Island,
    /// The Settings window, while it is open.
    settings: Option<Window>,
    /// The first run isn't over: the tray leads to its window, and the island stays away.
    locked: bool,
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
            settings: None,
            locked: false,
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
                    let _ = self.overlay.show(anchor, *scene);
                }
                Effect::Hide => self.overlay.hide(),
                Effect::TakeFocus => self.overlay.take_focus(),
                Effect::Send(c) => self.send(c),
            }
        }
    }

    fn send(&mut self, c: UiCommand) {
        self.quit |= c == UiCommand::Quit;
        // The coordinator gone means the app is ending.
        let _ = self.commands.send(c);
    }

    fn on_page(&mut self, input: PageInput) {
        let Some(w) = &mut self.settings else { return };
        match w.on_input(input) {
            Act::Nothing => {}
            Act::Redraw => self.show_settings(false),
            Act::Send(c) => {
                self.send(c);
                // A press that ended a question, such as which shortcut, shows now.
                self.show_settings(false);
            }
            Act::Close => self.close_settings(),
            Act::Finish(c) => {
                self.close_settings();
                self.locked = false;
                self.send(c);
            }
        }
    }

    fn close_settings(&mut self) {
        self.settings = None;
        let _ = self.overlay.page(None, false);
        self.send(UiCommand::SettingsClosed);
    }

    fn show_settings(&self, raise: bool) {
        if let Some(w) = &self.settings {
            // A page the backend refuses leaves the last one up; nothing here can fix it.
            let _ = self.overlay.page(Some(w.page()), raise);
        }
    }

    fn on_event(&mut self, e: UiEvent, now: Instant) {
        match e {
            UiEvent::OpenSettings(state) => {
                self.locked = state.setup.is_some();
                self.settings.get_or_insert_default().set(*state);
                self.show_settings(true);
            }
            UiEvent::Settings(state) => {
                if let Some(w) = &mut self.settings {
                    w.set(*state);
                    self.show_settings(false);
                }
            }
            UiEvent::Download(d) => {
                if let Some(w) = &mut self.settings {
                    w.set_download(d);
                    self.show_settings(false);
                }
            }
            e => {
                if let UiEvent::Withhold(on) = e {
                    self.overlay.withhold(on);
                }
                let effects = self.island.on_event(e, now);
                self.apply(effects);
            }
        }
    }
}

impl IslandHandler for UiDriver {
    fn on_input(&mut self, input: IslandInput, now: Instant) {
        if let IslandInput::Page(p) = input {
            return self.on_page(p);
        }
        if self.locked && input != IslandInput::Tray(TRAY_QUIT) {
            if matches!(input, IslandInput::Tray(_)) {
                self.send(UiCommand::OpenSettings);
            }
            return;
        }
        let effects = self.island.on_input(input, now);
        self.apply(effects);
    }

    fn on_wake(&mut self, now: Instant) {
        while let Ok(e) = self.events.try_recv() {
            self.on_event(e, now);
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
    use crate::island::{DONE_HIDE, TRAY_OPEN};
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
    fn settings_open_follow_what_is_true_and_close() {
        let (mut d, overlay, ev, cmd) = driver();
        let state = Box::<crate::settings::State>::default;
        // Closed, it is not opened by a change somewhere else.
        ev.send(UiEvent::Settings(state())).unwrap();
        d.on_wake(Instant::now());
        assert!(overlay.state().page.is_none());
        ev.send(UiEvent::OpenSettings(state())).unwrap();
        d.on_wake(Instant::now());
        assert!(overlay.state().page.is_some());
        d.on_input(IslandInput::Page(PageInput::Closed), Instant::now());
        assert!(overlay.state().page.is_none());
        assert_eq!(cmd.try_recv().unwrap(), UiCommand::SettingsClosed);
    }

    #[test]
    fn until_setup_is_over_the_tray_leads_only_to_it() {
        let (mut d, overlay, ev, cmd) = driver();
        let state = crate::settings::State {
            setup: Some(crate::settings::Setup {
                gpu: None,
                cuda: false,
                recommended: Default::default(),
                needed: 1,
                graphics: 0,
                speech: 0,
            }),
            ..Default::default()
        };
        ev.send(UiEvent::OpenSettings(Box::new(state))).unwrap();
        d.on_wake(Instant::now());
        d.on_input(IslandInput::Tray(TRAY_OPEN), Instant::now());
        assert_eq!(cmd.try_recv().unwrap(), UiCommand::OpenSettings);
        assert!(overlay.state().shown.is_none(), "no island");
        d.on_input(IslandInput::Tray(TRAY_QUIT), Instant::now());
        assert!(d.done());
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
