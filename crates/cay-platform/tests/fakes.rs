//! The fakes' contract: they record calls, return scripted values, emit injected events and fail when scripted.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use cay_platform::fakes::{self, FakeCrypto, Fakes};
use cay_platform::*;

fn setup() -> (Platform, Fakes) {
    fakes::platform()
}

const CHORD: Chord = Chord {
    mods: Mods {
        ctrl: true,
        alt: true,
        shift: false,
        win: false,
    },
    key: Key::Space,
};

fn window_element(name: &str) -> Element {
    Element {
        key: 7,
        role: "button".into(),
        name: name.into(),
        enabled: true,
        ..Element::default()
    }
}

#[test]
fn fake_platform_supports_everything() {
    let (p, _) = setup();
    let c = p.capabilities();
    assert!(c.uia && c.aec_query && c.radios_api && c.console_attach);
}

#[test]
fn a_scripted_error_fails_only_the_next_call_of_that_method() {
    let (p, f) = setup();
    f.input.log.fail_next("key", PlatformError::Busy);
    assert_eq!(
        p.input.click(&input_lock(), Point::default(), Button::Left),
        Ok(())
    );
    assert_eq!(
        p.input.key(&input_lock(), Key::Enter, Mods::default()),
        Err(PlatformError::Busy)
    );
    assert_eq!(
        p.input.key(&input_lock(), Key::Enter, Mods::default()),
        Ok(())
    );
}

#[test]
fn scripted_errors_for_one_method_queue_up_in_order() {
    let (p, f) = setup();
    f.windows
        .log
        .fail_next("bring_forward", PlatformError::Busy);
    f.windows
        .log
        .fail_next("bring_forward", PlatformError::Denied);
    assert_eq!(
        p.windows.bring_forward(WindowId(1)),
        Err(PlatformError::Busy)
    );
    assert_eq!(
        p.windows.bring_forward(WindowId(1)),
        Err(PlatformError::Denied)
    );
    assert_eq!(p.windows.bring_forward(WindowId(1)), Ok(()));
}

#[test]
fn a_failed_call_is_still_recorded() {
    let (p, f) = setup();
    f.console
        .log
        .fail_next("write_input", PlatformError::Denied);
    assert_eq!(p.console.write_input(4, "y"), Err(PlatformError::Denied));
    assert_eq!(f.console.log.calls(), ["write_input(4, \"y\")"]);
}

#[test]
fn queries_are_not_recorded_but_can_fail() {
    let (p, f) = setup();
    let _ = p.a11y.tree(WindowId(1), 2, Duration::from_millis(80));
    let _ = p.clipboard.save();
    assert!(f.a11y.log.calls().is_empty() && f.clipboard.log.calls().is_empty());
    f.a11y.log.fail_next("tree", PlatformError::Busy);
    assert_eq!(
        p.a11y.tree(WindowId(1), 2, Duration::from_millis(80)),
        Err(PlatformError::Busy)
    );
}

#[test]
fn hotkeys_register_returns_fresh_ids_and_records_unregister() {
    let (p, f) = setup();
    let other = Chord {
        key: Key::F(9),
        ..CHORD
    };
    let a = p.hotkeys.register(CHORD).unwrap();
    let b = p.hotkeys.register(other).unwrap();
    assert_ne!(a, b);
    p.hotkeys.unregister(a);
    assert_eq!(f.hotkeys.state().registered, [(b, other)]);
    assert_eq!(
        f.hotkeys.log.calls().last().unwrap(),
        &format!("unregister({a:?})")
    );
}

#[test]
fn hotkeys_a_chord_already_registered_is_busy_until_unregistered() {
    let (p, _f) = setup();
    let a = p.hotkeys.register(CHORD).unwrap();
    assert_eq!(p.hotkeys.register(CHORD), Err(PlatformError::Busy));
    p.hotkeys.unregister(a);
    assert!(p.hotkeys.register(CHORD).is_ok());
}

#[test]
fn hotkeys_emit_injected_events() {
    let (p, f) = setup();
    let rx = p.hotkeys.events();
    f.hotkeys
        .state()
        .events
        .send(HotkeyEvent::Down(HotkeyId(1)));
    assert_eq!(rx.try_recv(), Ok(HotkeyEvent::Down(HotkeyId(1))));
}

fn input_lock() -> HeldLocks {
    HeldLocks::scheduler_grant(vec![Lock::Input])
}

#[test]
fn input_records_typing_and_calls_the_batch_hook() {
    let (p, f) = setup();
    let mut batches = 0;
    p.input
        .type_text(&input_lock(), "hello", &mut || {
            batches += 1;
            Ok(())
        })
        .unwrap();
    p.input.release_all();
    assert_eq!(batches, 1);
    assert_eq!(
        f.input.log.calls(),
        ["type_text(\"hello\")", "release_all()"]
    );
}

#[test]
fn input_stops_typing_when_the_batch_hook_fails() {
    let (p, _) = setup();
    let r = p
        .input
        .type_text(&input_lock(), "hello", &mut || Err(PlatformError::Busy));
    assert_eq!(r, Err(PlatformError::Busy));
}

