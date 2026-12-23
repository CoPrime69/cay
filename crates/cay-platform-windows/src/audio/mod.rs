//! `Audio` on Core Audio (docs/architecture.md, "Windows backend").

mod capture;
mod cue;
mod notify;
mod play;
mod policy;
mod speak;

use std::ptr;
use std::sync::{Mutex, PoisonError};

use cay_platform::{
    AecStatus, Audio, AudioDevice, Cue, DeviceId, MicSource, MicStream, PlatformError, Receiver,
    Result, Roles,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_INVALIDARG, PROPERTYKEY, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    PKEY_AudioEndpoint_FormFactor, PKEY_AudioEndpoint_JackSubType, UnknownFormFactor, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::Media::KernelStreaming::KSNODETYPE_ANALOG_CONNECTOR;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, PCWSTR, PWSTR};

use self::policy::{CLSID_POLICY_CONFIG, IPolicyConfig};
use crate::error::from_hresult;

/// The three default-device roles, in `Roles` field order.
const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

/// `Audio` on Core Audio: listing endpoints, setting the default one, the microphone and cues.
///
/// - `devices` lists the active playback and capture endpoints (`IMMDeviceEnumerator`), each with
///   its endpoint id, friendly name, direction and the roles it is the default for. A capture
///   endpoint is `loopback` when it records what the PC plays, the way "Stereo Mix" does
///   (`is_loopback`).
/// - `set_default` makes an active endpoint the default for each role asked, through the
///   undocumented `IPolicyConfig` (module `policy`). An id that is not an active endpoint is
///   `NotFound`; a Windows build without `IPolicyConfig` is `Unsupported`, and a refused switch is
///   `Os(hresult)`. Either way the caller can open the Sound panel instead. Roles set before a
///   refused one stay set; the previous defaults, read with `devices`, are the undo record. No
///   roles only checks the id.
///
/// - `open_mic` captures on an `audio` thread of its own (module `capture`) and always opts out of
///   ducking. `frames` disconnects when the device is lost.
/// - `device_changes` starts its notification thread on the first call.
///
/// Each device-list call initialises COM on the calling thread for its own duration: it joins the process's
/// multithreaded apartment, or, on a thread already in a single-threaded apartment, uses that
/// one and leaves it initialised. The endpoint objects are free-threaded, live only inside the
/// call and are released before COM is uninitialised.
#[derive(Default)]
pub struct WinAudio {
    notify: Mutex<Option<notify::Notify>>,
    voice: speak::Voice,
    player: play::Player,
}

impl Audio for WinAudio {
    fn open_mic(&self, want_aec: bool, source: MicSource) -> Result<(MicStream, AecStatus)> {
        capture::open(want_aec, source)
    }

    fn device_changes(&self) -> Result<Receiver<()>> {
        let mut slot = self.notify.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = slot.as_ref() {
            return Ok(n.changes.clone());
        }
        let n = notify::Notify::start()?;
        let changes = n.changes.clone();
        *slot = Some(n);
        Ok(changes)
    }

    /// `NotFound` with no playback device. `open_mic` does this too, on every open.
    fn set_ducking_opt_out(&self) -> Result<()> {
        let _com = Com::init()?;
        capture::opt_out_of_ducking(&enumerator()?)
    }

    fn play_wav(&self, wav: &[u8]) -> Result<()> {
        cue::play_wav(wav)
    }

    fn play_cue(&self, cue: Cue) {
        cue::play(cue);
    }

    fn play(&self, sound: Vec<i16>, rate: u32) {
        self.player.play(sound, rate);
    }

    fn speak(&self, line: &str) {
        self.voice.say(line);
    }

    fn hush(&self) {
        self.player.stop();
        self.voice.hush();
    }

    /// The meter is on whichever output was the default when it was asked for.
    fn output_level(&self) -> Option<Box<dyn Fn() -> f32>> {
        let com = Com::init().ok()?;
        // SAFETY: COM is initialised on this thread; the results are owned interfaces.
        let meter: IAudioMeterInformation = unsafe {
            enumerator()
                .ok()?
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()?
                .Activate(CLSCTX_INPROC_SERVER, None)
                .ok()?
        };
        // In this order, so COM outlives the meter.
        let held = (meter, com);
        Some(Box::new(move || {
            let (meter, _) = &held;
            // SAFETY: the interface is alive, and the closure never leaves this thread.
            unsafe { meter.GetPeakValue() }.unwrap_or(0.0)
        }))
    }

