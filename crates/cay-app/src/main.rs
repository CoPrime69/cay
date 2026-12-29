//! cay.exe: builds the `Platform`, starts the coordinator and runs the UI thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// cay.exe ships with the static CRT. A RUSTFLAGS variable replaces the flag in
// .cargo/config.toml without a warning, so an optimised build without it stops here. To add flags,
// set CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS instead: Cargo joins it with the config's flags.
#[cfg(all(
    target_env = "msvc",
    not(debug_assertions),
    not(target_feature = "crt-static")
))]
compile_error!("cay.exe needs the static CRT; RUSTFLAGS overrode it (see the comment above)");

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::sync::Arc;

    use cay_app::args::Options;
    use cay_app::coord::models::ModelSetup;
    use cay_app::coord::{Coord, UiLink, Wiring};
    use cay_app::install::{Installed, Layout, Manifest};
    use cay_app::island::UiEvent;
    use cay_app::memory::Store;
    use cay_app::planner::Picked;
    use cay_app::prefs;
    use cay_app::skills::builtin_with;
    use cay_app::ui::UiDriver;
    use cay_core::screen::Screens;
    use cay_platform_windows::island::{UiLoop, UiOptions, already_running};
    use cay_platform_windows::{WinCrypto, WinSecrets, build_platform, local_time};
    use cay_skill_api::trail;
    use cay_skills::apps::Catalogue;

    let mut argv = std::env::args().skip(1).peekable();
    if argv.peek().is_some_and(|a| a == "doctor") {
        return doctor(argv.skip(1));
    }
    if argv.peek().is_some_and(|a| a == "mcp") {
        return mcp();
    }
    if argv.peek().is_some_and(|a| a == "timings") {
        return timings(argv.skip(1));
    }
    if argv.peek().is_some_and(|a| a == "key") {
        return key(argv.skip(1));
    }
    let argv: Vec<String> = argv.collect();
    let Some(asked) = cay_app::args::parse(argv.clone()) else {
        return ExitCode::from(2);
    };
    // A flag counts over what Settings saved, and which folder that is in may be a flag too.
    let mut saved = Options::default();
    if let Some(l) = Layout::resolve(asked.data_dir) {
        prefs::apply(&prefs::file(&l.root), &mut saved);
    }
    let Some(options) = cay_app::args::parse_over(saved, argv) else {
        return ExitCode::from(2);
    };
    // A second copy could only fail to get the hotkeys and add a second tray icon.
    let Ok(_instance) = already_running() else {
        return ExitCode::SUCCESS;
    };
    let Ok((ui, overlay, tray, waker)) = UiLoop::new(UiOptions::default()) else {
        return ExitCode::FAILURE;
    };
    let own_windows = ui.window_ids();
    let Ok(platform) = build_platform(Box::new(overlay.clone()), Box::new(tray)) else {
        return ExitCode::FAILURE;
    };
    let screens = Screens::new(Vec::new(), None);
    let apps = Arc::new(Catalogue::default());
    let (registry, rules, aliases) = builtin_with(&screens, &apps);
    let platform = Arc::new(platform);
    let planner = options.planner.map(|c| Picked::new(c, &platform));
    let (events_tx, events) = crossbeam_channel::unbounded();
    let (commands_tx, commands) = crossbeam_channel::unbounded();
    let layout = Layout::resolve(options.data_dir);
    if options.switches.debug_log
        && let Some(l) = &layout
        && trail::start(&l.root.join("debug"), local_time).is_ok()
    {
        trail::note("start", || {
            format!(
                "Cay {}, mic {:?}, planner {:?}, {:?}",
                env!("CARGO_PKG_VERSION"),
                options.mic,
                planner.as_ref().map(|p| p.choice.to_string()),
                options.switches
            )
        });
    }
    // Someone whose models are here already has nothing to set up.
    let locked = match (options.setup_done, &layout) {
        (Some(done), _) => !done,
        (None, Some(l)) => !Installed::scan(l, &Manifest::shipped()).can_route(),
        (None, None) => false,
    };
    let (memory, line) = Store::open(
        layout.as_ref().map(|l| l.root.as_path()),
        options.projects.map(|p| p.display().to_string()),
        Arc::new(WinCrypto),
        Arc::new(WinSecrets),
    );
    if let Some(line) = line {
        let _ = events_tx.send(UiEvent::Error { line: line.into() });
    }
    let coord = Coord::new(Wiring {
        platform,
        planner,
        screens,
        apps,
        registry: Arc::new(registry),
        rules,
        aliases,
        memory: Arc::new(memory),
        ui: UiLink {
            events: events_tx,
            wake: Box::new(move || waker.wake()),
        },
        commands,
        own_windows,
        hotkey: options.hotkey,
        stop: options.stop,
        mic: options.mic,
        not_games: options.not_games,
        switches: options.switches,
        locked,
        data: layout.as_ref().map(|l| l.root.clone()),
        models: layout.map(|layout| ModelSetup {
            layout,
            manifest: Manifest::shipped(),
            cfg: Default::default(),
            own_pid: std::process::id(),
            stt_exe: std::env::current_exe()
                .ok()
                .and_then(|me| Some(me.parent()?.join("cay-stt.exe")))
                .unwrap_or_default(),
            cloud: cay_app::cloud::Cloud::openai(),
        }),
    });
    let Ok(thread) = std::thread::Builder::new()
        .name("coord".into())
        .spawn(move || coord.run())
    else {
        return ExitCode::FAILURE;
    };
    ui.run(&mut UiDriver::new(Box::new(overlay), events, commands_tx));
    // The hotkeys are freed before the process ends, so none is left behind.
    let _ = thread.join();
    ExitCode::SUCCESS
}