#[test]
fn input_a_cancel_from_the_batch_hook_stops_typing() {
    let (p, _) = setup();
    let r = p.input.type_text(&input_lock(), "hello", &mut || {
        Err(PlatformError::Cancelled)
    });
    assert_eq!(r, Err(PlatformError::Cancelled));
}

#[test]
fn input_without_the_input_lock_is_refused_and_nothing_is_recorded() {
    let (p, f) = setup();
    let other = HeldLocks::scheduler_grant(vec![Lock::Console]);
    let mut hook = || Ok(());
    assert_eq!(
        p.input.type_text(&other, "hello", &mut hook),
        Err(PlatformError::NoLock)
    );
    assert_eq!(
        p.input.key(&other, Key::Enter, Mods::default()),
        Err(PlatformError::NoLock)
    );
    assert_eq!(
        p.input.click(&other, Point::default(), Button::Left),
        Err(PlatformError::NoLock)
    );
    assert!(f.input.log.calls().is_empty());
}

#[test]
fn input_refuses_control_characters_in_text() {
    let (p, f) = setup();
    for text in ["a\nb", "a\rb", "a\tb", "a\0b"] {
        let r = p.input.type_text(&input_lock(), text, &mut || Ok(()));
        assert!(matches!(r, Err(PlatformError::Os(_))), "{text:?}");
    }
    assert!(f.input.log.calls().is_empty());
}

#[test]
fn input_returns_the_scripted_idle_time() {
    let (p, f) = setup();
    f.input.state().last_input_age = Duration::from_millis(1500);
    assert_eq!(p.input.last_input_age(), Duration::from_millis(1500));
}

#[test]
fn a11y_returns_the_scripted_tree_and_focus() {
    let (p, f) = setup();
    assert_eq!(p.a11y.focused(), Err(PlatformError::NotFound));
    f.a11y.state().focused = Some(window_element("Send"));
    f.a11y
        .state()
        .tree
        .insert(WindowId(1), vec![window_element("Send")]);
    assert_eq!(p.a11y.focused().unwrap().name, "Send");
    assert_eq!(
        p.a11y
            .tree(WindowId(1), 4, Duration::from_millis(80))
            .unwrap()
            .len(),
        1
    );
    p.a11y.invoke(&window_element("Send")).unwrap();
    p.a11y.set_value(&window_element("To"), "hi").unwrap();
    assert_eq!(f.a11y.log.calls(), ["invoke(7)", "set_value(7, \"hi\")"]);
}

#[test]
fn a11y_tree_is_per_root_window_and_cut_at_depth() {
    let (p, f) = setup();
    let deep = Element {
        depth: 3,
        ..window_element("Deep")
    };
    let shallow = Element {
        depth: 1,
        ..window_element("Shallow")
    };
    f.a11y
        .state()
        .tree
        .insert(WindowId(1), vec![shallow.clone(), deep]);
    let budget = Duration::from_millis(80);
    assert_eq!(p.a11y.tree(WindowId(1), 2, budget), Ok(vec![shallow]));
    assert_eq!(p.a11y.tree(WindowId(1), 3, budget).unwrap().len(), 2);
    assert_eq!(
        p.a11y.tree(WindowId(2), 3, budget),
        Err(PlatformError::NotFound)
    );
}

#[test]
fn a11y_integrity_is_per_window() {
    // An elevated target behind a medium foreground: a check of the wrong window must not pass.
    let (p, f) = setup();
    f.a11y
        .state()
        .integrity
        .insert(WindowId(1), Integrity::Medium);
    f.a11y
        .state()
        .integrity
        .insert(WindowId(2), Integrity::High);
    assert_eq!(p.a11y.integrity(WindowId(1)), Ok(Integrity::Medium));
    assert_eq!(p.a11y.integrity(WindowId(2)), Ok(Integrity::High));
    assert_eq!(p.a11y.integrity(WindowId(3)), Err(PlatformError::NotFound));
}

#[test]
fn windows_bring_forward_changes_the_foreground() {
    let (p, _) = setup();
    assert_eq!(p.windows.foreground(), None);
    p.windows.bring_forward(WindowId(9)).unwrap();
    assert_eq!(p.windows.foreground(), Some(WindowId(9)));
}

#[test]
fn windows_title_is_scripted_per_window() {
    let (p, f) = setup();
    f.windows
        .state()
        .titles
        .insert(WindowId(2), "Notepad".into());
    assert_eq!(p.windows.title(WindowId(2)).unwrap(), "Notepad");
    assert_eq!(p.windows.title(WindowId(3)), Err(PlatformError::NotFound));
}

#[test]
fn windows_emit_injected_events() {
    let (p, f) = setup();
    let rx = p.windows.events();
    f.windows
        .state()
        .events
        .send(WindowEvent::Fullscreen(WindowId(2)));
    assert_eq!(rx.try_recv(), Ok(WindowEvent::Fullscreen(WindowId(2))));
}

#[test]
fn overlay_captures_the_shown_scene_until_hidden() {
    let (p, f) = setup();
    let scene = Scene {
        version: 1,
        view: View::Thinking {
            transcript: "mirror".into(),
        },
        ..Scene::default()
    };
    p.overlay.show(Anchor::Primary, scene.clone()).unwrap();
    assert_eq!(f.overlay.state().shown, Some((Anchor::Primary, scene)));
    p.overlay.hide();
    assert_eq!(f.overlay.state().shown, None);
}

