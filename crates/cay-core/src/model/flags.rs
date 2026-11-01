//! `llama-server`'s command line, one row per child (docs/architecture.md, "Model lifecycle").
//! Every setting that changes memory, placement or latency is explicit, because the server's
//! defaults would break the budgets. The API key is not an input here: it goes in the environment
//! only, which `Driver` adds, so it cannot reach a command line.

use std::ffi::OsString;
use std::path::PathBuf;

use cay_platform::{LaunchSpec, ProcPriority};

use super::{Child, ChildSpec, Placement};

/// The variable `llama-server` reads its API key from.
pub const API_KEY_VAR: &str = "LLAMA_API_KEY";

/// What the table cannot decide: where this PC's files are and which device to use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerFiles {
    pub exe: PathBuf,
    pub model: PathBuf,
    /// The audio encoder or vision projector; required by Srota and vision.
    pub mmproj: Option<PathBuf>,
    /// Where slot files go; required by the routers.
    pub slot_dir: Option<PathBuf>,
    /// The `--list-devices` name of the chosen adapter; required on the GPU.
    pub device: Option<String>,
    /// Physical CPU cores, for the thread count on the CPU: its spinning threads do badly on shared
    /// cores.
    pub cores: usize,
}

/// A CPU child's threads: two cores stay with `cay-stt` and the desktop.
fn cpu_threads(cores: usize) -> usize {
    cores.saturating_sub(2).clamp(2, 6)
}

/// The arguments of a `llama-server` child, except `--port`, which `Driver` adds. `None` for
/// `cay-stt`, or when `files` lacks what the row requires; starting a child without it would load
/// the wrong thing or fail later and less clearly.
pub fn flags_for(spec: &ChildSpec, files: &ServerFiles) -> Option<Vec<OsString>> {
    let mut a = Line::default();
    a.words("--host 127.0.0.1 -rea off --no-webui --threads-http 4");
    a.path("-m", &files.model);
    let game_mode = spec.priority == ProcPriority::BelowNormal;
    a.words(if game_mode { "--prio -1" } else { "--prio 0" });
    match spec.on {
        Placement::Gpu => {
            a.words("-ngl all --fit off -lm mmap -t 2 --poll 0 -lv 4");
            a.text("-dev", files.device.as_deref()?);
        }
        Placement::Cpu => {
            a.words("-ngl 0 --fit off -lm mmap");
            let threads = cpu_threads(files.cores);
            let threads = if game_mode { threads.min(4) } else { threads };
            a.text("-t", &threads.to_string());
        }
    }
    a.words("-np 1 -b 128 -ub 128 --cache-ram 0");
    const Q8_KV: &str = "-fa on -ctk q8_0 -ctv q8_0";
    match spec.kind {
        Child::Stt => return None,
        Child::Router => {
            a.words(Q8_KV);
            a.words("-c 6144");
            a.path("--slot-save-path", files.slot_dir.as_ref()?);
        }
        Child::SmallRouter => {
            a.words(Q8_KV);
            a.words("-c 4096");
            a.path("--slot-save-path", files.slot_dir.as_ref()?);
        }
        Child::Srota => {
            a.words("-c 2048");
            match spec.on {
                Placement::Gpu => a.words("-fa auto"),
                Placement::Cpu => a.words("--no-warmup"),
            }
            a.path("--mmproj", files.mmproj.as_ref()?);
        }
        Child::Vision => {
            a.words(Q8_KV);
            a.words("-c 4096 --image-max-tokens 1300");
            a.path("--mmproj", files.mmproj.as_ref()?);
        }
    }
    Some(a.0)
}