/// `cay mcp`: a coding agent starts it and talks to it over stdin and stdout.
#[cfg(windows)]
fn mcp() -> std::process::ExitCode {
    use std::process::ExitCode;

    use cay_app::agents::mcp;
    use cay_platform_windows::WinIpc;

    let folder = cay_app::install::own_folder();
    let ipc = WinIpc::default();
    let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
    match mcp::run(input, output, |p| mcp::relay(&ipc, &folder, p)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// `cay timings`: the timing log as a table, in the console of whatever started it.
#[cfg(windows)]
fn timings(args: impl Iterator<Item = String>) -> std::process::ExitCode {
    use std::process::ExitCode;

    use cay_app::install::Layout;
    use cay_app::timings;

    cay_platform_windows::attach_parent_console();
    let options = cay_app::args::parse(args);
    let Some(layout) = options.and_then(|o| Layout::resolve(o.data_dir)) else {
        println!("usage: cay timings [--data-dir <folder>]");
        return ExitCode::from(2);
    };
    match timings::table(&timings::file(&layout.root), &mut std::io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("cay timings stopped: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `cay key save openai` and `cay key remove openai`. The key comes from a variable, since a command line
/// is kept in the shell's history and shown to other programs.
#[cfg(windows)]
fn key(args: impl Iterator<Item = String>) -> std::process::ExitCode {
    use std::process::ExitCode;

    use cay_app::keys::{self, Provider};
    use cay_platform_windows::{WinSecrets, attach_parent_console};

    attach_parent_console();
    let args: Vec<String> = args.collect();
    let provider = |name: &str| {
        let mut all = Provider::ALL.into_iter();
        all.find(|p| p.name().eq_ignore_ascii_case(name))
    };
    let (save, provider) = match &args[..] {
        [verb, name] if verb == "save" || verb == "remove" => (verb == "save", provider(name)),
        _ => (false, None),
    };
    let Some(provider) = provider else {
        println!("usage: cay key save | remove <openai | anthropic | gemini | openrouter>");
        return ExitCode::from(2);
    };
    let (name, variable) = (provider.name(), provider.variable());
    let done = if !save {
        keys::forget(&WinSecrets, provider).map(|()| format!("Cay no longer has a key for {name}."))
    } else if let Ok(key) = std::env::var(variable) {
        keys::save(&WinSecrets, provider, &key)
            .map(|()| format!("Your {name} key is saved in Windows Credential Manager."))
    } else {
        println!("Put your {name} API key in the variable {variable} first.");
        return ExitCode::FAILURE;
    };
    match done {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("cay key stopped: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `cay doctor`: runs in the console of whatever started it, and needs no second copy's permission.
#[cfg(windows)]
fn doctor(args: impl Iterator<Item = String>) -> std::process::ExitCode {
    use std::process::ExitCode;

    use cay_app::doctor;
    use cay_app::fetch::{Client, Hosts};
    use cay_app::install::{Layout, Manifest};
    use cay_platform::Gpu;
    use cay_platform_windows::{WinCrypto, WinGpu, attach_parent_console};

    attach_parent_console();
    let Some(options) = cay_app::args::parse_doctor(args) else {
        println!("usage: cay doctor [--fetch-models] [--data-dir <folder>]");
        return ExitCode::from(2);
    };
    let Some(layout) = Layout::resolve(options.data_dir) else {
        println!(
            "Cay has no data folder: LOCALAPPDATA isn't set, or --data-dir isn't a full path."
        );
        return ExitCode::FAILURE;
    };
    let adapters = WinGpu::default().adapters().unwrap_or_default();
    let client = options.fetch.then(|| Client::new(Hosts::named()));
    let done = doctor::run(
        &mut std::io::stdout(),
        &layout,
        &Manifest::shipped(),
        &adapters,
        &WinCrypto,
        client.as_ref(),
    );
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            println!("cay doctor stopped: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {}