#[test]
fn overlay_keeps_the_last_badges() {
    let (p, f) = setup();
    let badge = Badge {
        label: "a".into(),
        rect: Rect::default(),
    };
    p.overlay.badges(std::slice::from_ref(&badge)).unwrap();
    assert_eq!(f.overlay.state().badges, [badge]);
}

#[test]
fn audio_mic_yields_injected_frames_with_the_scripted_aec() {
    let (p, f) = setup();
    f.audio.state().aec = AecStatus::Off;
    let (mic, aec) = p.audio.open_mic(true, MicSource::Default).unwrap();
    assert_eq!(aec, AecStatus::Off);
    f.audio.state().mic.send([3; FRAME_SAMPLES]);
    assert_eq!(mic.frames.try_recv().unwrap()[0], 3);
    assert_eq!(f.audio.log.calls(), ["open_mic(true, Default)"]);
}

#[test]
fn audio_dropping_the_stream_closes_the_mic() {
    let (p, f) = setup();
    let (mic, _) = p.audio.open_mic(true, MicSource::Default).unwrap();
    assert_eq!(f.audio.open_mics(), 1);
    drop(mic);
    assert_eq!(f.audio.open_mics(), 0);
}

#[test]
fn audio_a_failed_open_mic_opens_nothing() {
    let (p, f) = setup();
    f.audio.log.fail_next("open_mic", PlatformError::Busy);
    assert!(p.audio.open_mic(true, MicSource::Default).is_err());
    assert_eq!(f.audio.open_mics(), 0);
}

#[test]
fn audio_open_mics_share_one_frame_queue() {
    let (p, f) = setup();
    let (a, _) = p.audio.open_mic(true, MicSource::Default).unwrap();
    let (b, _) = p.audio.open_mic(true, MicSource::Default).unwrap();
    f.audio.state().mic.send([1; FRAME_SAMPLES]);
    let got = [a.frames.try_recv().is_ok(), b.frames.try_recv().is_ok()];
    assert_eq!(got.iter().filter(|&&r| r).count(), 1);
}

#[test]
fn audio_lists_scripted_devices_and_records_cues() {
    let (p, f) = setup();
    let dev = AudioDevice {
        id: DeviceId("d1".into()),
        name: "Speakers".into(),
        output: true,
        default_for: ALL,
        loopback: false,
    };
    f.audio.state().devices = vec![dev.clone()];
    assert_eq!(p.audio.devices().unwrap(), [dev]);
    p.audio.play_cue(Cue::Done);
    assert_eq!(f.audio.log.calls().last().unwrap(), "play_cue(Done)");
}

fn device(id: &str, output: bool, default_for: Roles) -> AudioDevice {
    AudioDevice {
        id: DeviceId(id.into()),
        name: id.into(),
        output,
        default_for,
        loopback: false,
    }
}

const NONE: Roles = Roles {
    console: false,
    multimedia: false,
    communications: false,
};

const CONSOLE: Roles = Roles {
    console: true,
    ..NONE
};

const ALL: Roles = Roles {
    console: true,
    multimedia: true,
    communications: true,
};

#[test]
fn audio_set_default_moves_every_role_among_devices_of_that_direction() {
    let (p, f) = setup();
    f.audio.state().devices = vec![
        device("speakers", true, ALL),
        device("headphones", true, NONE),
        device("mic", false, ALL),
    ];
    p.audio
        .set_default(&DeviceId("headphones".into()), ALL)
        .unwrap();
    assert_eq!(
        p.audio.devices().unwrap(),
        [
            device("speakers", true, NONE),
            device("headphones", true, ALL),
            device("mic", false, ALL),
        ]
    );
}

#[test]
fn audio_set_default_moves_only_the_roles_given() {
    // A switch that misses a role must not pass a verify of all three.
    let (p, f) = setup();
    f.audio.state().devices = vec![
        device("speakers", true, ALL),
        device("headphones", true, NONE),
    ];
    let headphones = DeviceId("headphones".into());
    p.audio.set_default(&headphones, NONE).unwrap();
    assert_eq!(
        p.audio.devices().unwrap(),
        [
            device("speakers", true, ALL),
            device("headphones", true, NONE)
        ]
    );
    p.audio.set_default(&headphones, CONSOLE).unwrap();
    let speakers_keep = Roles {
        console: false,
        ..ALL
    };
    assert_eq!(
        p.audio.devices().unwrap(),
        [
            device("speakers", true, speakers_keep),
            device("headphones", true, CONSOLE),
        ]
    );
}

#[test]
fn audio_set_default_of_a_missing_device_is_not_found() {
    let (p, f) = setup();
    f.audio.state().devices = vec![device("speakers", true, ALL)];
    assert_eq!(
        p.audio.set_default(&DeviceId("headphones".into()), ALL),
        Err(PlatformError::NotFound)
    );
    assert_eq!(p.audio.devices().unwrap(), [device("speakers", true, ALL)]);
}

