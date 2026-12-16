//! `Shell` on the real OS; only reads.

#![cfg(windows)]

use cay_platform::{Icon, IconOf, KnownFolder, Shell};
use cay_platform_windows::WinShell;

#[test]
fn the_desktop_is_a_folder() {
    let p = WinShell.known_folder(KnownFolder::Desktop).unwrap();
    assert!(p.is_dir(), "{p:?}");
}

#[test]
fn the_app_list_has_entries_each_with_a_name_and_a_key() {
    let apps = WinShell.installed_apps().unwrap();
    assert!(!apps.is_empty());
    assert!(apps.iter().all(|a| !a.name.is_empty() && !a.id.is_empty()));
}

#[test]
fn notification_state_answers() {
    WinShell.notification_state().unwrap();
}

#[test]
fn a_listed_app_and_a_program_have_icons_and_a_library_without_one_does_not() {
    let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let apps = WinShell.installed_apps().unwrap();
    let listed = IconOf::App(apps[0].id.clone());
    for from in [listed, IconOf::File(windows.join("explorer.exe"))] {
        let Ok(Icon::Pixels { size, bgra }) = WinShell.icon(&from, 48) else {
            panic!("no icon: {from:?}");
        };
        assert_eq!(bgra.len(), (size * size * 4) as usize);
        let (pixels, _) = bgra.as_chunks::<4>();
        assert!(pixels.iter().any(|p| p[3] > 0), "nothing drawn");
        assert!(pixels.iter().all(|p| p[..3].iter().all(|c| *c <= p[3])));
    }
    for none in ["System32\\ntdll.dll", "no such program.exe"] {
        let icon = WinShell.icon(&IconOf::File(windows.join(none)), 48);
        assert!(icon.is_err(), "{none}");
    }
}
