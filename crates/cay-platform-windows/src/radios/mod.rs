//! `Radios` on `Windows.Devices.Radios` (docs/architecture.md, "Windows backend").

mod logic;

use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{PlatformError, RadioState, Radios, Result};
use crossbeam_channel::{Sender, bounded};
use windows::Devices::Radios::{Radio, RadioAccessStatus, RadioKind, RadioState as OsState};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::core::IInspectable;
use windows_sys::Win32::Foundation::ERROR_TIMEOUT;

use crate::error::{from_hresult, from_io};
use logic::OsRadio;

/// The OS did not answer in time.
const TIMED_OUT: PlatformError = PlatformError::Os(ERROR_TIMEOUT as i64);
/// How long one radio gets to report its new state after the OS accepted the switch (est.).
const CONFIRM_WAIT: Duration = Duration::from_secs(5);
/// How long a caller waits for a whole call, so a wedged OS call cannot hold a worker (est.).
const CALL_LIMIT: Duration = Duration::from_secs(15);

/// [`Radios`] on `Windows.Devices.Radios`.
///
/// - A read lists the machine's radios of that kind (`NotFound` when it has none, `Unsupported`
///   when this Windows has no radios API) and reports on if any is on, else off if any can be
///   switched, else disabled. A radio whose state Windows calls unknown cannot be controlled, so
///   it counts as disabled.
/// - A switch asks `RequestAccessAsync` when a radio has to move, calls `SetStateAsync` on each
///   radio of that kind that is not disabled, and returns once each reports the new state, which
///   `StateChanged` signals. Already there is `Ok` with no OS call that changes anything; only
///   disabled radios is `Denied`; access the user turned off in Settings is `NeedsConsent`, any
///   other refusal `Denied`; no new state in time is `Os(ERROR_TIMEOUT)`, with the switch possibly
///   still landing, so the caller reads the state and never retries a switch on its own. Once the
///   caller has stopped waiting, no further radio starts to move.
/// - Every call runs on a thread of its own in the process's multithreaded apartment, which stays
///   alive from the first call on ([`keep_mta`]), and the caller waits at most [`CALL_LIMIT`]. So
///   any thread may call, a single-threaded apartment included, and a stuck OS call costs one parked
///   thread and never a worker. The WinRT objects live and die on that thread, and the
///   `StateChanged` handler only pushes a message on a channel.
#[derive(Debug, Default)]
pub struct WinRadios;

impl Radios for WinRadios {
    fn wifi_state(&self) -> Result<RadioState> {
        read(RadioKind::WiFi)
    }

    fn set_wifi(&self, on: bool) -> Result<()> {
        switch(RadioKind::WiFi, on)
    }

    fn bluetooth_state(&self) -> Result<RadioState> {
        read(RadioKind::Bluetooth)
    }

    fn set_bluetooth(&self, on: bool) -> Result<()> {
        switch(RadioKind::Bluetooth, on)
    }
}

fn read(kind: RadioKind) -> Result<RadioState> {
    on_own_thread(CALL_LIMIT, move || logic::read(&radios_of(kind)?))
}

fn switch(kind: RadioKind, on: bool) -> Result<()> {
    let give_up = Instant::now() + CALL_LIMIT;
    on_own_thread(CALL_LIMIT, move || {
        logic::switch(&radios_of(kind)?, on, request_access, CONFIRM_WAIT, give_up)
    })
}

/// Keeps the process's multithreaded apartment alive from now on, so a thread with no apartment is
/// in it. Without this, the last thread leaving that apartment unloads the radios class while the
/// `windows` crate still caches its factory, and the next call jumps into the unloaded library. The
/// cookie is never given back, on purpose.
fn keep_mta() -> Result<()> {
    static KEPT: OnceLock<Result<()>> = OnceLock::new();
    *KEPT.get_or_init(|| {
        // SAFETY: no preconditions; it only adds a reference to the apartment.
        unsafe { CoIncrementMTAUsage() }
            .map(|_| ())
            .map_err(from_hresult)
    })
}

/// Runs `call` on a new thread in the multithreaded apartment and waits up to `limit` for its result.
fn on_own_thread<T: Send + 'static>(
    limit: Duration,
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let (done, result) = bounded(1);
    thread::Builder::new()
        .name("radios".into())
        .spawn(move || {
            // The caller may have stopped waiting.
            let _ = done.send(keep_mta().and_then(|()| call()));
        })
        .map_err(|e| from_io(&e))?;
    result.recv_timeout(limit).unwrap_or(Err(TIMED_OUT))
}