#[test]
fn a_scripted_error_leaves_the_fake_state_unchanged() {
    let (p, f) = setup();
    f.files.log.fail_next("recycle", PlatformError::Denied);
    let paths = [PathBuf::from("C:/tmp/a.txt")];
    assert_eq!(
        p.files.recycle(&paths, &mut || false),
        Err(PlatformError::Denied.into())
    );
    assert!(f.files.state().bin.is_empty());
}

#[test]
fn a_recycle_that_cannot_put_back_names_what_stayed_in_the_bin() {
    let (p, f) = setup();
    f.files.state().strand_next = Some((1, PlatformError::NotFound));
    let paths = [PathBuf::from("C:/tmp/a.txt"), PathBuf::from("C:/tmp/b.txt")];
    let e = p.files.recycle(&paths, &mut || false).unwrap_err();
    assert_eq!(e.cause, PlatformError::NotFound);
    assert_eq!(e.left_in_bin.items.len(), 1);
    assert_eq!(e.left_in_bin.items[0].0, paths[0]);
    assert_eq!(f.files.state().bin, paths[..1]);
    // The report is a receipt: restoring it empties the Bin, and the script was used up.
    p.files.restore(&e.left_in_bin).unwrap();
    assert!(f.files.state().bin.is_empty());
    assert!(p.files.recycle(&paths, &mut || false).is_ok());
}

#[test]
fn display_set_mode_is_read_back_and_set_topology_restores() {
    let (p, f) = setup();
    let before = p.display.topology().unwrap();
    p.display.set_mode(DisplayMode::Extend).unwrap();
    assert_eq!(p.display.mode(), Ok(DisplayMode::Extend));
    assert_ne!(p.display.topology().unwrap(), before);
    p.display.set_topology(before).unwrap();
    assert_eq!(p.display.mode(), Ok(DisplayMode::Internal));
    assert_eq!(
        f.display.log.calls(),
        ["set_mode(Extend)", "set_topology(Topology([2]))"]
    );
}

#[test]
fn display_refuses_a_topology_it_did_not_return() {
    let (p, f) = setup();
    f.display.state().mode = DisplayMode::Clone;
    for bytes in [vec![], vec![4], vec![1, 2]] {
        assert_eq!(
            p.display.set_topology(Topology(bytes)),
            Err(PlatformError::Os(87))
        );
    }
    assert_eq!(p.display.mode(), Ok(DisplayMode::Clone));
}

#[test]
fn gpu_answers_per_adapter() {
    // The baseline laptop has an integrated and a discrete GPU; asking the wrong one must not pass.
    let (p, f) = setup();
    let igpu = Adapter {
        luid: 1,
        name: "iGPU".into(),
        vram: 0,
        discrete: false,
    };
    let dgpu = Adapter {
        luid: 2,
        name: "GPU".into(),
        vram: 6 << 30,
        discrete: true,
    };
    let other = Adapter {
        luid: 3,
        ..dgpu.clone()
    };
    f.gpu.state().adapters = vec![igpu.clone(), dgpu.clone()];
    f.gpu.state().budgets.insert(
        2,
        VramInfo {
            budget: 5 << 30,
            usage: 1 << 30,
        },
    );
    f.gpu.state().budgets.insert(
        1,
        VramInfo {
            budget: 1 << 30,
            usage: 0,
        },
    );
    f.gpu.state().devices.insert(2, GpuDevice("CUDA0".into()));
    f.gpu.state().process_3d.insert(42, 0.9);
    assert_eq!(p.gpu.adapters().unwrap(), [igpu.clone(), dgpu.clone()]);
    assert_eq!(p.gpu.budget(&dgpu).unwrap().budget, 5 << 30);
    assert_eq!(p.gpu.budget(&igpu).unwrap().budget, 1 << 30);
    assert_eq!(p.gpu.budget(&other), Err(PlatformError::NotFound));
    assert_eq!(
        p.gpu.match_device(&dgpu, "CUDA0: GPU"),
        Some(GpuDevice("CUDA0".into()))
    );
    assert_eq!(p.gpu.match_device(&igpu, "CUDA0: GPU"), None);
    assert_eq!(p.gpu.process_3d_use(42), Ok(0.9));
    assert_eq!(p.gpu.process_3d_use(43), Ok(0.0));
}

#[test]
fn gpu_match_device_needs_the_device_in_the_list() {
    // A child whose backend lists no such device must not match, whatever the adapter.
    let (p, f) = setup();
    let dgpu = Adapter {
        luid: 2,
        name: "GPU".into(),
        vram: 6 << 30,
        discrete: true,
    };
    f.gpu.state().devices.insert(2, GpuDevice("CUDA0".into()));
    assert_eq!(
        p.gpu.match_device(&dgpu, "  CUDA0: GPU (6144 MiB)"),
        Some(GpuDevice("CUDA0".into()))
    );
    assert_eq!(p.gpu.match_device(&dgpu, ""), None);
    assert_eq!(p.gpu.match_device(&dgpu, "  CUDA01: GPU"), None);
    assert_eq!(p.gpu.match_device(&dgpu, "  Vulkan0: GPU"), None);
}

#[test]
fn processes_launch_records_the_spec_and_gives_fresh_pids() {
    let (p, f) = setup();
    let spec = LaunchSpec {
        exe: "llama-server.exe".into(),
        ..LaunchSpec::default()
    };
    let a = p.processes.launch(&spec).unwrap();
    let b = p.processes.launch(&spec).unwrap();
    assert_ne!(a.pid, b.pid);
    assert!(
        f.processes.log.calls()[0].starts_with("launch(LaunchSpec { exe: \"llama-server.exe\"")
    );
}

