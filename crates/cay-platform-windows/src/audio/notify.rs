//! Device-change notifications. Windows calls the sink on its own threads; the sink only pushes
//! to a channel. A parked thread keeps the registration and its apartment alive.

use std::thread::{self, JoinHandle};

use cay_platform::{PlatformError, Result};
use crossbeam_channel::{Receiver, Sender, bounded};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IMMNotificationClient, IMMNotificationClient_Impl,
};
use windows::core::{PCWSTR, implement};

use super::{Com, enumerator};
use crate::error::{from_hresult, from_io};

#[implement(IMMNotificationClient)]
struct Sink(Sender<()>);

impl Sink {
    /// Queues one signal; one is already enough if the last has not been read.
    fn signal(&self) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Sink_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        self.signal()
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.signal()
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        self.signal()
    }

    fn OnDefaultDeviceChanged(
        &self,
        _: EDataFlow,
        _: ERole,
        _: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.signal()
    }

    /// Fires for things like a volume change, which changes no device, so it is ignored.
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// A live registration. Dropping it unregisters and ends the thread.
pub(super) struct Notify {
    pub(super) changes: Receiver<()>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Notify {
    pub(super) fn start() -> Result<Self> {
        let (changes_tx, changes) = bounded(1);
        let (stop, stop_rx) = bounded::<()>(0);
        let (ready_tx, ready_rx) = bounded(1);
        let thread = thread::Builder::new()
            .name("audio-notify".into())
            .spawn(move || {
                let registered = (|| {
                    let com = Com::init()?;
                    let e = enumerator()?;
                    let sink: IMMNotificationClient = Sink(changes_tx).into();
                    // SAFETY: the enumerator is alive and keeps its own reference to the sink.
                    unsafe { e.RegisterEndpointNotificationCallback(&sink) }
                        .map_err(from_hresult)?;
                    // Objects before the guard: a tuple drops left to right, so COM goes last.
                    Ok::<_, PlatformError>((e, sink, com))
                })();
                match registered {
                    Ok((e, sink, _com)) => {
                        let _ = ready_tx.send(Ok(()));
                        // Parks until the sender drops: no wakeups while nothing changes.
                        let _ = stop_rx.recv();
                        // SAFETY: the same enumerator and sink as registered.
                        let _ = unsafe { e.UnregisterEndpointNotificationCallback(&sink) };
                        drop((e, sink));
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| from_io(&e))?;
        let notify = Self {
            changes,
            stop: Some(stop),
            thread: Some(thread),
        };
        ready_rx.recv().map_err(|_| PlatformError::Os(0))??;
        Ok(notify)
    }
}

impl Drop for Notify {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::Audio::{eCapture, eConsole};
    use windows::core::w;

    use super::*;

    #[test]
    fn every_device_change_signals_a_property_change_does_not_and_signals_coalesce() {
        let (tx, rx) = bounded(1);
        let sink: IMMNotificationClient = Sink(tx).into();
        let id = w!("x");
        let key = PROPERTYKEY::default();
        // SAFETY: the sink is alive and the id is a static string.
        unsafe {
            sink.OnPropertyValueChanged(id, key).unwrap();
            assert!(rx.try_recv().is_err());
            sink.OnDeviceAdded(id).unwrap();
            assert!(rx.try_recv().is_ok());
            sink.OnDeviceRemoved(id).unwrap();
            assert!(rx.try_recv().is_ok());
            sink.OnDeviceStateChanged(id, DEVICE_STATE(1)).unwrap();
            assert!(rx.try_recv().is_ok());
            sink.OnDefaultDeviceChanged(eCapture, eConsole, id).unwrap();
            sink.OnDefaultDeviceChanged(eCapture, eConsole, id).unwrap();
            assert!(rx.try_recv().is_ok());
            assert!(rx.try_recv().is_err());
        }
    }
}
