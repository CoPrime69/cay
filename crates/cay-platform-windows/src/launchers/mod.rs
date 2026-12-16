//! `Launchers`: what the game and app launchers have installed, read from what they register with
//! Windows (docs/architecture.md, "Windows backend"). No game folder is opened.

mod reg;
mod steam;

use std::fs;
use std::path::{Path, PathBuf};

use cay_platform::{LauncherAccount, Launchers, PlatformError, Result, Title};
use serde_json::Value;
use windows_sys::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

/// Where programs register themselves, in the order read.
const UNINSTALL: [(HKEY, &str); 3] = [
    (
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
    (
        HKEY_CURRENT_USER,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ),
];
const GOG: &str = r"SOFTWARE\WOW6432Node\GOG.com\Games";
/// Under the folder for all users' program data.
const EPIC: &str = r"Epic\EpicGamesLauncher\Data\Manifests";

/// Launchers that name their entries by number, and the link that starts one.
const NUMBERED: [(&str, &str, &str, &str); 2] = [
    ("Steam App ", steam::NAME, "steam://rungameid/", ""),
    ("Uplay Install ", "Ubisoft Connect", "uplay://launch/", "/0"),
];

/// [`Launchers`] for Steam, Epic Games, GOG and Ubisoft Connect. Accounts are Steam's only.
#[derive(Debug, Default)]
pub struct WinLaunchers;

/// The launcher and start link of an uninstall entry. The number is checked, since it goes in a link.
fn numbered(key: &str) -> Option<(&'static str, String)> {
    NUMBERED.iter().find_map(|(prefix, launcher, link, end)| {
        let n = key.strip_prefix(prefix)?;
        let ok = !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        ok.then(|| (*launcher, format!("{link}{n}{end}")))
    })
}

fn registered() -> Vec<Title> {
    let mut out: Vec<Title> = Vec::new();
    for (hive, root) in UNINSTALL {
        for key in reg::subkeys(hive, root) {
            let Some((launcher, id)) = numbered(&key) else {
                continue;
            };
            let key = format!(r"{root}\{key}");
            let Some(name) = reg::string(hive, &key, "DisplayName") else {
                continue;
            };
            if out.iter().any(|t| t.id == id) {
                continue;
            }
            let folder = reg::string(hive, &key, "InstallLocation");
            out.push(Title {
                name,
                id,
                launcher: launcher.into(),
                folder: folder.map(PathBuf::from).unwrap_or_default(),
            });
        }
    }
    out
}

fn gog() -> impl Iterator<Item = Title> {
    let hive = HKEY_LOCAL_MACHINE;
    reg::subkeys(hive, GOG).into_iter().filter_map(move |id| {
        let get = |value| reg::string(hive, &format!(r"{GOG}\{id}"), value);
        // A game's extras are listed too, with what they extend.
        if get("dependsOn").is_some() {
            return None;
        }
        Some(Title {
            name: get("gameName")?,
            id: get("exe").filter(|e| e.to_lowercase().ends_with(".exe"))?,
            launcher: "GOG".into(),
            folder: get("path")?.into(),
        })
    })
}

/// One of Epic's manifests.
fn epic_title(text: &str) -> Option<Title> {
    let v: Value = serde_json::from_str(text).ok()?;
    let get = |k: &str| v.get(k)?.as_str().filter(|s| !s.is_empty());
    let app = get("AppName")?;
    let plain = app
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    let partial = v.get("bIsIncompleteInstall").and_then(Value::as_bool);
    if !plain || partial == Some(true) {
        return None;
    }
    Some(Title {
        name: get("DisplayName")?.trim().into(),
        id: format!("com.epicgames.launcher://apps/{app}?action=launch&silent=true"),
        launcher: "Epic Games".into(),
        folder: get("InstallLocation")?.into(),
    })
}

fn epic(folder: &Path) -> Vec<Title> {
    let Ok(files) = fs::read_dir(folder) else {
        return Vec::new();
    };
    files
        .flatten()
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|e| e == "item"))
        .filter_map(|p| epic_title(&fs::read_to_string(p).ok()?))
        .collect()
}

impl Launchers for WinLaunchers {
    fn titles(&self) -> Result<Vec<Title>> {
        let mut out = registered();
        out.extend(gog());
        if let Some(data) = std::env::var_os("ProgramData") {
            out.extend(epic(&Path::new(&data).join(EPIC)));
        }
        Ok(out)
    }

    fn start(&self, t: &Title) -> Result<()> {
        crate::shell::run(&t.id, None, None)
    }

    fn accounts(&self, launcher: &str) -> Result<Vec<LauncherAccount>> {
        if launcher == steam::NAME {
            steam::accounts()
        } else {
            Ok(Vec::new())
        }
    }

    fn use_account(&self, launcher: &str, id: &str, stop: &mut dyn FnMut() -> bool) -> Result<()> {
        if launcher == steam::NAME {
            steam::use_account(id, stop)
        } else {
            Err(PlatformError::Unsupported)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_launchers_own_numbered_entries_become_links() {
        assert_eq!(
            numbered("Steam App 123"),
            Some(("Steam", "steam://rungameid/123".into()))
        );
        assert_eq!(
            numbered("Uplay Install 45"),
            Some(("Ubisoft Connect", "uplay://launch/45/0".into()))
        );
        for other in ["Steam App ", "Steam App 1/../x", "Steam", "Git_is1"] {
            assert_eq!(numbered(other), None, "{other}");
        }
    }

    #[test]
    fn an_epic_manifest_is_read_and_a_partial_or_odd_one_is_not() {
        let item = |app: &str, partial: bool| {
            serde_json::json!({
                "AppName": app, "DisplayName": "Some Game ", "InstallLocation": "E:/Games/Some",
                "bIsIncompleteInstall": partial,
            })
            .to_string()
        };
        let t = epic_title(&item("ab12", false)).unwrap();
        assert_eq!(t.name, "Some Game");
        assert_eq!(
            t.id,
            "com.epicgames.launcher://apps/ab12?action=launch&silent=true"
        );
        assert_eq!(epic_title(&item("ab12", true)), None);
        assert_eq!(epic_title(&item("ab?x=1", false)), None);
        assert_eq!(epic_title("not json"), None);
    }

    #[test]
    fn this_pcs_titles_are_read_without_an_error() {
        for t in WinLaunchers.titles().unwrap() {
            assert!(!t.name.is_empty() && !t.id.is_empty());
        }
    }
}