    /// Playback and capture devices.
    fn devices(&self) -> Result<Vec<AudioDevice>> {
        let _com = Com::init()?;
        let enumerator = enumerator()?;
        let mut list = Vec::new();
        for (flow, output) in [(eRender, true), (eCapture, false)] {
            let mut defaults: [Option<String>; 3] = Default::default();
            for (d, role) in defaults.iter_mut().zip(ROLES) {
                *d = default_id(&enumerator, flow, role)?;
            }
            let is = |i: usize, id: &str| defaults[i].as_deref() == Some(id);
            // SAFETY: the enumerator is alive; the flow and state mask are valid constants.
            let endpoints = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }
                .map_err(from_hresult)?;
            // SAFETY: the collection is alive.
            for i in 0..unsafe { endpoints.GetCount() }.map_err(from_hresult)? {
                // SAFETY: `i` is below the collection's count.
                let device = unsafe { endpoints.Item(i) }.map_err(from_hresult)?;
                let id = device_id(&device)?;
                // SAFETY: the device is alive; read access needs no rights.
                let props = unsafe { device.OpenPropertyStore(STGM_READ) }.map_err(from_hresult)?;
                let jack = string_prop(&props, &PKEY_AudioEndpoint_JackSubType)?;
                list.push(AudioDevice {
                    name: string_prop(&props, &PKEY_Device_FriendlyName)?.unwrap_or_default(),
                    output,
                    default_for: Roles {
                        console: is(0, &id),
                        multimedia: is(1, &id),
                        communications: is(2, &id),
                    },
                    loopback: is_loopback(
                        output,
                        u32_prop(&props, &PKEY_AudioEndpoint_FormFactor)?,
                        jack.as_deref(),
                    ),
                    id: DeviceId(id),
                });
            }
        }
        Ok(list)
    }

    fn volume(&self) -> Result<u8> {
        let _com = Com::init()?;
        // SAFETY: the interface is alive.
        let level = unsafe { endpoint_volume()?.GetMasterVolumeLevelScalar() };
        Ok((level.map_err(from_hresult)? * 100.0).round() as u8)
    }

    fn set_volume(&self, percent: u8) -> Result<()> {
        let _com = Com::init()?;
        let level = f32::from(percent.min(100)) / 100.0;
        // SAFETY: the interface is alive, the level is 0 to 1 and the event context may be null.
        unsafe { endpoint_volume()?.SetMasterVolumeLevelScalar(level, ptr::null()) }
            .map_err(from_hresult)
    }

    /// Makes a device the default for the given roles.
    fn set_default(&self, id: &DeviceId, roles: Roles) -> Result<()> {
        let _com = Com::init()?;
        active_device(&enumerator()?, id)?;
        let wide: Vec<u16> = id.0.encode_utf16().chain([0]).collect();
        let id = PCWSTR(wide.as_ptr());
        let wanted = [roles.console, roles.multimedia, roles.communications];
        if !wanted.contains(&true) {
            return Ok(());
        }
        // SAFETY: COM is initialised on this thread; the result is an owned interface whose
        // vtable `policy::Vtable` describes.
        let policy: IPolicyConfig =
            unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_INPROC_SERVER) }
                .map_err(from_hresult)?;
        for (role, _) in ROLES.into_iter().zip(wanted).filter(|&(_, want)| want) {
            // SAFETY: `id` is NUL-terminated and outlives the call.
            unsafe { policy.set_default_endpoint(id, role) }.map_err(from_hresult)?;
        }
        Ok(())
    }
}

/// COM on the calling thread for one call. Declared before every COM object of the call, so it
/// drops after all of them.
struct Com {
    /// This call initialised COM, so it uninitialises it.
    owned: bool,
}

impl Com {
    fn init() -> Result<Self> {
        // SAFETY: no preconditions; a success is balanced by `drop`, which runs on this thread
        // because a `Com` never leaves the call that made it.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            // The thread is in a single-threaded apartment its owner set up; use that one.
            return Ok(Self { owned: false });
        }
        hr.ok().map_err(from_hresult)?;
        Ok(Self { owned: true })
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances this thread's successful CoInitializeEx in `init`.
            unsafe { CoUninitialize() };
        }
    }
}