#[test]
fn processes_launch_logs_env_names_but_never_their_values() {
    let (p, f) = setup();
    let spec = LaunchSpec {
        exe: "llama-server.exe".into(),
        env: vec![("LLAMA_API_KEY".into(), "k-123-secret".into())],
        ..LaunchSpec::default()
    };
    for shown in [format!("{spec:?}"), {
        drop(p.processes.launch(&spec).unwrap());
        f.processes.log.calls()[0].clone()
    }] {
        assert!(shown.contains("LLAMA_API_KEY"), "{shown}");
        assert!(!shown.contains("k-123-secret"), "{shown}");
    }
}

#[test]
fn processes_an_unbound_child_outlives_its_handle() {
    let (p, f) = setup();
    let child = p
        .processes
        .launch(&LaunchSpec {
            unbound: true,
            ..LaunchSpec::default()
        })
        .unwrap();
    let exit = p.processes.watch_exit(child.pid);
    drop(child);
    assert!(f.processes.state().killed.is_empty());
    assert!(exit.try_recv().is_err());
}

#[test]
fn processes_dropping_a_child_kills_it_and_fires_its_exit() {
    let (p, f) = setup();
    let child = p.processes.launch(&LaunchSpec::default()).unwrap();
    let pid = child.pid;
    let exit = p.processes.watch_exit(pid);
    assert!(exit.try_recv().is_err());
    drop(child);
    assert_eq!(f.processes.state().killed, [pid]);
    assert_eq!(exit.try_recv(), Ok(()));
}

#[test]
fn processes_dropping_a_child_that_already_exited_records_no_kill() {
    // A crashed child's handle is dropped afterwards; that is cleanup, not a kill.
    let (p, f) = setup();
    let child = p.processes.launch(&LaunchSpec::default()).unwrap();
    f.processes.exit(child.pid);
    drop(child);
    assert!(f.processes.state().killed.is_empty());
}

#[test]
fn processes_a_reused_pid_is_a_new_process() {
    // The OS reuses pids: a child launched with a pid that exited before still gets killed.
    let (p, f) = setup();
    f.processes.exit(1);
    let child = p.processes.launch(&LaunchSpec::default()).unwrap();
    assert_eq!(child.pid, 1);
    assert!(p.processes.watch_exit(1).try_recv().is_err());
    drop(child);
    assert_eq!(f.processes.state().killed, [1]);
}

#[test]
fn processes_exit_fires_watchers_of_that_pid_only() {
    let (p, f) = setup();
    let watched = p.processes.watch_exit(10);
    let other = p.processes.watch_exit(11);
    f.processes.exit(10);
    assert_eq!(watched.try_recv(), Ok(()));
    assert!(other.try_recv().is_err());
}

#[test]
fn processes_watching_a_process_that_already_exited_fires_at_once() {
    let (p, f) = setup();
    let child = p.processes.launch(&LaunchSpec::default()).unwrap();
    let pid = child.pid;
    drop(child);
    assert_eq!(p.processes.watch_exit(pid).try_recv(), Ok(()));
    f.processes.exit(42);
    assert_eq!(p.processes.watch_exit(42).try_recv(), Ok(()));
}

#[test]
fn processes_return_scripted_lists_and_memory() {
    let (p, f) = setup();
    let info = ProcInfo {
        pid: 5,
        exe: "game.exe".into(),
    };
    f.processes.state().procs = vec![info.clone()];
    f.processes.state().memory.insert(
        5,
        MemInfo {
            private_commit: 100,
            working_set: 50,
            gpu_dedicated: 30,
            gpu_shared: 10,
        },
    );
    assert_eq!(p.processes.enumerate().unwrap(), [info]);
    let mem = p.processes.memory(5).unwrap();
    assert_eq!(
        (mem.private_commit, mem.gpu_dedicated, mem.gpu_shared),
        (100, 30, 10)
    );
    assert_eq!(p.processes.memory(6), Err(PlatformError::NotFound));
}

#[test]
fn memory_records_trims() {
    let (p, f) = setup();
    p.memory.trim(5).unwrap();
    p.memory.set_priority(5, MemPriority::Low).unwrap();
    assert_eq!(f.memory.log.calls(), ["trim(5)", "set_priority(5, Low)"]);
}

#[test]
fn files_recycle_then_restore_round_trips_the_bin() {
    let (p, f) = setup();
    let paths = [PathBuf::from("C:/tmp/a.txt")];
    let receipt = p.files.recycle(&paths, &mut || false).unwrap();
    assert_eq!(receipt.items[0].0, paths[0]);
    assert_eq!(f.files.state().bin, paths);
    p.files.restore(&receipt).unwrap();
    assert!(f.files.state().bin.is_empty());
}

