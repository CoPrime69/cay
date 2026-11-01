//! Chrome native-messaging host: relays between the extension's port and cay.exe's pipe. Never touches the network.

#[cfg(any(windows, test))]
mod relay;

/// Exit code when the parent is not Chrome.
#[cfg(windows)]
const NOT_CHROME: u8 = 3;
/// Exit code when Chrome sent a frame the relay refuses.
#[cfg(windows)]
const BAD_FRAME: u8 = 4;

#[cfg(any(windows, test))]
fn named(image: &std::path::Path, name: &str) -> bool {
    image
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(name))
}

/// Whether the processes that started this one, nearest first, are Chrome's. Chrome is `chrome.exe`
/// wherever and however it was installed, and it starts a host either directly or, by default,
/// through `cmd.exe`. A local process could still use that name; same-user software is outside what
/// Cay can stop.
#[cfg(any(windows, test))]
fn started_by_chrome(ancestors: &[std::path::PathBuf]) -> bool {
    match ancestors {
        [parent, ..] if named(parent, "chrome.exe") => true,
        [parent, grandparent, ..] => named(parent, "cmd.exe") && named(grandparent, "chrome.exe"),
        _ => false,
    }
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::sync::Arc;

    use cay_platform_windows::{WinIpc, process_info};

    if !started_by_chrome(&process_info::ancestors(2)) {
        return ExitCode::from(NOT_CHROME);
    }
    // `cay.exe` is installed beside this program. With no folder to name, nothing is accepted.
    let folder = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(ToOwned::to_owned))
        .unwrap_or_default();
    let ipc = Arc::new(WinIpc::default());
    match relay::run(ipc, folder, std::io::stdin().lock(), std::io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(BAD_FRAME),
    }
}

#[cfg(not(windows))]
fn main() {}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::started_by_chrome;

    fn chain(images: &[&str]) -> Vec<PathBuf> {
        images.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn chrome_starts_the_bridge_directly_or_through_cmd_and_nothing_else_does() {
        let chrome = "C:/Program Files/Google/Chrome/Application/chrome.exe";
        let cmd = "C:/Windows/System32/cmd.exe";
        for yes in [
            vec![chrome],
            vec![chrome, "C:/Windows/explorer.exe"],
            vec!["C:/x/Chrome SxS/CHROME.EXE"],
            vec![cmd, chrome],
            vec!["C:/WINDOWS/SYSTEM32/CMD.EXE", chrome],
        ] {
            assert!(started_by_chrome(&chain(&yes)), "{yes:?}");
        }
        for no in [
            vec![],
            vec![cmd],
            vec![cmd, "C:/Windows/explorer.exe"],
            vec!["C:/Windows/explorer.exe", chrome],
            vec!["C:/chrome.exe/evil.exe"],
            vec!["C:/x/chrome.exe.exe"],
            vec!["C:/x/notchrome.exe"],
            vec![""],
        ] {
            assert!(!started_by_chrome(&chain(&no)), "{no:?}");
        }
    }
}
