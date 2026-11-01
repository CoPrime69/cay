//! What the radio backend decides, apart from the OS calls, so every case can be run without
//! touching a real radio.

use std::time::{Duration, Instant};

use cay_platform::{PlatformError, RadioState, Result};
use crossbeam_channel::{Sender, unbounded};

use super::TIMED_OUT;

/// One radio of one kind, as the OS gives it.
pub(super) trait OsRadio {
    fn state(&self) -> Result<RadioState>;
    fn set(&self, on: bool) -> Result<()>;
    /// Sends on `changed` whenever the radio's state changes, until [`OsRadio::unwatch`].
    fn watch(&self, changed: Sender<()>) -> Result<i64>;
    fn unwatch(&self, cookie: i64);
}

/// The state to report for one kind of radio: on if any is on, else off if any can be switched,
/// else disabled. `NotFound` when the machine has none.
pub(super) fn read<R: OsRadio>(radios: &[R]) -> Result<RadioState> {
    let mut seen = None;
    for r in radios {
        seen = Some(match (seen, r.state()?) {
            (_, RadioState::On) | (Some(RadioState::On), _) => RadioState::On,
            (_, RadioState::Off) | (Some(RadioState::Off), _) => RadioState::Off,
            _ => RadioState::Disabled,
        });
    }
    seen.ok_or(PlatformError::NotFound)
}

/// Turns every radio of one kind on or off and waits up to `wait` per radio for it to report the
/// new state. A radio already there or disabled is left alone; `access` runs only when one will
/// move. `Denied` when all are disabled. On an error the radios already switched stay switched:
/// nothing is retried or rolled back, and the caller's verify reads the state. At `give_up` the
/// caller has stopped waiting, so from then on no further radio starts to move.
pub(super) fn switch<R: OsRadio>(
    radios: &[R],
    on: bool,
    access: impl FnOnce() -> Result<()>,
    wait: Duration,
    give_up: Instant,
) -> Result<()> {
    let want = if on { RadioState::On } else { RadioState::Off };
    let mut movable = Vec::with_capacity(radios.len());
    let mut already = false;
    for r in radios {
        match r.state()? {
            RadioState::Disabled => {}
            state if state == want => already = true,
            _ => movable.push(r),
        }
    }
    if movable.is_empty() {
        return match (radios.is_empty(), already) {
            (true, _) => Err(PlatformError::NotFound),
            (false, true) => Ok(()),
            (false, false) => Err(PlatformError::Denied),
        };
    }
    access()?;
    movable.iter().try_for_each(|r| {
        if Instant::now() >= give_up {
            return Err(TIMED_OUT);
        }
        move_one(*r, on, want, wait)
    })
}

