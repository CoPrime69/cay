//! `WinAudio` on the real OS. Only the ignored tests change a default, and they put every role
//! back even when they fail. Capture tests read a few hundred ms from the microphone, check the
//! count and discard it: nothing is written anywhere, and no device setting changes.

#![cfg(windows)]

use std::thread;
use std::time::{Duration, Instant};

use cay_platform::{
    AecStatus, Audio, AudioDevice, DeviceId, FRAME_SAMPLES, MicSource, MicStream, PlatformError,
    Roles,
};
use cay_platform_windows::audio::WinAudio;
use windows::Win32::Foundation::{S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, DEVICE_STATE_ACTIVE, DEVICE_STATEMASK_ALL, IMMDeviceEnumerator,
    MMDeviceEnumerator, eAll,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};

const NO_ROLES: Roles = Roles {
    console: false,
    multimedia: false,
    communications: false,
};
const ALL_ROLES: Roles = Roles {
    console: true,
    multimedia: true,
    communications: true,
};

fn devices() -> Vec<AudioDevice> {
    WinAudio::default().devices().unwrap()
}

/// Reads one role off a device's `default_for`.
type Has = fn(&Roles) -> bool;

/// The three roles, each alone, with a way to read it off a device.
fn each_role() -> [(Roles, Has); 3] {
    [
        (
            Roles {
                console: true,
                ..NO_ROLES
            },
            |r| r.console,
        ),
        (
            Roles {
                multimedia: true,
                ..NO_ROLES
            },
            |r| r.multimedia,
        ),
        (
            Roles {
                communications: true,
                ..NO_ROLES
            },
            |r| r.communications,
        ),
    ]
}

// CI runners have no audio device, so these tests hold for an empty list too.

#[test]
fn lists_active_endpoints_with_unique_ids_and_names() {
    let list = devices();
    for d in &list {
        assert!(!d.id.0.is_empty() && !d.name.is_empty(), "{d:?}");
        assert!(!(d.output && d.loopback), "a playback device is loopback");
        let same = list.iter().filter(|o| o.id == d.id).count();
        assert_eq!(same, 1, "{:?} listed {same} times", d.id);
    }
}

#[test]
fn each_role_has_exactly_one_default_per_direction() {
    let list = devices();
    for output in [true, false] {
        let flow: Vec<_> = list.iter().filter(|d| d.output == output).collect();
        if flow.is_empty() {
            continue;
        }
        for (role, has) in each_role() {
            let n = flow.iter().filter(|d| has(&d.default_for)).count();
            assert_eq!(n, 1, "output {output}, {role:?}: {n} defaults");
        }
    }
}

#[test]
fn every_listed_id_is_accepted_and_others_are_not_found() {
    let audio = WinAudio::default();
    for d in audio.devices().unwrap() {
        // No roles: the id is looked up and nothing changes.
        assert_eq!(audio.set_default(&d.id, NO_ROLES), Ok(()), "{:?}", d.id);
        // A real id with a tail after a NUL is not that endpoint.
        let tailed = DeviceId(format!("{}\0x", d.id.0));
        assert_eq!(
            audio.set_default(&tailed, NO_ROLES),
            Err(PlatformError::NotFound)
        );
    }
    for id in [
        "",
        "not an endpoint",
        "{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}",
        "{0.0.0.00000000}\0.{tail}",
    ] {
        let got = audio.set_default(&DeviceId(id.into()), ALL_ROLES);
        assert_eq!(got, Err(PlatformError::NotFound), "{id:?}");
    }
}

#[test]
fn works_on_a_thread_already_in_a_single_threaded_apartment_and_leaves_it_there() {
    thread::spawn(|| {
        // SAFETY: balanced by the CoUninitialize below on the same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .unwrap();
        devices();
        // Still single-threaded: initialising it the same way again is S_FALSE.
        // SAFETY: as above.
        let again = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        assert_eq!(again, S_FALSE);
        // SAFETY: one per successful CoInitializeEx above.
        unsafe {
            CoUninitialize();
            CoUninitialize();
        }
    })
    .join()
    .unwrap();
}