/// The active endpoint with this id; anything else is `NotFound`.
fn active_device(e: &IMMDeviceEnumerator, id: &DeviceId) -> Result<IMMDevice> {
    if id.0.contains('\0') {
        return Err(PlatformError::NotFound);
    }
    let wide: Vec<u16> = id.0.encode_utf16().chain([0]).collect();
    // SAFETY: the enumerator is alive and `wide` is NUL-terminated and outlives the call.
    let device = unsafe { e.GetDevice(PCWSTR(wide.as_ptr())) }.map_err(lookup_error)?;
    // SAFETY: the device is alive.
    if unsafe { device.GetState() }.map_err(from_hresult)? != DEVICE_STATE_ACTIVE {
        return Err(PlatformError::NotFound);
    }
    Ok(device)
}

/// The volume control of the default output, which is the one the taskbar's slider moves.
fn endpoint_volume() -> Result<IAudioEndpointVolume> {
    // SAFETY: COM is initialised on this thread; both results are owned interfaces.
    unsafe {
        enumerator()?
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(from_hresult)?
            .Activate(CLSCTX_INPROC_SERVER, None)
            .map_err(from_hresult)
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialised on this thread; the result is an owned interface.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
        .map_err(from_hresult)
}

/// The id of the default endpoint for `flow` and `role`; `None` when there is none.
fn default_id(e: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Result<Option<String>> {
    // SAFETY: the enumerator is alive; the flow and role are valid constants.
    match unsafe { e.GetDefaultAudioEndpoint(flow, role) }.map_err(from_hresult) {
        Ok(device) => device_id(&device).map(Some),
        Err(PlatformError::NotFound) => Ok(None),
        Err(err) => Err(err),
    }
}

fn device_id(device: &IMMDevice) -> Result<String> {
    // SAFETY: the device is alive; the string is the caller's to free.
    let id: PWSTR = unsafe { device.GetId() }.map_err(from_hresult)?;
    // SAFETY: GetId returned a NUL-terminated string it allocated with CoTaskMemAlloc.
    let s = String::from_utf16_lossy(unsafe { id.as_wide() });
    // SAFETY: freed once, after its last read.
    unsafe { CoTaskMemFree(Some(id.0 as *const _)) };
    Ok(s)
}

/// A string property; `None` when it is empty or not a string.
fn string_prop(props: &IPropertyStore, key: &PROPERTYKEY) -> Result<Option<String>> {
    // SAFETY: the store is alive and `key` outlives the call.
    let mut v = unsafe { props.GetValue(key) }.map_err(from_hresult)?;
    Ok(take_string(&mut v))
}

/// A 32-bit unsigned property; `None` when it is empty or of another type.
fn u32_prop(props: &IPropertyStore, key: &PROPERTYKEY) -> Result<Option<u32>> {
    // SAFETY: the store is alive and `key` outlives the call.
    let mut v = unsafe { props.GetValue(key) }.map_err(from_hresult)?;
    Ok(take_u32(&mut v))
}

/// Reads a string out of a property value and clears it. The `windows` crate's `PROPVARIANT`
/// frees nothing when dropped, so every value `GetValue` returns is cleared here.
fn take_string(v: &mut PROPVARIANT) -> Option<String> {
    // SAFETY: `vt` says which union member is set; a VT_LPWSTR one holds a NUL-terminated
    // string or null, read before the clear frees it.
    let s = unsafe {
        let v = &v.Anonymous.Anonymous;
        let s = v.Anonymous.pwszVal;
        (v.vt == VT_LPWSTR && !s.is_null()).then(|| String::from_utf16_lossy(s.as_wide()))
    };
    clear(v);
    s
}

/// Reads a 32-bit unsigned number out of a property value and clears it, as `take_string` does.
fn take_u32(v: &mut PROPVARIANT) -> Option<u32> {
    // SAFETY: `vt` says which union member is set.
    let n = unsafe {
        let v = &v.Anonymous.Anonymous;
        (v.vt == VT_UI4).then_some(v.Anonymous.ulVal)
    };
    clear(v);
    n
}

/// Frees what a property value owns and leaves it empty.
fn clear(v: &mut PROPVARIANT) {
    // SAFETY: `v` is a valid PROPVARIANT whose contents nothing else holds. The call fails only
    // for a type it cannot free, which leaves `v` as it was.
    let _ = unsafe { PropVariantClear(v) };
}

/// A capture endpoint that records the PC's own output, like a Realtek codec's "Stereo Mix":
/// its form factor is unknown and its jack subtype is the generic analog connector, while the
/// microphones and headsets recorded in `tests/fixtures/audio-endpoints.txt` name their kind.
/// Virtual cables are not recognised; no recording of one exists yet.
fn is_loopback(output: bool, form_factor: Option<u32>, jack_subtype: Option<&str>) -> bool {
    let jack = jack_subtype.and_then(|s| GUID::try_from(s.trim_matches(['{', '}'])).ok());
    !output
        && form_factor == Some(UnknownFormFactor.0 as u32)
        && jack == Some(KSNODETYPE_ANALOG_CONNECTOR)
}

/// Looking an endpoint up by id: a string that is not an endpoint id at all is `E_INVALIDARG`,
/// which here means no such endpoint, like `E_NOTFOUND` for an id no endpoint has.
fn lookup_error(e: windows::core::Error) -> PlatformError {
    if e.code() == E_INVALIDARG {
        return PlatformError::NotFound;
    }
    from_hresult(e)
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
    use windows::Win32::System::Com::CoTaskMemAlloc;
    use windows::Win32::System::Variant::{VARENUM, VT_EMPTY};
    use windows::core::{Error, HRESULT};

    use super::*;

    const ENDPOINTS: &str = include_str!("../../tests/fixtures/audio-endpoints.txt");

    #[test]
    fn only_stereo_mix_style_capture_endpoints_are_loopback() {
        let mut rows = 0;
        for line in ENDPOINTS.lines().filter(|l| !l.starts_with('#')) {
            let f: Vec<&str> = line.split('\t').collect();
            let [flow, form_factor, jack, loopback, what] = f[..] else {
                panic!("bad fixture line {line:?}");
            };
            let got = is_loopback(flow == "playback", form_factor.parse().ok(), Some(jack));
            assert_eq!(got, loopback == "yes", "{what}");
            rows += 1;
        }
        assert_eq!(rows, 11);
    }

    #[test]
    fn missing_or_unparsable_properties_are_not_loopback() {
        let jack = "{DFF21FE1-F70F-11D0-B917-00A0C9223196}";
        assert!(is_loopback(false, Some(10), Some(jack)));
        assert!(is_loopback(false, Some(10), Some(&jack.to_lowercase())));
        assert!(!is_loopback(true, Some(10), Some(jack)));
        assert!(!is_loopback(false, None, Some(jack)));
        assert!(!is_loopback(false, Some(10), None));
        assert!(!is_loopback(false, Some(10), Some("not a guid")));
    }

    #[test]
    fn an_unknown_or_malformed_id_is_not_found() {
        let map = |hr| lookup_error(Error::from_hresult(hr));
        // E_NOTFOUND, for an id no endpoint has.
        assert_eq!(
            map(HRESULT(0x8007_0490_u32 as i32)),
            PlatformError::NotFound
        );
        assert_eq!(map(E_INVALIDARG), PlatformError::NotFound);
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
    }

    /// A `VT_LPWSTR` value as `GetValue` returns one: the string is the caller's to free.
    fn string_value(s: &str) -> PROPVARIANT {
        let wide: Vec<u16> = s.encode_utf16().chain([0]).collect();
        // SAFETY: allocates a buffer the copy below fills; PropVariantClear frees it.
        let p = unsafe { CoTaskMemAlloc(wide.len() * 2) }.cast::<u16>();
        assert!(!p.is_null());
        let mut v = PROPVARIANT::default();
        // SAFETY: `p` holds `wide.len()` u16s; the union member set matches `vt`.
        unsafe {
            p.copy_from_nonoverlapping(wide.as_ptr(), wide.len());
            let inner = &mut v.Anonymous.Anonymous;
            inner.vt = VT_LPWSTR;
            inner.Anonymous.pwszVal = PWSTR(p);
        }
        v
    }

    fn vt(v: &PROPVARIANT) -> VARENUM {
        // SAFETY: `vt` is set on every PROPVARIANT, empty ones included.
        unsafe { v.Anonymous.Anonymous.vt }
    }

    #[test]
    fn reading_a_property_value_frees_it() {
        let mut v = string_value("Speakers");
        assert_eq!(take_string(&mut v).as_deref(), Some("Speakers"));
        assert_eq!(vt(&v), VT_EMPTY);
        // A string where a number was expected is freed too.
        let mut v = string_value("10");
        assert_eq!(take_u32(&mut v), None);
        assert_eq!(vt(&v), VT_EMPTY);
    }
}
