//! The parent check on the real binary. A copy of this test program named `chrome.exe` stands in
//! for Chrome.

#![cfg(windows)]

use std::process::{Command, Stdio};
use std::{env, fs};

/// Starts the bridge with stdin closed, so if it runs it exits at once, and returns its exit code.
fn run_bridge() -> i32 {
    Command::new(env!("CARGO_BIN_EXE_cay-bridge"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .code()
        .unwrap()
}

#[test]
fn it_exits_when_its_parent_is_not_chrome() {
    assert_eq!(run_bridge(), 3);
}

/// Starts the bridge the way Chrome does by default: through `cmd.exe`.
fn run_bridge_through_cmd() -> i32 {
    Command::new("cmd")
        .args(["/d", "/c", env!("CARGO_BIN_EXE_cay-bridge")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .code()
        .unwrap()
}

#[test]
fn it_exits_when_cmd_was_not_started_by_chrome() {
    assert_eq!(run_bridge_through_cmd(), 3);
}

#[test]
fn it_runs_when_chrome_starts_it_directly_or_through_cmd_and_ends_when_stdin_closes() {
    let dir = env::temp_dir().join(format!("cay-bridge-test-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let chrome = dir.join("chrome.exe");
    fs::copy(env::current_exe().unwrap(), &chrome).unwrap();
    let out = Command::new(&chrome)
        .args(["--exact", "launcher", "--ignored", "--nocapture"])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("direct exit code 0"), "{text}");
    assert!(text.contains("cmd exit code 0"), "{text}");
}

/// Run only by the test above, from the copy named `chrome.exe`.
#[test]
#[ignore = "helper for the test above"]
fn launcher() {
    println!("direct exit code {}", run_bridge());
    println!("cmd exit code {}", run_bridge_through_cmd());
}
