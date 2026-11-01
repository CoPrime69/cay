//! Only the scheduler builds a `HeldLocks` (docs/architecture.md, "Skill API"). Rust cannot keep the
//! hidden constructor to one crate, so this test reads every Rust file in the workspace and fails on
//! a caller outside the scheduler, and on a crate that could reach the scheduler to mint a grant.

use std::fs;
use std::path::{Path, PathBuf};

const CONSTRUCTOR: &str = "scheduler_grant";

/// Files that may name the constructor: its definition, the tests of what checks the proof, this
/// crate's own tests, and the scheduler.
const ALLOWED_FILES: &[&str] = &[
    "crates/cay-platform/src/lock.rs",
    "crates/cay-platform/tests/fakes.rs",
    "crates/cay-platform-windows/src/input/tests.rs",
    "crates/cay-platform-windows/tests/input.rs",
    "crates/cay-skill-api/src/skill.rs",
    "crates/cay-skill-api/tests/grant_callers.rs",
    "crates/cay-core/src/gpu/tests.rs",
    "crates/cay-skills/src/web_tests.rs",
];
const ALLOWED_DIR: &str = "crates/cay-core/src/sched/";

/// Crates that may depend on `cay-core`, and so could run a `Scheduler` of their own.
const CORE_USERS: &[&str] = &["cay-app", "cay-bench"];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every file under `dir` that `keep` accepts, skipping `target` and hidden directories.
fn files(dir: &Path, keep: fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            if name != "target" && !name.starts_with('.') {
                files(&path, keep, out);
            }
        } else if keep(&path) {
            out.push(path);
        }
    }
}

fn relative(path: &Path) -> String {
    let root = workspace().canonicalize().expect("workspace");
    let full = path.canonicalize().expect("file");
    full.strip_prefix(&root)
        .expect("inside the workspace")
        .to_string_lossy()
        .replace('\\', "/")
}

#[test]
fn only_the_scheduler_builds_held_locks() {
    let mut found = Vec::new();
    files(
        &workspace(),
        |p| p.extension().is_some_and(|e| e == "rs"),
        &mut found,
    );
    assert!(found.len() > 20, "found only {} files", found.len());
    let mut callers = Vec::new();
    for file in found {
        let text = fs::read_to_string(&file).expect("read source");
        let names_it = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .any(|w| w == CONSTRUCTOR);
        let rel = relative(&file);
        if names_it && !ALLOWED_FILES.contains(&rel.as_str()) && !rel.starts_with(ALLOWED_DIR) {
            callers.push(rel);
        }
    }
    assert!(
        callers.is_empty(),
        "{CONSTRUCTOR} is the scheduler's alone: {callers:?}"
    );
}

#[test]
fn only_the_app_and_the_bench_depend_on_cay_core() {
    let mut manifests = Vec::new();
    let root = workspace().canonicalize().expect("workspace");
    files(&root, |p| p.ends_with("Cargo.toml"), &mut manifests);
    manifests.retain(|m| m.parent() != Some(root.as_path()));
    assert!(manifests.len() > 5, "found only {manifests:?}");
    for path in manifests {
        let dir = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str());
        let name = dir.unwrap_or("");
        if name == "cay-core" || CORE_USERS.contains(&name) {
            continue;
        }
        let manifest = fs::read_to_string(&path).expect("manifest");
        // Any spelling counts: `cay-core = ..`, `[dependencies.cay-core]`, `package = "cay-core"`.
        let depends = manifest
            .lines()
            .any(|l| l.split('#').next().unwrap_or("").contains("cay-core"));
        assert!(!depends, "{} depends on cay-core", relative(&path));
    }
}
