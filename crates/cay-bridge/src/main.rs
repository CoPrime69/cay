//! Chrome native-messaging host: relays between the extension's port and cay.exe's pipe. Never touches the network.

#[cfg(any(windows, test))]
mod relay;

/// Exit code when the parent is not Chrome.
#[cfg(windows)]
const NOT_CHROME: u8 = 3;
/// Exit code when Chrome sent a frame the relay refuses.
#[cfg(windows)]
const BAD_FRAME: u8 = 4;

/// Chrome is `chrome.exe` wherever and however it was installed. A local process could still use
/// that name; same-user software is outside what Cay can stop.
#[cfg(any(windows, test))]
fn is_chrome(image: &std::path::Path) -> bool {
    image
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("chrome.exe"))
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use std::sync::Arc;

    use cay_platform_windows::{WinIpc, process_info};

    if !process_info::parent_image().is_ok_and(|p| is_chrome(&p)) {
        return ExitCode::from(NOT_CHROME);
    }
    let ipc = Arc::new(WinIpc::default());
    match relay::run(ipc, std::io::stdin().lock(), std::io::stdout()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(BAD_FRAME),
    }
}

#[cfg(not(windows))]
fn main() {}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::is_chrome;

    #[test]
    fn only_a_file_named_chrome_exe_is_chrome() {
        for yes in [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Users\x\AppData\Local\Google\Chrome SxS\Application\CHROME.EXE",
        ] {
            assert!(is_chrome(Path::new(yes)), "{yes}");
        }
        for no in [
            r"C:\Windows\System32\cmd.exe",
            r"C:\chrome.exe\evil.exe",
            r"C:\x\chrome.exe.exe",
            r"C:\x\notchrome.exe",
            "",
        ] {
            assert!(!is_chrome(Path::new(no)), "{no}");
        }
    }
}