#[test]
fn leaves_a_thread_without_com_as_it_found_it() {
    thread::spawn(|| {
        let audio = WinAudio::default();
        audio.devices().unwrap();
        let unknown = DeviceId("not an endpoint".into());
        assert_eq!(
            audio.set_default(&unknown, NO_ROLES),
            Err(PlatformError::NotFound)
        );
        // No apartment is left behind: a single-threaded one can still be entered, fresh.
        // SAFETY: balanced by the CoUninitialize below on the same thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        assert_eq!(hr, S_OK);
        // SAFETY: one per successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    })
    .join()
    .unwrap();
}

/// Every endpoint Core Audio knows, read without `WinAudio`: its id and whether it is active.
fn all_endpoints() -> Vec<(DeviceId, bool)> {
    // SAFETY: balanced by the CoUninitialize below; every COM object is dropped before it.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .unwrap();
    let list = (|| -> windows::core::Result<Vec<_>> {
        // SAFETY: COM is initialised; each call gets valid constants or an index below the count.
        unsafe {
            let e: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let all = e.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL))?;
            (0..all.GetCount()?)
                .map(|i| {
                    let d = all.Item(i)?;
                    let p = d.GetId()?;
                    let id = String::from_utf16_lossy(p.as_wide());
                    CoTaskMemFree(Some(p.0 as *const _));
                    Ok((DeviceId(id), d.GetState()? == DEVICE_STATE_ACTIVE))
                })
                .collect()
        }
    })()
    .map_err(|e| e.code());
    // SAFETY: balances the CoInitializeEx above.
    unsafe { CoUninitialize() };
    list.unwrap()
}

#[test]
fn lists_every_active_endpoint_and_no_other() {
    let mut want: Vec<_> = all_endpoints()
        .into_iter()
        .filter_map(|(id, active)| active.then_some(id))
        .collect();
    let mut got: Vec<_> = devices().into_iter().map(|d| d.id).collect();
    want.sort_by(|a, b| a.0.cmp(&b.0));
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, want);
}

#[test]
fn an_endpoint_that_is_not_active_is_not_found() {
    let inactive = all_endpoints().into_iter().find(|(_, active)| !active);
    let Some((id, _)) = inactive else {
        println!("no inactive endpoint on this PC; nothing to check");
        return;
    };
    assert_eq!(
        WinAudio::default().set_default(&id, NO_ROLES),
        Err(PlatformError::NotFound)
    );
}

/// Puts each role's original default playback device back when dropped, panics included.
struct Restore(Vec<(DeviceId, Roles)>);

impl Drop for Restore {
    fn drop(&mut self) {
        let audio = WinAudio::default();
        for (id, role) in &self.0 {
            if let Err(e) = audio.set_default(id, *role) {
                eprintln!("could not restore {role:?} to {id:?}: {e}");
            }
        }
    }
}

/// Each playback role's current default device, one role per entry.
fn playback_defaults(list: &[AudioDevice]) -> Vec<(DeviceId, Roles)> {
    each_role()
        .into_iter()
        .map(|(role, has)| {
            let d = list.iter().find(|d| d.output && has(&d.default_for));
            (d.expect("a playback default").id.clone(), role)
        })
        .collect()
}

/// Sets each playback role to the device that is already its default, through `IPolicyConfig`,
/// and checks that nothing moved. Needs only one playback endpoint.
#[test]
#[ignore = "calls IPolicyConfig on the default playback device"]
fn setting_each_playback_role_to_its_current_default_succeeds_and_moves_nothing() {
    let audio = WinAudio::default();
    let before = audio.devices().unwrap();
    let original = playback_defaults(&before);
    let _restore = Restore(original.clone());
    for (id, role) in &original {
        let start = Instant::now();
        assert_eq!(audio.set_default(id, *role), Ok(()), "{role:?}");
        println!("{role:?}: {:?}", start.elapsed());
    }
    assert_eq!(audio.devices().unwrap(), before);
}

/// Switches all three playback roles to a second active endpoint and back, ten times, checking
/// each switch with `devices`. Changes the PC's default playback device while it runs.
#[test]
#[ignore = "changes the default playback device; needs two active playback endpoints"]
fn switches_the_default_playback_device_and_back_ten_times() {
    let audio = WinAudio::default();
    let list = audio.devices().unwrap();
    let playback: Vec<_> = list.iter().filter(|d| d.output).collect();
    let original = playback_defaults(&list);
    let home = original[0].0.clone();
    let Some(away) = playback.iter().find(|d| d.id != home).map(|d| d.id.clone()) else {
        panic!("only one active playback endpoint; the switch needs two");
    };
    let _restore = Restore(original);
    let on = |id: &DeviceId| {
        let d = audio.devices().unwrap();
        d.iter().any(|d| d.id == *id && d.default_for == ALL_ROLES)
    };
    let (mut passed, mut times) = (0, Vec::<Duration>::new());
    for _ in 0..10 {
        let mut ok = true;
        for id in [&away, &home] {
            let start = Instant::now();
            let set = audio.set_default(id, ALL_ROLES);
            times.push(start.elapsed());
            ok &= set.is_ok() && on(id);
        }
        passed += usize::from(ok);
    }
    times.sort();
    println!(
        "{passed}/10 switches there and back; per switch (three roles): min {:?}, median {:?}, max {:?}",
        times[0],
        times[times.len() / 2],
        times[times.len() - 1]
    );
    assert_eq!(passed, 10);
}