#[test]
fn files_a_stop_starts_no_further_item() {
    let (p, f) = setup();
    let paths = [PathBuf::from("C:/tmp/a.txt"), PathBuf::from("C:/tmp/b.txt")];
    let mut asked = 0;
    let receipt = p
        .files
        .recycle(&paths, &mut || {
            asked += 1;
            asked > 1
        })
        .unwrap();
    assert_eq!(receipt.items.len(), 1);
    assert_eq!(receipt.items[0].0, paths[0]);
    assert_eq!(f.files.state().bin, paths[..1]);
}

#[test]
fn files_quota_is_per_volume() {
    // Files on D: must not pass a quota check made against C:.
    let (p, f) = setup();
    f.files.state().quotas.insert(PathBuf::from("C:/"), 1 << 30);
    assert_eq!(p.files.bin_quota(Path::new("C:/")), Ok(1 << 30));
    assert_eq!(
        p.files.bin_quota(Path::new("D:/")),
        Err(PlatformError::NotFound)
    );
}

#[test]
fn clipboard_save_and_restore_round_trips() {
    let (p, f) = setup();
    f.clipboard.state().text = Some("mine".into());
    f.clipboard.state().image = Some(vec![1, 2]);
    let saved = p.clipboard.save().unwrap();
    p.clipboard.set_text("cay", true).unwrap();
    assert_eq!(f.clipboard.state().text.as_deref(), Some("cay"));
    assert_eq!(f.clipboard.state().image, None);
    p.clipboard.restore(saved).unwrap();
    assert_eq!(f.clipboard.state().text.as_deref(), Some("mine"));
    assert_eq!(f.clipboard.state().image, Some(vec![1, 2]));
}

#[test]
fn tray_records_calls() {
    let (p, f) = setup();
    p.tray.set_icon(TrayIcon::Dot);
    p.tray.set_progress(None);
    assert_eq!(f.tray.log.calls(), ["set_icon(Dot)", "set_progress(None)"]);
}

#[test]
fn power_returns_scripted_ac_and_emits_events() {
    let (p, f) = setup();
    f.power.state().on_ac = false;
    assert!(!p.power.on_ac());
    let rx = p.power.events();
    f.power.state().events.send(PowerEvent::Resume);
    assert_eq!(rx.try_recv(), Ok(PowerEvent::Resume));
}

#[test]
fn radios_set_wifi_is_read_back() {
    let (p, _) = setup();
    p.radios.set_wifi(false).unwrap();
    assert_eq!(p.radios.wifi_state(), Ok(RadioState::Off));
    p.radios.set_wifi(true).unwrap();
    assert_eq!(p.radios.wifi_state(), Ok(RadioState::On));
}

#[test]
fn radios_a_disabled_radio_cannot_be_switched() {
    // Off by a hardware switch or policy: a skill's verify must see it still disabled.
    let (p, f) = setup();
    f.radios.state().wifi = RadioState::Disabled;
    assert_eq!(p.radios.set_wifi(true), Err(PlatformError::Denied));
    assert_eq!(p.radios.wifi_state(), Ok(RadioState::Disabled));
}

#[test]
fn radios_set_bluetooth_is_read_back_apart_from_wifi() {
    let (p, f) = setup();
    p.radios.set_bluetooth(false).unwrap();
    assert_eq!(p.radios.bluetooth_state(), Ok(RadioState::Off));
    assert_eq!(p.radios.wifi_state(), Ok(RadioState::On));
    p.radios.set_bluetooth(true).unwrap();
    assert_eq!(p.radios.bluetooth_state(), Ok(RadioState::On));
    assert_eq!(
        f.radios.log.calls(),
        ["set_bluetooth(false)", "set_bluetooth(true)"]
    );
}

#[test]
fn radios_a_disabled_bluetooth_radio_cannot_be_switched() {
    let (p, f) = setup();
    f.radios.state().bluetooth = RadioState::Disabled;
    assert_eq!(p.radios.set_bluetooth(true), Err(PlatformError::Denied));
    assert_eq!(p.radios.bluetooth_state(), Ok(RadioState::Disabled));
    // Wi-Fi is its own radio.
    assert_eq!(p.radios.set_wifi(false), Ok(()));
}

#[test]
fn settings_record_calls() {
    let (p, f) = setup();
    p.settings.autostart(true).unwrap();
    assert_eq!(f.settings.log.calls(), ["autostart(true)"]);
}

#[test]
fn secrets_put_get_delete() {
    let (p, f) = setup();
    let s = Secret(b"token".to_vec());
    p.secrets.put("github", &s).unwrap();
    assert_eq!(p.secrets.get("github"), Ok(Some(s)));
    p.secrets.delete("github").unwrap();
    assert_eq!(p.secrets.get("github"), Ok(None));
    assert!(f.secrets.log.calls().iter().all(|c| !c.contains("token")));
}

#[test]
fn secrets_delete_of_a_missing_name_is_not_found() {
    let (p, _) = setup();
    assert_eq!(p.secrets.delete("nobody"), Err(PlatformError::NotFound));
}

#[test]
fn crypto_protect_marks_and_unprotect_reverses() {
    let (p, _) = setup();
    let sealed = p.crypto.protect(b"fact").unwrap();
    assert_ne!(sealed, b"fact");
    assert_eq!(p.crypto.unprotect(&sealed).unwrap(), b"fact");
    assert_eq!(p.crypto.unprotect(b"fact"), Err(PlatformError::Denied));
}

