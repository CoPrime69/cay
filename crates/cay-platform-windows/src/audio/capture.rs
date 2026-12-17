//! The microphone: event-driven WASAPI capture on its own `audio` thread, always 16 kHz mono i16.
//! Samples go only into the frame queue; nothing here logs or prints them.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::{ptr, slice};

use cay_platform::{AecStatus, FRAME_SAMPLES, Frame, MicSource, MicStream, PlatformError, Result};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_EnumeratorName;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW, AUDIO_EFFECT, AUDIO_EFFECT_STATE_ON,
    AudioCategory_Communications, AudioCategory_Other, AudioClientProperties, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient, IAudioClient2, IAudioEffectsManager, IAudioSessionControl2,
    IAudioSessionManager, IMMDevice, IMMDeviceEnumerator, PKEY_AudioEndpoint_FormFactor,
    PKEY_AudioEndpoint_JackSubType, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eCommunications,
    eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoTaskMemFree, STGM_READ};
use windows::core::Interface;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::{Com, active_device, enumerator, is_loopback, string_prop, u32_prop};
use crate::error::{from_hresult, from_io, last_error};

/// A second of frames for a consumer that falls behind; past that the oldest are dropped, as the
/// ring buffer behind it does, because the capture thread never blocks.
const QUEUE_FRAMES: usize = 50;
/// Longest wait for the device's event. A removed device may never signal it, so a timed-out wait
/// asks the device, which then reports the loss. It also bounds how long a close can take.
const WAIT_MS: u32 = 200;
/// The shared-mode buffer Windows is asked for, in 100 ns units: 200 ms.
const BUFFER_HNS: i64 = 2_000_000;
const SAMPLE_RATE: u32 = 16_000;

/// Owns the `audio` thread; dropping it stops the stream and closes the microphone.
struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens the microphone. The stream's COM objects live and die on the `audio` thread, which
/// reports here once the stream runs or has failed.
pub(super) fn open(want_aec: bool, source: MicSource) -> Result<(MicStream, AecStatus)> {
    let (tx, rx) = bounded(QUEUE_FRAMES);
    let (ready_tx, ready_rx) = bounded(1);
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let oldest = rx.clone();
    let thread = thread::Builder::new()
        .name("audio".into())
        .spawn(move || {
            // Declared first, so COM outlives every object below.
            let _com = match Com::init() {
                Ok(com) => com,
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            match start(want_aec, &source) {
                Ok((stream, aec)) => {
                    let _ = ready_tx.send(Ok(aec));
                    // Any failure here is the device going away: ending the thread disconnects
                    // `frames`, which is how the consumer learns of it.
                    let _ = pump(&stream, &tx, &oldest, &thread_stop);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| from_io(&e))?;
    let capture = Capture {
        stop,
        thread: Some(thread),
    };
    let aec = ready_rx.recv().map_err(|_| PlatformError::Os(0))??;
    Ok((MicStream::new(rx, capture), aec))
}

/// A running stream.
struct Stream {
    capture: IAudioCaptureClient,
    client: IAudioClient,
    event: OwnedHandle,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the client is alive; a failure means the device is already gone.
        let _ = unsafe { self.client.Stop() };
    }
}

/// How the driver treats the sound before Cay gets it.
enum Treated {
    /// The communications category is what lets a driver's echo cancellation run.
    Communications,
    /// Straight from the microphone. Effects such as noise removal can take their first 600 ms to warm up
    /// and send silence until then, which loses the first word (measured on a Realtek driver).
    Not,
    /// As the driver likes, for one that has no untreated stream.
    Default,
}

/// A client for `device`, ready to start.
fn client(device: &IMMDevice, treated: Treated) -> Result<IAudioClient> {
    // SAFETY: COM is initialised on this thread and the device is alive.
    let client: IAudioClient =
        unsafe { device.Activate(CLSCTX_INPROC_SERVER, None) }.map_err(capture_error)?;
    let asked = match treated {
        Treated::Communications => Some((AudioCategory_Communications, AUDCLNT_STREAMOPTIONS_NONE)),
        Treated::Not => Some((AudioCategory_Other, AUDCLNT_STREAMOPTIONS_RAW)),
        Treated::Default => None,
    };
    if let Some((category, options)) = asked {
        // It must be set before `Initialize`.
        let props = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            eCategory: category,
            Options: options,
            ..Default::default()
        };
        let client2: IAudioClient2 = client.cast().map_err(capture_error)?;
        // SAFETY: `props` is a valid, sized struct that outlives the call.
        unsafe { client2.SetClientProperties(&props) }.map_err(capture_error)?;
    }
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    // SAFETY: `format` is a valid PCM format that outlives the call.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_HNS,
            0,
            &format,
            None,
        )
    }
    .map_err(capture_error)?;
    Ok(client)
}

