//! Steam's accounts: the ones it remembers, and signing in to another. Steam keeps the passwords;
//! Cay only names the account Steam starts with, as Steam's own account chooser does.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::sleep;
use std::time::{Duration, Instant};

use cay_platform::{LauncherAccount, PlatformError, Processes, Result};
use windows_sys::Win32::System::Registry::HKEY_CURRENT_USER;

use super::reg;
use crate::WinProcesses;
use crate::error::from_io;

pub(super) const NAME: &str = "Steam";
const KEY: &str = r"Software\Valve\Steam";
const ACTIVE: &str = r"Software\Valve\Steam\ActiveProcess";
/// What an account's 64-bit id is above the number Steam reports while it is signed in.
const ID_BASE: u64 = 76_561_197_960_265_728;
/// The fields that mark the account Steam starts with; which one depends on its version.
const MARKS: [&str; 2] = ["AutoLogin", "MostRecent"];
const CLOSES: Duration = Duration::from_secs(25);
const SIGNS_IN: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// One remembered account.
#[derive(Debug, PartialEq, Eq)]
struct User {
    id: String,
    login: String,
    shown: Option<String>,
    marked: bool,
    remembered: bool,
}

/// The quoted strings of one line of Steam's text format; a brace line has none.
fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while chars.any(|c| c == '"') {
        let mut s = String::new();
        loop {
            match chars.next() {
                Some('\\') => s.extend(chars.next()),
                Some('"') | None => break,
                Some(c) => s.push(c),
            }
        }
        out.push(s);
    }
    out
}

