//! The worker never touches the network and never writes audio to disk: its source names no
//! networking, file or process-spawning API, but for the files that read their models, and its one FFI
//! declaration stays in rss.rs.

use std::fs;
use std::path::{Path, PathBuf};

/// Identifiers, matched whole, so `use std::{fs, net}` is caught as surely as `std::fs`.
const FORBIDDEN: &[&str] = &[
    "net",
    "TcpStream",
    "TcpListener",
    "UdpSocket",
    "ToSocketAddrs",
    "to_socket_addrs",
    "fs",
    "File",
    "OpenOptions",
    "Command",
];

/// The only file that may hold `unsafe` code or an `extern` block (docs/architecture.md, "Crates").
const FFI_FILE: &str = "rss.rs";

/// The only files that may read a file, and all they may call there is `std::fs::read`.
const READ_FILES: &[&str] = &["xlit.rs", "voice.rs"];

fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read src") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn source_has_no_networking_or_file_writing() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() >= 4, "found {files:?}");
    for file in files {
        let text = fs::read_to_string(&file).expect("read source");
        let ffi_ok = file.file_name().is_some_and(|n| n == FFI_FILE);
        let read_ok = file
            .file_name()
            .is_some_and(|n| READ_FILES.iter().any(|f| n == *f));
        if read_ok {
            assert_eq!(
                text.matches("fs::").count(),
                text.matches("std::fs::read(").count(),
                "{} calls more of `fs` than `read`",
                file.display()
            );
        }
        for word in identifiers(&text) {
            assert!(
                !FORBIDDEN.contains(&word) || (read_ok && word == "fs"),
                "{} names {word}",
                file.display()
            );
            assert!(
                ffi_ok || !["unsafe", "extern"].contains(&word),
                "{} holds `{word}`; FFI belongs in {FFI_FILE} only",
                file.display()
            );
        }
    }
}

#[test]
fn manifest_has_only_the_protocol_dependencies() {
    let manifest = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .expect("read Cargo.toml");
    let deps = manifest
        .split("\n[dependencies]\n")
        .nth(1)
        .and_then(|s| s.split("\n[").next())
        .expect("a [dependencies] table");
    let names: Vec<&str> = deps
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k.trim()))
        .collect();
    let known = [
        "serde",
        "serde_json",
        "thiserror",
        "tract-onnx",
        "tract-linalg",
    ];
    assert_eq!(names, known);
}