/// Watches first, so a change that lands right after `set` is not missed.
fn move_one<R: OsRadio>(r: &R, on: bool, want: RadioState, wait: Duration) -> Result<()> {
    let (changed, events) = unbounded();
    let cookie = r.watch(changed)?;
    let result = r.set(on).and_then(|()| {
        let deadline = Instant::now() + wait;
        loop {
            if r.state()? == want {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(TIMED_OUT);
            }
            // A wake at the deadline reads the state once more, for a driver that sends no event.
            let _ = events.recv_deadline(deadline);
        }
    });
    r.unwatch(cookie);
    result
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    const LONG: Duration = Duration::from_secs(30);
    const STATES: [RadioState; 3] = [RadioState::On, RadioState::Off, RadioState::Disabled];

    /// A scripted radio: `set` applies at once unless told otherwise, and fires its watcher.
    struct Scripted {
        state: Cell<RadioState>,
        calls: RefCell<Vec<&'static str>>,
        set_fails: Option<PlatformError>,
        /// `set` succeeds but the state never moves.
        stuck: bool,
        /// `set` moves the state without firing the watcher, as a driver that skips the event.
        silent: bool,
        watcher: RefCell<Option<Sender<()>>>,
    }

    fn radio(state: RadioState) -> Scripted {
        Scripted {
            state: Cell::new(state),
            calls: RefCell::default(),
            set_fails: None,
            stuck: false,
            silent: false,
            watcher: RefCell::default(),
        }
    }

    impl OsRadio for Scripted {
        fn state(&self) -> Result<RadioState> {
            Ok(self.state.get())
        }
        fn set(&self, on: bool) -> Result<()> {
            self.calls.borrow_mut().push("set");
            if let Some(e) = self.set_fails {
                return Err(e);
            }
            if !self.stuck {
                self.state
                    .set(if on { RadioState::On } else { RadioState::Off });
                if !self.silent {
                    self.watcher.borrow().as_ref().unwrap().send(()).unwrap();
                }
            }
            Ok(())
        }
        fn watch(&self, changed: Sender<()>) -> Result<i64> {
            self.calls.borrow_mut().push("watch");
            *self.watcher.borrow_mut() = Some(changed);
            Ok(7)
        }
        fn unwatch(&self, cookie: i64) {
            assert_eq!(cookie, 7);
            self.calls.borrow_mut().push("unwatch");
            *self.watcher.borrow_mut() = None;
        }
    }

    fn allowed() -> Result<()> {
        Ok(())
    }

    fn later() -> Instant {
        Instant::now() + LONG
    }

    #[test]
    fn reading_no_radio_is_not_found() {
        assert_eq!(read::<Scripted>(&[]), Err(PlatformError::NotFound));
    }

    #[test]
    fn reading_several_radios_says_on_if_any_is_on_else_off_if_any_can_be_switched() {
        for a in STATES {
            for b in STATES {
                let got = read(&[radio(a), radio(b)]).unwrap();
                let want = if a == RadioState::On || b == RadioState::On {
                    RadioState::On
                } else if a == RadioState::Off || b == RadioState::Off {
                    RadioState::Off
                } else {
                    RadioState::Disabled
                };
                assert_eq!(got, want, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn switching_no_radio_is_not_found_and_asks_for_nothing() {
        let asked = Cell::new(false);
        let got = switch::<Scripted>(
            &[],
            true,
            || {
                asked.set(true);
                Ok(())
            },
            LONG,
            later(),
        );
        assert_eq!(got, Err(PlatformError::NotFound));
        assert!(!asked.get());
    }

    #[test]
    fn a_radio_already_in_the_state_is_not_touched_and_access_is_not_asked() {
        for (state, on) in [(RadioState::On, true), (RadioState::Off, false)] {
            let r = radio(state);
            let asked = Cell::new(false);
            let got = switch(
                std::slice::from_ref(&r),
                on,
                || {
                    asked.set(true);
                    Ok(())
                },
                LONG,
                later(),
            );
            assert_eq!(got, Ok(()));
            assert!(!asked.get());
            assert!(r.calls.borrow().is_empty());
        }
    }

    #[test]
    fn a_disabled_radio_is_denied_with_no_os_call() {
        for on in [true, false] {
            let r = radio(RadioState::Disabled);
            let got = switch(std::slice::from_ref(&r), on, allowed, LONG, later());
            assert_eq!(got, Err(PlatformError::Denied));
            assert!(r.calls.borrow().is_empty());
            assert_eq!(r.state.get(), RadioState::Disabled);
        }
    }

    #[test]
    fn a_refused_access_request_stops_before_any_radio_is_touched() {
        let r = radio(RadioState::On);
        let got = switch(
            std::slice::from_ref(&r),
            false,
            || Err(PlatformError::NeedsConsent),
            LONG,
            later(),
        );
        assert_eq!(got, Err(PlatformError::NeedsConsent));
        assert!(r.calls.borrow().is_empty());
        assert_eq!(r.state.get(), RadioState::On);
    }

    #[test]
    fn switching_watches_before_it_sets_and_stops_watching_after() {
        let r = radio(RadioState::On);
        let got = switch(std::slice::from_ref(&r), false, allowed, LONG, later());
        assert_eq!(got, Ok(()));
        assert_eq!(r.state.get(), RadioState::Off);
        assert_eq!(*r.calls.borrow(), ["watch", "set", "unwatch"]);
    }

    #[test]
    fn every_radio_that_can_move_is_switched_and_a_disabled_one_is_left() {
        let rs = [
            radio(RadioState::On),
            radio(RadioState::Disabled),
            radio(RadioState::Off),
            radio(RadioState::On),
        ];
        assert_eq!(switch(&rs, false, allowed, LONG, later()), Ok(()));
        assert_eq!(read(&rs), Ok(RadioState::Off));
        assert_eq!(rs[1].state.get(), RadioState::Disabled);
        assert!(rs[1].calls.borrow().is_empty());
        assert!(rs[2].calls.borrow().is_empty());
        assert_eq!(rs[3].state.get(), RadioState::Off);
    }

    #[test]
    fn a_refused_set_comes_back_as_is_and_the_watcher_is_removed() {
        let mut r = radio(RadioState::Off);
        r.set_fails = Some(PlatformError::Denied);
        let got = switch(std::slice::from_ref(&r), true, allowed, LONG, later());
        assert_eq!(got, Err(PlatformError::Denied));
        assert_eq!(*r.calls.borrow(), ["watch", "set", "unwatch"]);
    }

    #[test]
    fn a_later_radios_failure_does_not_undo_the_earlier_one() {
        // A side effect is never retried or rolled back here; the caller's verify reads the state.
        let mut second = radio(RadioState::On);
        second.set_fails = Some(PlatformError::Busy);
        let rs = [radio(RadioState::On), second];
        assert_eq!(
            switch(&rs, false, allowed, LONG, later()),
            Err(PlatformError::Busy)
        );
        assert_eq!(rs[0].state.get(), RadioState::Off);
    }

    #[test]
    fn a_radio_that_never_moves_times_out_and_stops_being_watched() {
        let mut r = radio(RadioState::On);
        r.stuck = true;
        let wait = Duration::from_millis(20);
        let got = switch(std::slice::from_ref(&r), false, allowed, wait, later());
        assert_eq!(got, Err(TIMED_OUT));
        assert_eq!(*r.calls.borrow(), ["watch", "set", "unwatch"]);
    }

    #[test]
    fn a_change_with_no_event_is_still_seen_when_the_wait_ends() {
        let mut r = radio(RadioState::On);
        r.silent = true;
        let wait = Duration::from_millis(5);
        let got = switch(std::slice::from_ref(&r), false, allowed, wait, later());
        assert_eq!(got, Ok(()));
    }

    #[test]
    fn at_the_callers_limit_no_radio_is_touched() {
        let r = radio(RadioState::On);
        let got = switch(
            std::slice::from_ref(&r),
            false,
            allowed,
            LONG,
            Instant::now(),
        );
        assert_eq!(got, Err(TIMED_OUT));
        assert!(r.calls.borrow().is_empty());
        assert_eq!(r.state.get(), RadioState::On);
    }

    /// A radio whose state moves on another thread some time after `set`, as a driver's does.
    struct Late {
        state: Arc<Mutex<RadioState>>,
        watcher: RefCell<Option<Sender<()>>>,
    }

    impl OsRadio for Late {
        fn state(&self) -> Result<RadioState> {
            Ok(*self.state.lock().unwrap())
        }
        fn set(&self, on: bool) -> Result<()> {
            let state = self.state.clone();
            let changed = self.watcher.borrow().clone().unwrap();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(20));
                *state.lock().unwrap() = if on { RadioState::On } else { RadioState::Off };
                changed.send(()).unwrap();
            });
            Ok(())
        }
        fn watch(&self, changed: Sender<()>) -> Result<i64> {
            *self.watcher.borrow_mut() = Some(changed);
            Ok(1)
        }
        fn unwatch(&self, _cookie: i64) {}
    }

    #[test]
    fn a_slow_radio_past_the_callers_limit_stops_the_next_one_from_starting() {
        let late = || Late {
            state: Arc::new(Mutex::new(RadioState::Off)),
            watcher: RefCell::default(),
        };
        let rs = [late(), late()];
        // The first radio takes 20 ms to move, so the limit has passed before the second one's turn.
        let give_up = Instant::now() + Duration::from_millis(1);
        let got = switch(&rs, true, allowed, LONG, give_up);
        assert_eq!(got, Err(TIMED_OUT));
        assert_eq!(*rs[1].state.lock().unwrap(), RadioState::Off);
    }

    #[test]
    fn the_wait_ends_on_the_change_event_and_not_at_the_limit() {
        let r = Late {
            state: Arc::new(Mutex::new(RadioState::Off)),
            watcher: RefCell::default(),
        };
        let t = Instant::now();
        let got = switch(std::slice::from_ref(&r), true, allowed, LONG, later());
        assert_eq!(got, Ok(()));
        assert!(t.elapsed() < LONG / 2);
    }
}
