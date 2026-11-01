//! The generated evaluation data: not committed, so it is rebuilt from the committed inputs and
//! checked against the committed lock (docs/training.md).

use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// The repository root, for the manifests, the lexicon and the generators.
pub fn repo_root() -> &'static Path {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    crate_dir
        .ancestors()
        .nth(2)
        .expect("crates/<name> has a root")
}

/// The rows of a router split, rebuilt with the generator, and a line naming them for the report.
/// Fails if the data is not what the committed lock records, so a score always names known data.
pub fn router_split(split: &str) -> Result<(String, String), String> {
    let root = repo_root();
    // One folder per process, so runs side by side never read each other's half-written files, and
    // gone afterwards, so the test split does not sit in a working folder.
    let out = env::temp_dir().join(format!("cay-bench-router-{}", std::process::id()));
    let result = generated_split(root, &out, split);
    let _ = fs::remove_dir_all(&out);
    result
}

fn generated_split(root: &Path, out: &Path, split: &str) -> Result<(String, String), String> {
    let lock = out.join("commands.lock.json");
    run_generator(&root.join("training/gen_commands.py"), out, &lock)?;
    let lock = check_lock(
        &read(&root.join("evals/router/commands.lock.json"))?,
        &read(&lock)?,
    )?;
    let file = format!("{split}.jsonl");
    let sha = lock["files"][&file]["sha256"]
        .as_str()
        .ok_or_else(|| format!("the lock has no {file}"))?;
    Ok((
        read(&out.join(&file))?,
        format!("generated {file}, sha256 {sha} (matches the lock)"),
    ))
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The lock a run wrote, if it says the same as the committed one.
pub fn check_lock(committed: &str, generated: &str) -> Result<Value, String> {
    let parse = |text| serde_json::from_str::<Value>(text).map_err(|e| format!("a lock file: {e}"));
    let generated = parse(generated)?;
    if parse(committed)? != generated {
        return Err(
            "the generated data differs from its committed lock: rerun the generator and \
             commit the lock (docs/training.md)"
                .to_string(),
        );
    }
    Ok(generated)
}

/// Runs a generator script as `--out <out> --lock <lock>`. A Windows `python3` can be the store's
/// stub and a Linux `python` can be absent, so both names are tried.
pub fn run_generator(script: &Path, out: &Path, lock: &Path) -> Result<(), String> {
    let mut failure = String::new();
    for python in ["python", "python3"] {
        match Command::new(python)
            .arg(script)
            .arg("--out")
            .arg(out)
            .arg("--lock")
            .arg(lock)
            .output()
        {
            Ok(run) if run.status.success() => return Ok(()),
            Ok(run) => failure = String::from_utf8_lossy(&run.stderr).trim().to_string(),
            Err(e) if failure.is_empty() => failure = format!("{python}: {e}"),
            Err(_) => {}
        }
    }
    Err(format!("{}: {failure}", script.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str =
        r#"{"generator_version":"2","files":{"dev.jsonl":{"rows":{"en":1},"sha256":"abc"}}}"#;

    #[test]
    fn an_equal_lock_passes_whatever_its_formatting() {
        let spaced = LOCK.replace(':', ": ");
        let lock = check_lock(LOCK, &spaced).unwrap();
        assert_eq!(lock["files"]["dev.jsonl"]["sha256"], "abc");
    }

    #[test]
    fn another_hash_says_what_to_rerun() {
        let e = check_lock(LOCK, &LOCK.replace("abc", "abd")).unwrap_err();
        assert!(e.contains("commit"), "{e}");
    }

    #[test]
    fn an_unreadable_lock_is_an_error() {
        assert!(check_lock("not json", LOCK).is_err());
        assert!(check_lock(LOCK, "not json").is_err());
    }

    #[test]
    fn a_generator_that_fails_gives_its_message() {
        let dir = std::env::temp_dir().join(format!("cay-bench-dataset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fails.py");
        std::fs::write(
            &script,
            "import sys\nsys.stderr.write('bad pool')\nsys.exit(2)\n",
        )
        .unwrap();
        let e = run_generator(&script, &dir, &dir.join("lock.json")).unwrap_err();
        assert!(e.contains("bad pool"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Runs the real generator: the same committed inputs give the same report, and the data's hash
    /// is the committed one.
    #[test]
    fn the_generated_split_matches_the_committed_lock_and_repeats() {
        let (rows, data) = router_split("dev").unwrap();
        let (again, _) = router_split("dev").unwrap();
        assert_eq!(rows, again);
        let lock =
            std::fs::read_to_string(repo_root().join("evals/router/commands.lock.json")).unwrap();
        let lock: Value = serde_json::from_str(&lock).unwrap();
        let sha = lock["files"]["dev.jsonl"]["sha256"].as_str().unwrap();
        assert!(data.contains(sha), "{data}");
        assert_eq!(rows.lines().count(), 1000);
    }
}