fn radios_of(kind: RadioKind) -> Result<Vec<Radio>> {
    let all = Radio::GetRadiosAsync()
        .and_then(|list| list.join())
        .map_err(from_hresult)?;
    let mut mine = Vec::new();
    for radio in &all {
        if radio.Kind().map_err(from_hresult)? == kind {
            mine.push(radio);
        }
    }
    Ok(mine)
}

fn request_access() -> Result<()> {
    let status = Radio::RequestAccessAsync()
        .and_then(|access| access.join())
        .map_err(from_hresult)?;
    check_access(status)
}

fn check_access(status: RadioAccessStatus) -> Result<()> {
    match status {
        RadioAccessStatus::Allowed => Ok(()),
        RadioAccessStatus::DeniedByUser => Err(PlatformError::NeedsConsent),
        _ => Err(PlatformError::Denied),
    }
}

fn to_state(state: OsState) -> RadioState {
    match state {
        OsState::On => RadioState::On,
        OsState::Off => RadioState::Off,
        // "Unknown" is Windows's word for a radio in a bad or uncontrollable state.
        _ => RadioState::Disabled,
    }
}

impl OsRadio for Radio {
    fn state(&self) -> Result<RadioState> {
        self.State().map(to_state).map_err(from_hresult)
    }

    fn set(&self, on: bool) -> Result<()> {
        let value = if on { OsState::On } else { OsState::Off };
        let status = self
            .SetStateAsync(value)
            .and_then(|set| set.join())
            .map_err(from_hresult)?;
        check_access(status)
    }

    fn watch(&self, changed: Sender<()>) -> Result<i64> {
        self.StateChanged(&TypedEventHandler::<Radio, IInspectable>::new(
            move |_, _| {
                // The waiter may already have returned.
                let _ = changed.send(());
                Ok(())
            },
        ))
        .map_err(from_hresult)
    }

    fn unwatch(&self, cookie: i64) {
        // A handler that stays behind only sends on a channel nobody reads.
        let _ = self.RemoveStateChanged(cookie);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn os_states_map_to_their_variant_and_unknown_cannot_be_controlled() {
        assert_eq!(to_state(OsState::On), RadioState::On);
        assert_eq!(to_state(OsState::Off), RadioState::Off);
        assert_eq!(to_state(OsState::Disabled), RadioState::Disabled);
        assert_eq!(to_state(OsState::Unknown), RadioState::Disabled);
        assert_eq!(to_state(OsState(99)), RadioState::Disabled);
    }

    #[test]
    fn only_allowed_access_passes() {
        assert_eq!(check_access(RadioAccessStatus::Allowed), Ok(()));
        // The user can change this one in Settings.
        assert_eq!(
            check_access(RadioAccessStatus::DeniedByUser),
            Err(PlatformError::NeedsConsent)
        );
        assert_eq!(
            check_access(RadioAccessStatus::DeniedBySystem),
            Err(PlatformError::Denied)
        );
        assert_eq!(
            check_access(RadioAccessStatus::Unspecified),
            Err(PlatformError::Denied)
        );
    }

    /// The real OS. Asking for access moves no radio; a machine with no radios API refuses.
    #[test]
    fn asking_the_os_for_access_changes_no_state() {
        let before = read(RadioKind::WiFi);
        let answer = on_own_thread(CALL_LIMIT, request_access);
        println!("access: {answer:?}");
        assert!(
            matches!(
                answer,
                Ok(())
                    | Err(PlatformError::NeedsConsent
                        | PlatformError::Denied
                        | PlatformError::Unsupported)
            ),
            "{answer:?}"
        );
        assert_eq!(read(RadioKind::WiFi), before);
    }

    #[test]
    fn the_call_runs_on_its_own_thread_and_returns_its_result() {
        let caller = thread::current().id();
        let got = on_own_thread(Duration::from_secs(30), move || {
            assert_ne!(thread::current().id(), caller);
            Err(PlatformError::Busy)
        });
        assert_eq!(got, Err::<(), _>(PlatformError::Busy));
    }

    #[test]
    fn a_call_that_never_returns_gives_up_at_the_limit() {
        let t = Instant::now();
        let got = on_own_thread(Duration::from_millis(20), || {
            thread::sleep(Duration::from_secs(30));
            Ok(())
        });
        assert_eq!(got, Err(TIMED_OUT));
        assert!(t.elapsed() < Duration::from_secs(10));
    }
}