#[test]
fn crypto_hash_is_deterministic_and_input_sensitive() {
    let (p, _) = setup();
    let h = |b: &[u8]| p.crypto.sha256(&mut &b[..]).unwrap();
    assert_eq!(h(b"abc"), h(b"abc"));
    assert_ne!(h(b"abc"), h(b"abd"));
}

#[test]
fn crypto_hash_maps_a_read_error_to_its_os_code() {
    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from_raw_os_error(5))
        }
    }
    let (p, _) = setup();
    assert_eq!(p.crypto.sha256(&mut Failing), Err(PlatformError::Os(5)));
}

#[test]
fn crypto_accepts_only_scripted_signatures() {
    let (p, f) = setup();
    f.crypto
        .state()
        .good_sigs
        .push((b"m".to_vec(), b"sig".to_vec(), b"k".to_vec()));
    assert_eq!(p.crypto.verify_p256(b"m", b"sig", b"k"), Ok(true));
    assert_eq!(p.crypto.verify_p256(b"m", b"bad", b"k"), Ok(false));
}

#[test]
fn crypto_a_good_signature_fails_on_another_message_or_key() {
    let (p, f) = setup();
    f.crypto
        .state()
        .good_sigs
        .push((b"m".to_vec(), b"sig".to_vec(), b"k".to_vec()));
    assert_eq!(p.crypto.verify_p256(b"tampered", b"sig", b"k"), Ok(false));
    assert_eq!(p.crypto.verify_p256(b"m", b"sig", b"other"), Ok(false));
}

#[test]
fn crypto_random_and_uuids_differ_each_call() {
    let (p, _) = setup();
    let (mut a, mut b) = ([0u8; 16], [0u8; 16]);
    p.crypto.random(&mut a);
    p.crypto.random(&mut b);
    assert_ne!(a, b);
    let u = p.crypto.uuid_v4();
    assert_eq!(u.len(), 36);
    assert_eq!(&u[14..15], "4");
    assert_ne!(u, p.crypto.uuid_v4());
}

#[test]
fn ipc_connect_reaches_the_listener_both_ways() {
    let (p, f) = setup();
    f.ipc.state().client_image = PathBuf::from("cay-bridge.exe");
    let listener = p.ipc.listen("cay", Acl::CurrentUser).unwrap();
    let mut client = p.ipc.connect("cay").unwrap();
    let mut server = listener.incoming.try_recv().unwrap();
    client.writer.write_all(b"hello").unwrap();
    let mut buf = [0u8; 5];
    server.reader.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"hello");
    server.writer.write_all(b"ok").unwrap();
    let mut buf = [0u8; 2];
    client.reader.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ok");
    assert_eq!(
        p.ipc.client_image(&server).unwrap(),
        PathBuf::from("cay-bridge.exe")
    );
}

#[test]
fn ipc_read_ends_when_the_other_side_drops() {
    let (p, _) = setup();
    let listener = p.ipc.listen("cay", Acl::CurrentUser).unwrap();
    let client = p.ipc.connect("cay").unwrap();
    let mut server = listener.incoming.try_recv().unwrap();
    drop(client);
    let mut buf = Vec::new();
    assert_eq!(server.reader.read_to_end(&mut buf).unwrap(), 0);
}

#[test]
fn ipc_a_name_already_listened_on_is_busy_until_its_listener_drops() {
    let (p, _) = setup();
    let first = p.ipc.listen("cay", Acl::CurrentUser).unwrap();
    assert_eq!(
        p.ipc.listen("cay", Acl::CurrentUser).unwrap_err(),
        PlatformError::Busy
    );
    drop(first);
    assert!(p.ipc.listen("cay", Acl::CurrentUser).is_ok());
}

#[test]
fn ipc_connect_after_the_listener_drops_is_not_found() {
    let (p, _) = setup();
    drop(p.ipc.listen("cay", Acl::CurrentUser).unwrap());
    assert_eq!(p.ipc.connect("cay").unwrap_err(), PlatformError::NotFound);
}

#[test]
fn ipc_connect_without_a_listener_is_not_found() {
    let (p, _) = setup();
    assert_eq!(
        p.ipc.connect("nobody").unwrap_err(),
        PlatformError::NotFound
    );
}

#[test]
fn shell_returns_scripted_folders_and_states() {
    let (p, f) = setup();
    f.shell
        .state()
        .folders
        .insert(KnownFolder::Downloads, PathBuf::from("D:/dl"));
    f.shell.state().notif = NotifState::FullscreenD3d;
    assert_eq!(
        p.shell.known_folder(KnownFolder::Downloads),
        Ok(PathBuf::from("D:/dl"))
    );
    assert_eq!(
        p.shell.known_folder(KnownFolder::Desktop),
        Err(PlatformError::NotFound)
    );
    assert_eq!(p.shell.notification_state(), Ok(NotifState::FullscreenD3d));
    assert_eq!(p.shell.integrity_of_foreground(), Ok(Integrity::Medium));
}

#[test]
fn crash_records_install() {
    let (p, f) = setup();
    let history: CrashHistory = Box::new(|w| w.write_all(b"rows"));
    assert_eq!(
        p.crash
            .install(Path::new("dumps"), 5, RelaunchPolicy::Guarded, history),
        Ok(())
    );
    assert_eq!(f.crash.log.calls(), ["install(\"dumps\", 5, Guarded)"]);
}