fn start(want_aec: bool, source: &MicSource) -> Result<(Stream, AecStatus)> {
    let e = enumerator()?;
    let device = resolve(&e, source)?;
    let client = if want_aec {
        client(&device, Treated::Communications)?
    } else {
        match client(&device, Treated::Not) {
            Ok(c) => c,
            // It may have no such stream. Any other trouble comes again and is reported then.
            Err(_) => client(&device, Treated::Default)?,
        }
    };
    // SAFETY: null attributes and name ask for an unnamed auto-reset event; failure is checked.
    let raw = unsafe { CreateEventW(ptr::null(), 0, 0, ptr::null()) };
    if raw.is_null() {
        return Err(last_error());
    }
    // SAFETY: a new handle that nothing else owns.
    let event = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: the client is initialised for event callbacks; `Stream` keeps the event with it.
    unsafe { client.SetEventHandle(HANDLE(event.as_raw_handle())) }.map_err(capture_error)?;
    // Lowered media is a nuisance, not a reason to lose the microphone, and with no playback
    // device there is nothing to duck.
    let _ = opt_out_of_ducking(&e);
    let aec = aec_status(&client);
    // SAFETY: the client is initialised.
    let capture = unsafe { client.GetService() }.map_err(capture_error)?;
    // SAFETY: the client is initialised and its event is set.
    unsafe { client.Start() }.map_err(capture_error)?;
    Ok((
        Stream {
            capture,
            client,
            event,
        },
        aec,
    ))
}

/// The endpoint a source names. Looked up on each open, so a default that moved is followed.
fn resolve(e: &IMMDeviceEnumerator, source: &MicSource) -> Result<IMMDevice> {
    let default = |role| {
        // SAFETY: the enumerator is alive; the flow and role are valid constants.
        unsafe { e.GetDefaultAudioEndpoint(eCapture, role) }.map_err(from_hresult)
    };
    match source {
        MicSource::Device(id) => {
            let device = active_device(e, id)?;
            // A playback endpoint id is an endpoint, but not a microphone.
            if flow_is_capture(&device)? {
                Ok(device)
            } else {
                Err(PlatformError::NotFound)
            }
        }
        MicSource::Communications => default(eCommunications),
        MicSource::Default => {
            let mic = default(eConsole)?;
            if !is_bluetooth(&mic)? {
                return Ok(mic);
            }
            // SAFETY: as above. No default playback device means no headset to protect.
            let render = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole) };
            if !render.is_ok_and(|r| is_bluetooth(&r).unwrap_or(false)) {
                return Ok(mic);
            }
            Ok(wired_capture(e)?.unwrap_or(mic))
        }
    }
}

fn flow_is_capture(device: &IMMDevice) -> Result<bool> {
    let endpoint: windows::Win32::Media::Audio::IMMEndpoint =
        device.cast().map_err(from_hresult)?;
    // SAFETY: the endpoint is alive.
    Ok(unsafe { endpoint.GetDataFlow() }.map_err(from_hresult)? == eCapture)
}