/// A child's launch line without its port and key, which `Driver` adds at each launch. `None` means
/// this child cannot start: count it as a failed load, never launch a default in its place.
pub fn server_line(spec: &ChildSpec, files: &ServerFiles) -> Option<LaunchSpec> {
    Some(LaunchSpec {
        exe: files.exe.clone(),
        args: flags_for(spec, files)?,
        env: [
            ("CUDA_MODULE_LOADING", "LAZY"),
            ("GGML_CUDA_NO_PINNED", "1"),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .to_vec(),
        ..LaunchSpec::default()
    })
}

#[derive(Default)]
struct Line(Vec<OsString>);

impl Line {
    fn words(&mut self, s: &str) {
        self.0.extend(s.split(' ').map(OsString::from));
    }

    fn text(&mut self, flag: &str, v: &str) {
        self.0.extend([flag.into(), v.into()]);
    }

    fn path(&mut self, flag: &str, p: &PathBuf) {
        self.0.extend([flag.into(), p.into()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> ServerFiles {
        ServerFiles {
            exe: "srv.exe".into(),
            model: "m.gguf".into(),
            mmproj: Some("p.gguf".into()),
            slot_dir: Some("slots".into()),
            device: Some("CUDA0".into()),
            cores: 16,
        }
    }

    fn spec(kind: Child, on: Placement, priority: ProcPriority) -> ChildSpec {
        ChildSpec {
            kind,
            on,
            english_only: false,
            priority,
        }
    }

    const EVERY: &str = "--host 127.0.0.1 -rea off --no-webui --threads-http 4 -m m.gguf";
    const GPU: &str = "--prio 0 -ngl all --fit off -lm mmap -t 2 --poll 0 -lv 4 -dev CUDA0 -np 1 -b 128 -ub 128 --cache-ram 0";
    const N: ProcPriority = ProcPriority::Normal;

    fn line(s: &ChildSpec) -> String {
        let args = flags_for(s, &files()).unwrap();
        let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
        args.join(" ")
    }

    /// One row per child: the whole command line, so a flag added, lost or changed fails.
    #[test]
    fn each_child_has_exactly_its_row() {
        use Child::*;
        use Placement::*;
        let q8 = "-fa on -ctk q8_0 -ctv q8_0";
        let gpu_rows = [
            (Router, format!("{q8} -c 6144 --slot-save-path slots")),
            (SmallRouter, format!("{q8} -c 4096 --slot-save-path slots")),
            (Srota, "-c 2048 -fa auto --mmproj p.gguf".to_string()),
            (
                Vision,
                format!("{q8} -c 4096 --image-max-tokens 1300 --mmproj p.gguf"),
            ),
        ];
        for (kind, row) in gpu_rows {
            assert_eq!(
                line(&spec(kind, Gpu, N)),
                format!("{EVERY} {GPU} {row}"),
                "{kind:?}"
            );
        }
        let cpu = "-ngl 0 --fit off -lm mmap -t 6 -np 1 -b 128 -ub 128 --cache-ram 0";
        assert_eq!(
            line(&spec(SmallRouter, Cpu, N)),
            format!("{EVERY} --prio 0 {cpu} {q8} -c 4096 --slot-save-path slots")
        );
        assert_eq!(
            line(&spec(Srota, Cpu, N)),
            format!("{EVERY} --prio 0 {cpu} -c 2048 --no-warmup --mmproj p.gguf")
        );
    }

    #[test]
    fn game_mode_lowers_threads_and_priority() {
        let got = line(&spec(
            Child::SmallRouter,
            Placement::Cpu,
            ProcPriority::BelowNormal,
        ));
        assert!(got.contains(" --prio -1 "), "{got}");
        assert!(got.contains(" -t 4 "), "{got}");
        let mut few = files();
        few.cores = 4;
        let s = spec(
            Child::SmallRouter,
            Placement::Cpu,
            ProcPriority::BelowNormal,
        );
        let args = flags_for(&s, &few).unwrap();
        let at = args.iter().position(|a| a == "-t").unwrap();
        assert_eq!(args[at + 1], "2", "game mode never takes more than usual");
    }

    #[test]
    fn cpu_threads_leave_two_cores_within_two_and_six() {
        for (cores, want) in [(0, 2), (2, 2), (4, 2), (5, 3), (7, 5), (8, 6), (32, 6)] {
            assert_eq!(cpu_threads(cores), want, "{cores}");
        }
    }

    #[test]
    fn a_row_missing_what_it_needs_is_refused_and_stt_has_none() {
        use Child::*;
        use Placement::*;
        let without = |f: fn(&mut ServerFiles)| {
            let mut x = files();
            f(&mut x);
            x
        };
        let no_dev = without(|x| x.device = None);
        let no_proj = without(|x| x.mmproj = None);
        let no_slots = without(|x| x.slot_dir = None);
        assert_eq!(flags_for(&spec(Router, Gpu, N), &no_dev), None);
        assert_eq!(flags_for(&spec(Srota, Gpu, N), &no_proj), None);
        assert_eq!(flags_for(&spec(Vision, Gpu, N), &no_proj), None);
        assert_eq!(flags_for(&spec(Router, Gpu, N), &no_slots), None);
        assert_eq!(flags_for(&spec(SmallRouter, Cpu, N), &no_slots), None);
        assert!(flags_for(&spec(SmallRouter, Cpu, N), &no_dev).is_some());
        assert_eq!(flags_for(&spec(Stt, Cpu, N), &files()), None);
    }

    #[test]
    fn the_line_sets_the_environment_but_no_key_and_no_key_flag() {
        let l = server_line(&spec(Child::Router, Placement::Gpu, N), &files()).unwrap();
        assert_eq!(l.exe, PathBuf::from("srv.exe"));
        let names: Vec<_> = l.env.iter().map(|(k, _)| k.to_str().unwrap()).collect();
        assert_eq!(names, ["CUDA_MODULE_LOADING", "GGML_CUDA_NO_PINNED"]);
        assert!(!l.args.iter().any(|a| a == "--api-key"));
        assert!(!l.unbound);
    }
}
