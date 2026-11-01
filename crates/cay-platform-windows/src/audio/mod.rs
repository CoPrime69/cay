//! The device half of `Audio` on Core Audio (docs/architecture.md, "Windows backend").

mod policy;

use cay_platform::{AudioDevice, DeviceId, PlatformError, Result, Roles};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, E_INVALIDARG, E_NOINTERFACE, ERROR_NOT_FOUND, PROPERTYKEY,
    REGDB_E_CLASSNOTREG, RPC_E_CHANGED_MODE,
};
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    PKEY_AudioEndpoint_FormFactor, PKEY_AudioEndpoint_JackSubType, UnknownFormFactor, eCapture,
    eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::Media::KernelStreaming::KSNODETYPE_ANALOG_CONNECTOR;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};

use self::policy::{CLSID_POLICY_CONFIG, IPolicyConfig};
use crate::error::from_hresult;

/// The three default-device roles, in `Roles` field order.
const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];

/// The device half of `Audio` on Core Audio: listing endpoints and setting the default one.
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
/// The microphone, ducking and cue methods of `Audio` come with capture, which is when this type
/// implements the trait.
///
/// Each call initialises COM on the calling thread for its own duration: it joins the process's
/// multithreaded apartment, or, on a thread already in a single-threaded apartment, uses that
/// one and leaves it initialised. The endpoint objects are free-threaded, live only inside the
/// call and are released before COM is uninitialised.
#[derive(Default)]
pub struct WinAudio;

impl WinAudio {
    /// Playback and capture devices.
    pub fn devices(&self) -> Result<Vec<AudioDevice>> {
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

    /// Makes a device the default for the given roles.
    pub fn set_default(&self, id: &DeviceId, roles: Roles) -> Result<()> {
        if id.0.contains('\0') {
            return Err(PlatformError::NotFound);
        }
        let wide: Vec<u16> = id.0.encode_utf16().chain([0]).collect();
        let id = PCWSTR(wide.as_ptr());
        let _com = Com::init()?;
        let enumerator = enumerator()?;
        // SAFETY: the enumerator is alive and `id` is NUL-terminated and outlives the call.
        let device = unsafe { enumerator.GetDevice(id) }.map_err(lookup_error)?;
        // SAFETY: the device is alive.
        if unsafe { device.GetState() }.map_err(from_hresult)? != DEVICE_STATE_ACTIVE {
            return Err(PlatformError::NotFound);
        }
        let wanted = [roles.console, roles.multimedia, roles.communications];
        if !wanted.contains(&true) {
            return Ok(());
        }
        // SAFETY: COM is initialised on this thread; the result is an owned interface whose
        // vtable `policy::Vtable` describes.
        let policy: IPolicyConfig =
            unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_INPROC_SERVER) }
                .map_err(policy_error)?;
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

fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialised on this thread; the result is an owned interface.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
        .map_err(from_hresult)
}

/// The id of the default endpoint for `flow` and `role`; `None` when there is none.
fn default_id(e: &IMMDeviceEnumerator, flow: EDataFlow, role: ERole) -> Result<Option<String>> {
    // SAFETY: the enumerator is alive; the flow and role are valid constants.
    match unsafe { e.GetDefaultAudioEndpoint(flow, role) } {
        Ok(device) => device_id(&device).map(Some),
        Err(err) if err.code() == not_found() => Ok(None),
        Err(err) => Err(from_hresult(err)),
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
    let v = unsafe { props.GetValue(key) }.map_err(from_hresult)?;
    // SAFETY: `vt` says which union member is set; a VT_LPWSTR one holds a NUL-terminated
    // string or null, freed when `v` drops.
    Ok(unsafe {
        let v = &v.Anonymous.Anonymous;
        let s = v.Anonymous.pwszVal;
        (v.vt == VT_LPWSTR && !s.is_null()).then(|| String::from_utf16_lossy(s.as_wide()))
    })
}

/// A 32-bit unsigned property; `None` when it is empty or of another type.
fn u32_prop(props: &IPropertyStore, key: &PROPERTYKEY) -> Result<Option<u32>> {
    // SAFETY: the store is alive and `key` outlives the call.
    let v = unsafe { props.GetValue(key) }.map_err(from_hresult)?;
    // SAFETY: `vt` says which union member is set.
    Ok(unsafe {
        let v = &v.Anonymous.Anonymous;
        (v.vt == VT_UI4).then_some(v.Anonymous.ulVal)
    })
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

/// `E_NOTFOUND`, the `HRESULT` of Win32's `ERROR_NOT_FOUND`.
fn not_found() -> HRESULT {
    ERROR_NOT_FOUND.to_hresult()
}

/// Looking an endpoint up by id: an id no endpoint has, or one that is not an id, is `NotFound`.
fn lookup_error(e: windows::core::Error) -> PlatformError {
    match e.code() {
        hr if hr == not_found() || hr == E_INVALIDARG => PlatformError::NotFound,
        _ => from_hresult(e),
    }
}

/// Creating `IPolicyConfig`: a Windows build without the class or the interface is
/// `Unsupported`.
fn policy_error(e: windows::core::Error) -> PlatformError {
    match e.code() {
        REGDB_E_CLASSNOTREG | CLASS_E_CLASSNOTAVAILABLE | E_NOINTERFACE => {
            PlatformError::Unsupported
        }
        _ => from_hresult(e),
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL};
    use windows::core::Error;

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
        assert_eq!(map(not_found()), PlatformError::NotFound);
        assert_eq!(map(E_INVALIDARG), PlatformError::NotFound);
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
    }

    #[test]
    fn a_missing_policy_config_is_unsupported_and_other_failures_keep_their_code() {
        let map = |hr| policy_error(Error::from_hresult(hr));
        for hr in [
            REGDB_E_CLASSNOTREG,
            CLASS_E_CLASSNOTAVAILABLE,
            E_NOINTERFACE,
        ] {
            assert_eq!(map(hr), PlatformError::Unsupported, "{hr:?}");
        }
        assert_eq!(map(E_ACCESSDENIED), PlatformError::Denied);
        assert_eq!(map(E_FAIL), PlatformError::Os(0x8000_4005));
    }

    #[test]
    fn e_notfound_is_the_hresult_core_audio_returns() {
        assert_eq!(not_found().0 as u32, 0x8007_0490);
    }
}