/// Opens a microphone, or says why this machine cannot: hosted runners have no capture device,
/// and the Windows privacy switch can refuse.
fn open_or_skip(want_aec: bool, source: MicSource) -> Option<(MicStream, AecStatus)> {
    match WinAudio::default().open_mic(want_aec, source) {
        Ok(open) => Some(open),
        Err(PlatformError::NotFound | PlatformError::Denied | PlatformError::Busy) => {
            println!("no usable capture device here; nothing to check");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

/// Reads and discards ten frames; `Frame`'s type already fixes their size.
fn read_ten_frames(mic: &MicStream) {
    let start = Instant::now();
    for _ in 0..10 {
        let frame = mic.frames.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(frame.len(), FRAME_SAMPLES);
    }
    println!("10 frames in {:?}", start.elapsed());
}

#[test]
fn captures_whole_frames_at_about_the_real_rate_and_closes_on_drop() {
    for (want_aec, source) in [
        (true, MicSource::Default),
        (true, MicSource::Communications),
        (false, MicSource::Default),
    ] {
        let start = Instant::now();
        let Some((mic, aec)) = open_or_skip(want_aec, source) else {
            return;
        };
        println!("opened in {:?}, echo cancellation {aec:?}", start.elapsed());
        read_ten_frames(&mic);
        let frames = mic.frames.clone();
        let closing = Instant::now();
        drop(mic);
        assert!(closing.elapsed() < Duration::from_millis(500));
        // Closed: the thread is gone, so what is queued drains and the channel disconnects.
        while frames.try_recv().is_ok() {}
        assert_eq!(
            frames.try_recv(),
            Err(crossbeam_channel::TryRecvError::Disconnected)
        );
    }
}

#[test]
fn opens_a_listed_capture_device_by_id() {
    let list = devices();
    let Some(mic) = list.iter().find(|d| !d.output && !d.loopback) else {
        println!("no capture device on this PC; nothing to check");
        return;
    };
    if let Some((stream, _)) = open_or_skip(true, MicSource::Device(mic.id.clone())) {
        read_ten_frames(&stream);
    }
}

#[test]
fn a_device_that_is_not_there_is_not_found() {
    let audio = WinAudio::default();
    for id in ["", "not an endpoint", "x\0y"] {
        let source = MicSource::Device(DeviceId(id.into()));
        assert_eq!(
            audio.open_mic(true, source).map(|_| ()).unwrap_err(),
            PlatformError::NotFound,
            "{id:?}"
        );
    }
}

#[test]
fn a_playback_device_is_not_a_microphone() {
    let list = devices();
    let Some(out) = list.iter().find(|d| d.output) else {
        return;
    };
    let got = WinAudio::default().open_mic(true, MicSource::Device(out.id.clone()));
    assert_eq!(got.map(|_| ()).unwrap_err(), PlatformError::NotFound);
}

#[test]
fn a_microphone_debug_prints_no_samples() {
    if let Some((mic, _)) = open_or_skip(true, MicSource::Default) {
        assert_eq!(format!("{mic:?}"), "MicStream { .. }");
    }
}

#[test]
fn device_changes_registers_and_unregisters_cleanly() {
    let audio = WinAudio::default();
    let a = audio.device_changes().unwrap();
    let b = audio.device_changes().unwrap();
    assert!(a.same_channel(&b));
    drop(audio);
    // The thread and its sink are gone, so the channel has no sender left.
    assert_eq!(
        a.try_recv(),
        Err(crossbeam_channel::TryRecvError::Disconnected)
    );
}

#[test]
fn the_ducking_opt_out_is_accepted_or_there_is_no_device() {
    match WinAudio::default().set_ducking_opt_out() {
        Ok(()) | Err(PlatformError::NotFound) => {}
        Err(e) => panic!("{e}"),
    }
}

/// Plays each cue through the speakers, once; run by hand to hear them.
#[test]
#[ignore = "makes sound"]
fn plays_every_cue() {
    use cay_platform::Cue::*;
    let audio = WinAudio::default();
    for cue in [Listen, Heard, Done, NeedsYou, Stop] {
        let start = Instant::now();
        audio.play_cue(cue);
        println!("{cue:?}: returned in {:?}", start.elapsed());
        thread::sleep(Duration::from_millis(400));
    }
}