fn users(text: &str) -> Vec<User> {
    let mut out: Vec<User> = Vec::new();
    for line in text.lines() {
        match quoted(line).as_slice() {
            [id] if id.parse::<u64>().is_ok_and(|n| n > ID_BASE) => out.push(User {
                id: id.clone(),
                login: String::new(),
                shown: None,
                marked: false,
                remembered: true,
            }),
            [key, value] => {
                let Some(u) = out.last_mut() else {
                    continue;
                };
                match key.as_str() {
                    "AccountName" => u.login.clone_from(value),
                    "PersonaName" => u.shown = Some(value.clone()),
                    "RememberPassword" => u.remembered = value == "1",
                    k if MARKS.contains(&k) => u.marked |= value == "1",
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out.retain(|u| !u.login.is_empty());
    out
}

/// The same file with only `id` marked. Every other character stays as Steam wrote it.
fn marked(text: &str, id: &str) -> String {
    let mut current = String::new();
    text.split_inclusive('\n')
        .map(|line| match quoted(line).as_slice() {
            [one] => {
                current.clone_from(one);
                line.to_owned()
            }
            [key, value] if MARKS.contains(&key.as_str()) => {
                let want = if current == id { "1" } else { "0" };
                match line.rfind(&format!("\"{value}\"")) {
                    Some(at) => {
                        let end = at + value.len() + 2;
                        format!("{}\"{want}\"{}", &line[..at], &line[end..])
                    }
                    None => line.to_owned(),
                }
            }
            _ => line.to_owned(),
        })
        .collect()
}

fn users_file() -> Result<PathBuf> {
    let root = reg::string(HKEY_CURRENT_USER, KEY, "SteamPath").ok_or(PlatformError::NotFound)?;
    Ok(Path::new(&root).join(r"config\loginusers.vdf"))
}

fn read() -> Result<(PathBuf, String)> {
    let file = users_file()?;
    let text = fs::read_to_string(&file).map_err(|e| from_io(&e))?;
    Ok((file, text))
}

/// The account signed in now, as Steam reports it; `None` when Steam is closed or signing in.
fn active() -> Option<u64> {
    running()?;
    reg::dword(HKEY_CURRENT_USER, ACTIVE, "ActiveUser")
        .filter(|n| *n != 0)
        .map(|n| ID_BASE + u64::from(n))
}

/// Steam's process. The pid it leaves behind when it ends may be another program's by now.
fn running() -> Option<u32> {
    let pid = reg::dword(HKEY_CURRENT_USER, ACTIVE, "pid").filter(|p| *p != 0)?;
    let exe = crate::process_info::image_path(pid, &mut [0; 1024])?;
    exe.file_name()?
        .eq_ignore_ascii_case("steam.exe")
        .then_some(pid)
}

pub(super) fn accounts() -> Result<Vec<LauncherAccount>> {
    let text = match read() {
        Ok((_, text)) => text,
        Err(PlatformError::NotFound) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let first = reg::string(HKEY_CURRENT_USER, KEY, "AutoLoginUser");
    Ok(listed(users(&text), active(), first.as_deref()))
}

fn listed(users: Vec<User>, active: Option<u64>, first: Option<&str>) -> Vec<LauncherAccount> {
    let marked = users.iter().any(|u| u.marked);
    let current = |u: &User| match active {
        Some(id) => u.id == id.to_string(),
        None if marked => u.marked,
        None => first.is_some_and(|f| f.eq_ignore_ascii_case(&u.login)),
    };
    users
        .iter()
        .filter(|u| u.remembered)
        .map(|u| LauncherAccount {
            id: u.id.clone(),
            names: u.shown.iter().chain([&u.login]).cloned().collect(),
            current: current(u),
        })
        .collect()
}

/// Waits for `done`, at most `limit`.
fn until(
    limit: Duration,
    stop: &mut dyn FnMut() -> bool,
    mut done: impl FnMut() -> bool,
) -> Result<()> {
    let end = Instant::now() + limit;
    while !done() {
        if stop() {
            return Err(PlatformError::Cancelled);
        }
        if Instant::now() >= end {
            return Err(PlatformError::Busy);
        }
        sleep(LOOK_EVERY);
    }
    Ok(())
}

pub(super) fn use_account(id: &str, stop: &mut dyn FnMut() -> bool) -> Result<()> {
    let (file, text) = read()?;
    let all = users(&text);
    let user = all.iter().find(|u| u.id == id && u.remembered);
    let user = user.ok_or(PlatformError::NotFound)?;
    if reg::dword(HKEY_CURRENT_USER, KEY, "RunningAppID").is_some_and(|n| n != 0)
        && running().is_some()
    {
        return Err(PlatformError::Busy);
    }
    let exe = reg::string(HKEY_CURRENT_USER, KEY, "SteamExe").ok_or(PlatformError::NotFound)?;
    let steam = |args: &[&str]| {
        let started = Command::new(&exe).args(args).spawn();
        started.map(drop).map_err(|e| from_io(&e))
    };
    if let Some(pid) = running() {
        // Its own way out, which saves what it holds; it is never killed.
        steam(&["-shutdown"])?;
        let gone = WinProcesses.watch_exit(pid);
        until(CLOSES, stop, || gone.try_recv().is_ok())?;
    }
    // Steam writes this file as it closes, so it is read again.
    let (_, text) = read()?;
    let new = file.with_extension("vdf.cay");
    fs::write(&new, marked(&text, id)).map_err(|e| from_io(&e))?;
    fs::rename(&new, &file).map_err(|e| from_io(&e))?;
    reg::set_string(HKEY_CURRENT_USER, KEY, "AutoLoginUser", &user.login)?;
    reg::set_dword(HKEY_CURRENT_USER, KEY, "RememberPassword", 1)?;
    steam(&[])?;
    until(SIGNS_IN, stop, || active().is_some())?;
    if active().is_some_and(|n| n.to_string() == id) {
        Ok(())
    } else {
        Err(PlatformError::Os(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "\"users\"\n{\n\t\"76561198000000001\"\n\t{\n\t\t\"AccountName\"\t\t\"first_login\"\n\t\t\"PersonaName\"\t\t\"The \\\"First\\\"\"\n\t\t\"RememberPassword\"\t\t\"1\"\n\t\t\"AutoLogin\"\t\t\"1\"\n\t\t\"Timestamp\"\t\t\"1\"\n\t}\n\t\"76561198000000002\"\n\t{\n\t\t\"AccountName\"\t\t\"second_login\"\n\t\t\"PersonaName\"\t\t\"AutoLogin\"\n\t\t\"RememberPassword\"\t\t\"1\"\n\t\t\"AutoLogin\"\t\t\"0\"\n\t}\n\t\"76561198000000003\"\n\t{\n\t\t\"AccountName\"\t\t\"forgotten\"\n\t\t\"RememberPassword\"\t\t\"0\"\n\t}\n}\n";

    fn current(active: Option<u64>, first: Option<&str>) -> Vec<bool> {
        let all = listed(users(FILE), active, first);
        all.iter().map(|a| a.current).collect()
    }

    #[test]
    fn remembered_accounts_are_listed_by_both_names() {
        let all = listed(users(FILE), None, None);
        let names: Vec<_> = all.iter().map(|a| a.names.clone()).collect();
        assert_eq!(
            names,
            [
                ["The \"First\"", "first_login"],
                ["AutoLogin", "second_login"]
            ]
        );
    }

    #[test]
    fn the_signed_in_account_is_current_before_the_one_steam_starts_with() {
        assert_eq!(current(None, None), [true, false]);
        assert_eq!(current(Some(76561198000000002), None), [false, true]);
        let unmarked = FILE.replace("AutoLogin\"\t\t\"1", "AutoLogin\"\t\t\"0");
        let all = listed(users(&unmarked), None, Some("Second_Login"));
        assert!(all[1].current && !all[0].current);
    }

    #[test]
    fn marking_an_account_changes_nothing_else() {
        let new = marked(FILE, "76561198000000002");
        let all = users(&new);
        assert!(!all[0].marked && all[1].marked);
        assert_eq!(marked(&new, "76561198000000001"), FILE);
    }

    #[test]
    fn a_broken_file_gives_no_accounts() {
        for text in [
            "",
            "{",
            "\"users",
            "\"76561198000000001\"\n{\n\"AccountName",
        ] {
            assert!(users(text).is_empty(), "{text}");
        }
    }
}
