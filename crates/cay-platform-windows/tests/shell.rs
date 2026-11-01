//! `Shell` on the real OS; only reads.

#![cfg(windows)]

use cay_platform::{KnownFolder, Shell};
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