/// The first active microphone that is neither on Bluetooth nor a loopback input.
fn wired_capture(e: &IMMDeviceEnumerator) -> Result<Option<IMMDevice>> {
    // SAFETY: the enumerator is alive; the flow and state mask are valid constants.
    let list =
        unsafe { e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }.map_err(from_hresult)?;
    // SAFETY: the collection is alive.
    for i in 0..unsafe { list.GetCount() }.map_err(from_hresult)? {
        // SAFETY: `i` is below the collection's count.
        let d = unsafe { list.Item(i) }.map_err(from_hresult)?;
        // SAFETY: the device is alive; read access needs no rights.
        let props = unsafe { d.OpenPropertyStore(STGM_READ) }.map_err(from_hresult)?;
        let jack = string_prop(&props, &PKEY_AudioEndpoint_JackSubType)?;
        let form = u32_prop(&props, &PKEY_AudioEndpoint_FormFactor)?;
        if !is_bluetooth(&d)? && !is_loopback(false, form, jack.as_deref()) {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

fn is_bluetooth(device: &IMMDevice) -> Result<bool> {
    // SAFETY: the device is alive; read access needs no rights.
    let props = unsafe { device.OpenPropertyStore(STGM_READ) }.map_err(from_hresult)?;
    Ok(bluetooth_enumerator(
        string_prop(&props, &PKEY_Device_EnumeratorName)?.as_deref(),
    ))
}

/// Windows' Bluetooth bus enumerators all start `BTH`: `BTHENUM`, `BTHHFENUM`, `BTHLEDEVICE`.
fn bluetooth_enumerator(name: Option<&str>) -> bool {
    name.and_then(|n| n.get(..3))
        .is_some_and(|p| p.eq_ignore_ascii_case("BTH"))
}

/// Tells Windows not to lower other apps' audio for Cay. The preference exists only on a playback
/// session (on a capture one Windows answers `AUDCLNT_E_WRONG_ENDPOINT_TYPE`), so it is set on
/// this process's session on the default communications playback device.
pub(super) fn opt_out_of_ducking(e: &IMMDeviceEnumerator) -> Result<()> {
    // SAFETY: the enumerator is alive; the flow and role are valid constants.
    let device =
        unsafe { e.GetDefaultAudioEndpoint(eRender, eCommunications) }.map_err(from_hresult)?;
    // SAFETY: COM is initialised on this thread and the device is alive.
    let manager: IAudioSessionManager =
        unsafe { device.Activate(CLSCTX_INPROC_SERVER, None) }.map_err(capture_error)?;
    // SAFETY: no session id asks for this process's default session.
    let session = unsafe { manager.GetAudioSessionControl(None, 0) }.map_err(capture_error)?;
    let session: IAudioSessionControl2 = session.cast().map_err(capture_error)?;
    // SAFETY: the session is alive.
    unsafe { session.SetDuckingPreference(true) }.map_err(capture_error)
}

/// Whether echo cancellation runs on the stream; `Unknown` where Windows cannot say (before
/// build 22000 the effects manager does not exist).
fn aec_status(client: &IAudioClient) -> AecStatus {
    // SAFETY: the client is initialised.
    let Ok(manager) = (unsafe { client.GetService::<IAudioEffectsManager>() }) else {
        return AecStatus::Unknown;
    };
    let (mut effects, mut count) = (ptr::null_mut::<AUDIO_EFFECT>(), 0u32);
    // SAFETY: both out-pointers are valid; on success the array is the caller's to free.
    if unsafe { manager.GetAudioEffects(&mut effects, &mut count) }.is_err() {
        return AecStatus::Unknown;
    }
    if effects.is_null() {
        return AecStatus::Off;
    }
    // SAFETY: Windows returned `count` initialised effects at `effects`.
    let status = aec_of(unsafe { slice::from_raw_parts(effects, count as usize) });
    // SAFETY: freed once, after its last read.
    unsafe { CoTaskMemFree(Some(effects as *const _)) };
    status
}

fn aec_of(effects: &[AUDIO_EFFECT]) -> AecStatus {
    let on = effects.iter().any(|e| {
        e.id == AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION && e.state == AUDIO_EFFECT_STATE_ON
    });
    if on { AecStatus::On } else { AecStatus::Off }
}

/// Opening a device another app holds exclusively is `Busy`; a device that left meanwhile is
/// `NotFound`.
fn capture_error(e: windows::core::Error) -> PlatformError {
    match e.code() {
        AUDCLNT_E_DEVICE_IN_USE => PlatformError::Busy,
        AUDCLNT_E_DEVICE_INVALIDATED => PlatformError::NotFound,
        _ => from_hresult(e),
    }
}

/// Moves packets into frames until asked to stop or the device fails.
fn pump(
    s: &Stream,
    tx: &Sender<Frame>,
    oldest: &Receiver<Frame>,
    stop: &AtomicBool,
) -> windows::core::Result<()> {
    let mut framer = Framer::default();
    let mut emit = |frame| queue(tx, oldest, frame);
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: the event lives as long as `s`. A timeout falls through to asking the device.
        unsafe { WaitForSingleObject(s.event.as_raw_handle(), WAIT_MS) };
        // SAFETY: the capture client is alive.
        while unsafe { s.capture.GetNextPacketSize() }? > 0 {
            let (mut data, mut count, mut flags) = (ptr::null_mut(), 0u32, 0u32);
            // SAFETY: the out-pointers are valid; timestamps are optional.
            unsafe {
                s.capture
                    .GetBuffer(&mut data, &mut count, &mut flags, None, None)
            }?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                // Windows says to ignore the buffer's contents for a silent packet.
                framer.push((0..count).map(|_| 0), &mut emit);
            } else {
                // SAFETY: GetBuffer returned `count` frames of the 2-byte format asked for, valid
                // until ReleaseBuffer. Read as bytes because their alignment is not promised.
                let bytes = unsafe { slice::from_raw_parts(data, count as usize * 2) };
                let samples = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b));
                framer.push(samples, &mut emit);
            }
            // SAFETY: releases exactly what GetBuffer returned.
            unsafe { s.capture.ReleaseBuffer(count) }?;
        }
    }
    Ok(())
}