#[test]
fn crash_install_fails_when_scripted() {
    let (p, f) = setup();
    f.crash.log.fail_next("install", PlatformError::Busy);
    let history: CrashHistory = Box::new(|_| Ok(()));
    assert_eq!(
        p.crash
            .install(Path::new("dumps"), 5, RelaunchPolicy::Never, history),
        Err(PlatformError::Busy)
    );
}

#[test]
fn session_emits_injected_events() {
    let (p, f) = setup();
    let rx = p.session.events();
    f.session
        .state()
        .events
        .send(SessionEvent::RemoteDesktop(true));
    assert_eq!(rx.try_recv(), Ok(SessionEvent::RemoteDesktop(true)));
}

#[test]
fn audio_device_changes_arrive_on_their_channel() {
    let (p, f) = setup();
    let changes = p.audio.device_changes().unwrap();
    assert!(changes.try_recv().is_err());
    f.audio.state().changes.send(());
    assert!(changes.try_recv().is_ok());
}

#[test]
fn ipc_dropping_the_writer_ends_a_read_on_the_same_connection() {
    let (p, _) = setup();
    let _listener = p.ipc.listen("cay", Acl::CurrentUser).unwrap();
    let Conn {
        mut reader, writer, ..
    } = p.ipc.connect("cay").unwrap();
    drop(writer);
    let mut buf = Vec::new();
    assert_eq!(reader.read_to_end(&mut buf).unwrap(), 0);
}

#[test]
fn a_key_no_virtual_key_names_is_refused_like_the_real_backend() {
    let (p, _f) = cay_platform::fakes::platform();
    for k in [Key::Char('!'), Key::F(0), Key::F(25)] {
        assert_eq!(
            p.input.key(&input_lock(), k, Mods::default()),
            Err(PlatformError::Os(87))
        );
    }
}

#[test]
fn fake_seal_fails_closed_like_the_real_one() {
    let c = FakeCrypto::default();
    let key = DataKey::generate(&c);
    let sealed = c.seal(&key, b"row 1", b"a recognisable value").unwrap();
    assert_eq!(sealed.len(), 1 + 12 + 20 + 16);
    assert!(!sealed.windows(12).any(|w| w == b"recognisable"));
    assert_eq!(
        c.open(&key, b"row 1", &sealed).unwrap(),
        b"a recognisable value"
    );
    assert_ne!(
        c.seal(&key, b"row 1", b"a recognisable value").unwrap(),
        sealed
    );

    assert_eq!(c.open(&key, b"row 2", &sealed), Err(PlatformError::Denied));
    let other = DataKey::generate(&c);
    assert_eq!(
        c.open(&other, b"row 1", &sealed),
        Err(PlatformError::Denied)
    );
    for i in 0..sealed.len() {
        let mut bad = sealed.clone();
        bad[i] ^= 1;
        assert_eq!(
            c.open(&key, b"row 1", &bad),
            Err(PlatformError::Denied),
            "byte {i}"
        );
    }
    for n in 0..sealed.len() {
        assert_eq!(
            c.open(&key, b"row 1", &sealed[..n]),
            Err(PlatformError::Denied),
            "{n} bytes"
        );
    }
    assert_eq!(c.seal(&key, b"", b"").map(|s| s.len()), Ok(29));
}

#[test]
fn fake_seal_can_be_scripted_to_fail() {
    let c = FakeCrypto::default();
    let key = DataKey::generate(&c);
    let sealed = c.seal(&key, b"a", b"v").unwrap();
    c.log.fail_next("seal", PlatformError::Os(5));
    c.log.fail_next("open", PlatformError::Os(6));
    assert_eq!(c.seal(&key, b"a", b"v"), Err(PlatformError::Os(5)));
    assert_eq!(c.open(&key, b"a", &sealed), Err(PlatformError::Os(6)));
}

#[test]
fn fake_uuid_v7_is_well_formed_and_rising() {
    let c = FakeCrypto::default();
    let (a, b) = (c.uuid_v7(), c.uuid_v7());
    for u in [a, b] {
        assert_eq!(u[6] >> 4, 7);
        assert_eq!(u[8] >> 6, 2);
    }
    assert!(a[..6] < b[..6]);
}

#[test]
fn a_wrapped_key_round_trips_and_a_bad_length_is_denied() {
    let c = FakeCrypto::default();
    let key = DataKey::generate(&c);
    let sealed = c.seal(&key, b"a", b"v").unwrap();
    let back = DataKey::from_wrapped(&c, &key.wrap(&c).unwrap()).unwrap();
    assert_eq!(c.open(&back, b"a", &sealed).unwrap(), b"v");
    let short = Secret(c.protect(&[1; 31]).unwrap());
    assert_eq!(
        DataKey::from_wrapped(&c, &short).unwrap_err(),
        PlatformError::Denied
    );
    let long = Secret(c.protect(&[1; 33]).unwrap());
    assert_eq!(
        DataKey::from_wrapped(&c, &long).unwrap_err(),
        PlatformError::Denied
    );
    assert_eq!(format!("{key:?}"), "DataKey(..)");
}
