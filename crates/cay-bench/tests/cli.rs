//! The binary's exit codes: 0 for a pass, 1 for a failed gate, 2 for a command that could not run.

use std::fs;
use std::process::{Command, Output};

fn cay_bench(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cay-bench"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn eval_usage_errors_exit_2() {
    let out = cay_bench(&["eval"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--split"));
}

#[test]
fn the_size_gate_exits_1_over_the_limit_and_0_under_it() {
    let dir = std::env::temp_dir().join(format!("cay-bench-cli-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (exe, base) = (dir.join("cay.bin"), dir.join("size.json"));
    fs::write(&exe, [0u8; 200]).unwrap();
    let exe = exe.to_str().unwrap();
    let base = base.to_str().unwrap();

    fs::write(base, format!("{{\"{}\": 100}}", std::env::consts::OS)).unwrap();
    let over = cay_bench(&["size", "--exe", exe, "--baseline", base]);
    assert_eq!(over.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&over.stdout).contains("bytes     200"));

    let allowed = cay_bench(&["size", "--exe", exe, "--baseline", base, "--size-ok"]);
    assert_eq!(allowed.status.code(), Some(0));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn eval_text_still_runs() {
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let out = cay_bench(&[
        "eval-text",
        "--lexicon",
        &format!("{data}/lexicon.tsv"),
        &format!("{data}/reference.txt"),
        &format!("{data}/hypothesis.txt"),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("pairs        3"));
}

/// The dev subset is the same on every run, over the real generator's data.
#[test]
fn a_dev_subset_gives_the_same_report_twice() {
    let first = cay_bench(&["eval", "--split", "dev", "--subset", "100"]);
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    let report = String::from_utf8_lossy(&first.stdout);
    assert!(report.contains("rows         100"), "{report}");
    assert!(report.contains("matches the lock"), "{report}");
    let second = cay_bench(&["eval", "--split", "dev", "--subset", "100"]);
    assert_eq!(first.stdout, second.stdout);
}
