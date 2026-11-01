//! `cay-bench size`: the gate on `cay.exe`'s file size (docs/evals.md, "Binary size").

use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Map, Value};

use crate::dataset::repo_root;

pub const USAGE: &str =
    "usage: cay-bench size [--exe <file>] [--baseline <file>] [--size-ok | --update]";

/// What to print, and whether the gate passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub report: String,
    pub pass: bool,
}

/// At most 10% over the baseline. The baseline moves only through `--update`, so small steps add up
/// against one figure.
pub fn within_limit(bytes: u64, baseline: u64) -> bool {
    u128::from(bytes) * 10 <= u128::from(baseline) * 11
}

#[derive(Default)]
struct Options {
    exe: Option<String>,
    baseline: Option<String>,
    size_ok: bool,
    update: bool,
}

fn parse_args(args: &[String]) -> Option<Options> {
    let (command, mut rest) = args.split_first()?;
    if command != "size" {
        return None;
    }
    let mut o = Options::default();
    while let Some((flag, tail)) = rest.split_first() {
        rest = tail;
        match flag.as_str() {
            "--size-ok" if !o.size_ok && !o.update => o.size_ok = true,
            "--update" if !o.size_ok && !o.update => o.update = true,
            "--exe" | "--baseline" => {
                let (value, tail) = rest.split_first()?;
                rest = tail;
                let slot = if flag == "--exe" {
                    &mut o.exe
                } else {
                    &mut o.baseline
                };
                if slot.replace(value.clone()).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(o)
}

/// Runs the command for `args` (without the program name). Without `--exe` it builds `cay` with the
/// release profile first.
pub fn run(args: &[String]) -> Result<Outcome, String> {
    let options = parse_args(args).ok_or(USAGE)?;
    let exe = match &options.exe {
        Some(path) => PathBuf::from(path),
        None => build_cay()?,
    };
    let bytes = fs::metadata(&exe)
        .map_err(|e| format!("{}: {e}", exe.display()))?
        .len();
    let baseline_path = options.baseline.map_or_else(
        || repo_root().join("bench/size-baseline.json"),
        PathBuf::from,
    );
    let platform = env::consts::OS;
    let mut report = format!("exe       {}\nbytes     {bytes}\n", exe.display());
    if options.update {
        record(&baseline_path, platform, bytes)?;
        writeln!(report, "recorded  {} ({platform})", baseline_path.display()).unwrap();
        return Ok(Outcome { report, pass: true });
    }
    let baseline = read_baselines(&baseline_path)?
        .get(platform)
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            format!(
                "{} has no figure for {platform}: run cay-bench size --update",
                baseline_path.display()
            )
        })?;
    let growth = (bytes as f64 - baseline as f64) * 100.0 / baseline as f64;
    let within = within_limit(bytes, baseline);
    let result = match (within, options.size_ok) {
        (true, _) => "pass".to_string(),
        (false, true) => "over the limit, allowed by --size-ok".to_string(),
        (false, false) => {
            "FAIL: over the limit; pass --size-ok if the growth is wanted, and record the new \
             size with --update"
                .to_string()
        }
    };
    write!(
        report,
        "baseline  {baseline} ({platform})\ngrowth    {growth:+.1}%\nlimit     +10%\nresult    {result}\n"
    )
    .unwrap();
    Ok(Outcome {
        report,
        pass: within || options.size_ok,
    })
}

fn build_cay() -> Result<PathBuf, String> {
    let root = repo_root();
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let run = Command::new(cargo)
        .args(["build", "--release", "--locked", "-p", "cay-app"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    if !run.status.success() {
        return Err(String::from_utf8_lossy(&run.stderr).trim().to_string());
    }
    let target = env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    Ok(target
        .join("release")
        .join(format!("cay{}", env::consts::EXE_SUFFIX)))
}

fn read_baselines(path: &Path) -> Result<Map<String, Value>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes this platform's figure and keeps the others; a file that does not exist yet is started.
fn record(path: &Path, platform: &str, bytes: u64) -> Result<(), String> {
    let mut all = if path.exists() {
        read_baselines(path)?
    } else {
        Map::new()
    };
    all.insert(platform.to_string(), bytes.into());
    let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())? + "\n";
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::*;

    /// A folder for one test, removed when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir =
                std::env::temp_dir().join(format!("cay-bench-size-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
        fn exe(&self, bytes: usize) -> String {
            let path = self.0.join("cay.bin");
            fs::write(&path, vec![0u8; bytes]).unwrap();
            path.to_str().unwrap().to_string()
        }
        fn baseline(&self, text: &str) -> String {
            let path = self.0.join("size.json");
            fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_string()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn line(bytes: u64) -> String {
        format!("{{\"{}\": {bytes}}}\n", std::env::consts::OS)
    }

    fn size(args: &[&str]) -> Result<Outcome, String> {
        let mut all = vec!["size".to_string()];
        all.extend(args.iter().map(|s| s.to_string()));
        run(&all)
    }

    #[test]
    fn exactly_ten_percent_is_within_the_limit_and_one_byte_more_is_not() {
        assert!(within_limit(1100, 1000));
        assert!(!within_limit(1101, 1000));
        assert!(within_limit(900, 1000));
    }

    proptest! {
        #[test]
        fn the_limit_is_ten_percent_of_the_baseline(baseline in 1u64..u32::MAX as u64, delta in 0u64..1000) {
            let limit = baseline + baseline / 10;
            prop_assert!(within_limit(limit, baseline));
            prop_assert!(within_limit(limit.saturating_sub(delta), baseline));
            prop_assert!(!within_limit(limit + 1 + delta, baseline));
        }
    }

    #[test]
    fn a_small_growth_passes_and_reports_the_figures() {
        let f = Folder::new("small");
        let exe = f.exe(1050);
        let base = f.baseline(&line(1000));
        let got = size(&["--exe", &exe, "--baseline", &base]).unwrap();
        assert!(got.pass);
        assert!(got.report.contains("bytes     1050"), "{}", got.report);
        assert!(got.report.contains("baseline  1000"), "{}", got.report);
        assert!(got.report.contains("growth    +5.0%"), "{}", got.report);
        assert!(got.report.contains("pass"), "{}", got.report);
    }

    #[test]
    fn growth_over_the_limit_fails_and_says_what_to_do() {
        let f = Folder::new("over");
        let exe = f.exe(1101);
        let base = f.baseline(&line(1000));
        let got = size(&["--exe", &exe, "--baseline", &base]).unwrap();
        assert!(!got.pass);
        assert!(got.report.contains("--size-ok"), "{}", got.report);
    }

    #[test]
    fn the_size_ok_flag_passes_growth_over_the_limit_and_says_so() {
        let f = Folder::new("ok");
        let exe = f.exe(2000);
        let base = f.baseline(&line(1000));
        let got = size(&["--exe", &exe, "--baseline", &base, "--size-ok"]).unwrap();
        assert!(got.pass);
        assert!(got.report.contains("over the limit"), "{}", got.report);
    }

    #[test]
    fn shrinking_passes() {
        let f = Folder::new("shrink");
        let exe = f.exe(500);
        let base = f.baseline(&line(1000));
        let got = size(&["--exe", &exe, "--baseline", &base]).unwrap();
        assert!(got.pass);
        assert!(got.report.contains("growth    -50.0%"), "{}", got.report);
    }

    #[test]
    fn a_missing_baseline_entry_fails_and_names_the_way_to_record_it() {
        let f = Folder::new("noentry");
        let exe = f.exe(10);
        let base = f.baseline("{\"another-os\": 5}\n");
        let e = size(&["--exe", &exe, "--baseline", &base]).unwrap_err();
        assert!(e.contains("--update"), "{e}");
    }

    #[test]
    fn a_missing_or_broken_baseline_file_is_an_error() {
        let f = Folder::new("broken");
        let exe = f.exe(10);
        let nowhere = f.0.join("none.json");
        assert!(size(&["--exe", &exe, "--baseline", nowhere.to_str().unwrap()]).is_err());
        let base = f.baseline("not json");
        assert!(size(&["--exe", &exe, "--baseline", &base]).is_err());
    }

    #[test]
    fn a_missing_exe_is_an_error_naming_it() {
        let f = Folder::new("noexe");
        let base = f.baseline(&line(1000));
        let missing = f.0.join("none.bin");
        let e = size(&["--exe", missing.to_str().unwrap(), "--baseline", &base]).unwrap_err();
        assert!(e.contains("none.bin"), "{e}");
    }

    #[test]
    fn only_update_moves_the_baseline() {
        let f = Folder::new("still");
        let text = line(1000);
        let base = f.baseline(&text);
        for bytes in [900, 1050, 2000] {
            let exe = f.exe(bytes);
            size(&["--exe", &exe, "--baseline", &base]).unwrap();
            size(&["--exe", &exe, "--baseline", &base, "--size-ok"]).unwrap();
            assert_eq!(fs::read_to_string(&base).unwrap(), text, "{bytes}");
        }
    }

    #[test]
    fn update_records_this_platform_and_keeps_the_others() {
        let f = Folder::new("update");
        let exe = f.exe(1234);
        let base = f.baseline("{\"another-os\": 5}\n");
        let got = size(&["--exe", &exe, "--baseline", &base, "--update"]).unwrap();
        assert!(got.pass);
        let saved: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&base).unwrap()).unwrap();
        assert_eq!(saved["another-os"], 5);
        assert_eq!(saved[std::env::consts::OS], 1234);
        // The gate now measures from the new figure.
        let again = size(&["--exe", &exe, "--baseline", &base]).unwrap();
        assert!(again.pass);
        assert!(again.report.contains("baseline  1234"), "{}", again.report);
    }

    #[test]
    fn update_can_start_a_baseline_file() {
        let f = Folder::new("start");
        let exe = f.exe(7);
        let base = f.0.join("new.json");
        let base = base.to_str().unwrap();
        assert!(
            size(&["--exe", &exe, "--baseline", base, "--update"])
                .unwrap()
                .pass
        );
        assert!(size(&["--exe", &exe, "--baseline", base]).unwrap().pass);
    }

    #[test]
    fn usage_errors_are_refused() {
        for bad in [
            &["--what"][..],
            &["--exe"],
            &["--baseline"],
            &["--size-ok", "--update"],
            &["--size-ok", "--size-ok"],
            &["--exe", "a", "--exe", "b"],
        ] {
            assert_eq!(size(bad), Err(USAGE.to_string()), "{bad:?}");
        }
        assert_eq!(run(&[]), Err(USAGE.to_string()));
    }
}