/// Queues a frame without ever blocking the capture thread, dropping the oldest when full.
fn queue(tx: &Sender<Frame>, oldest: &Receiver<Frame>, frame: Frame) {
    if let Err(TrySendError::Full(frame)) = tx.try_send(frame) {
        let _ = oldest.try_recv();
        let _ = tx.try_send(frame);
    }
}

/// Cuts packets of any size into whole frames. No `Debug`: it holds samples.
struct Framer {
    buf: Frame,
    len: usize,
}

impl Default for Framer {
    fn default() -> Self {
        Self {
            buf: [0; FRAME_SAMPLES],
            len: 0,
        }
    }
}

impl Framer {
    fn push(&mut self, samples: impl Iterator<Item = i16>, out: &mut impl FnMut(Frame)) {
        for s in samples {
            self.buf[self.len] = s;
            self.len += 1;
            if self.len == FRAME_SAMPLES {
                out(self.buf);
                self.len = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use windows::Win32::Foundation::E_ACCESSDENIED;
    use windows::Win32::Media::Audio::{AUDIO_EFFECT_STATE, AUDIO_EFFECT_STATE_OFF};
    use windows::Win32::Media::KernelStreaming::AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION;
    use windows::core::{Error, GUID};

    use super::*;

    proptest! {
        /// However packets are cut, frames carry the samples in order, and only whole frames.
        #[test]
        fn framing_keeps_every_sample_in_order(
            samples in prop::collection::vec(any::<i16>(), 0..2000),
            cuts in prop::collection::vec(1usize..700, 1..40),
        ) {
            let mut framer = Framer::default();
            let mut frames = Vec::new();
            let mut rest = &samples[..];
            for cut in cuts.iter().cycle() {
                if rest.is_empty() { break; }
                let (now, later) = rest.split_at((*cut).min(rest.len()));
                framer.push(now.iter().copied(), &mut |f| frames.push(f));
                rest = later;
            }
            let whole = samples.len() / FRAME_SAMPLES;
            prop_assert_eq!(frames.len(), whole);
            prop_assert_eq!(frames.concat(), &samples[..whole * FRAME_SAMPLES]);
            prop_assert_eq!(framer.len, samples.len() % FRAME_SAMPLES);
        }
    }

    #[test]
    fn a_full_queue_drops_its_oldest_frame_without_blocking() {
        let (tx, rx) = bounded(2);
        for v in 1..=3 {
            queue(&tx, &rx, [v; FRAME_SAMPLES]);
        }
        assert_eq!(rx.recv().unwrap()[0], 2);
        assert_eq!(rx.recv().unwrap()[0], 3);
    }

    fn effect(id: GUID, state: AUDIO_EFFECT_STATE) -> AUDIO_EFFECT {
        AUDIO_EFFECT {
            id,
            canSetState: false.into(),
            state,
        }
    }

    #[test]
    fn echo_cancellation_is_on_only_when_that_effect_runs() {
        let aec = AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION;
        let noise = AUDIO_EFFECT_TYPE_NOISE_SUPPRESSION;
        assert_eq!(aec_of(&[]), AecStatus::Off);
        assert_eq!(
            aec_of(&[effect(noise, AUDIO_EFFECT_STATE_ON)]),
            AecStatus::Off
        );
        assert_eq!(
            aec_of(&[effect(aec, AUDIO_EFFECT_STATE_OFF)]),
            AecStatus::Off
        );
        assert_eq!(
            aec_of(&[
                effect(noise, AUDIO_EFFECT_STATE_OFF),
                effect(aec, AUDIO_EFFECT_STATE_ON)
            ]),
            AecStatus::On
        );
    }

    #[test]
    fn capture_errors_map_to_their_variant() {
        let map = |hr| capture_error(Error::from_hresult(hr));
        assert_eq!(map(AUDCLNT_E_DEVICE_IN_USE), PlatformError::Busy);
        assert_eq!(map(AUDCLNT_E_DEVICE_INVALIDATED), PlatformError::NotFound);
        // The Windows microphone privacy switch is off.
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
    }

    #[test]
    fn only_bluetooth_buses_count_as_bluetooth() {
        for name in ["BTHENUM", "BTHHFENUM", "BTHLEDEVICE", "bthenum"] {
            assert!(bluetooth_enumerator(Some(name)), "{name}");
        }
        for name in ["USB", "HDAUDIO", "SWD", "", "BT", "é"] {
            assert!(!bluetooth_enumerator(Some(name)), "{name}");
        }
        assert!(!bluetooth_enumerator(None));
    }
}
