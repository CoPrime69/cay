//! What Cay's model path needs on disk: the pinned download list, where each file goes and what is
//! there now (docs/architecture.md, "Model files"). A file reaches its final name only after its hash
//! passed, so at run time its size is enough to tell a whole file from a truncated one.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use cay_core::model::{Child, ChildSpec, Component, Placement, ServerFiles, server_line};
use cay_platform::{Adapter, LaunchSpec};
use cay_skill_api::plan::Backend;

/// One pinned file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub file: String,
    pub url: String,
    /// Lowercase hex.
    pub sha256: String,
    pub size: u64,
}

/// A `llama-server` build, unpacked into its own folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Build {
    Cpu,
    Cuda,
    Vulkan,
}

impl Build {
    pub fn folder(self) -> &'static str {
        match self {
            Build::Cpu => "cpu",
            Build::Cuda => "cuda",
            Build::Vulkan => "vulkan",
        }
    }

    /// The `--list-devices` name of the first GPU under this build.
    fn device(self) -> Option<&'static str> {
        match self {
            Build::Cpu => None,
            Build::Cuda => Some("CUDA0"),
            Build::Vulkan => Some("Vulkan0"),
        }
    }

    fn backend(self) -> Backend {
        match self {
            Build::Cpu => Backend::Cpu,
            Build::Cuda => Backend::Cuda,
            Build::Vulkan => Backend::Vulkan,
        }
    }
}

/// Everything the model path downloads. First-run hashes are compiled in; a signed manifest takes
/// over with the updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub router: Pinned,
    pub small_router: Pinned,
    /// The router with the fine-tune merged in. `None` until it is built and published; while it is
    /// `None` the unmodified router is fetched and used.
    pub merged_router: Option<Pinned>,
    pub cpu: Vec<Pinned>,
    pub cuda: Vec<Pinned>,
    pub vulkan: Vec<Pinned>,
}

const MODELS: &str = "https://huggingface.co/cay-ai/models/resolve/main";
const LLAMA: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b11714";

fn pinned(base: &str, file: &str, sha256: &str, size: u64) -> Pinned {
    Pinned {
        file: file.into(),
        url: format!("{base}/{file}"),
        sha256: sha256.into(),
        size,
    }
}

impl Manifest {
    /// The list this build ships with.
    pub fn shipped() -> Manifest {
        Manifest {
            router: pinned(
                MODELS,
                "Qwen3-1.7B-Q4_K_M-from-Q8_0.gguf",
                "54c0f1203a724e9f33e76916beab3bdfaffef56cf7b42a93b1bc21319fc0bf97",
                1_107_408_544,
            ),
            small_router: pinned(
                MODELS,
                "Qwen3-0.6B-Q4_K_M-from-Q8_0.gguf",
                "15e434d8ddf0af38fe3f7003af6ce6eac4edada6df34324aa45979f9cc79f02e",
                396_704_416,
            ),
            merged_router: None,
            cpu: vec![pinned(
                LLAMA,
                "llama-b11714-bin-win-cpu-x64.zip",
                "f78eded047061a3f86372db426797400a2f1bb0ec37868d5927dd820eb3386c0",
                19_662_606,
            )],
            cuda: vec![
                pinned(
                    LLAMA,
                    "llama-b11714-bin-win-cuda-12.4-x64.zip",
                    "c32434587e5b79b06a70cc6379c773e6bb3ba1f0fc3bce392fab5ddbfd202538",
                    267_478_421,
                ),
                pinned(
                    LLAMA,
                    "cudart-llama-bin-win-cuda-12.4-x64.zip",
                    "8c79a9b226de4b3cacfd1f83d24f962d0773be79f1e7b75c6af4ded7e32ae1d6",
                    391_443_627,
                ),
            ],
            vulkan: vec![pinned(
                LLAMA,
                "llama-b11714-bin-win-vulkan-x64.zip",
                "d4765447307f29fc0b4c8ae5b8b806c46b3e515d0ce5c2a54dd90d9b2c7a392f",
                32_306_237,
            )],
        }
    }

    pub fn zips(&self, build: Build) -> &[Pinned] {
        match build {
            Build::Cpu => &self.cpu,
            Build::Cuda => &self.cuda,
            Build::Vulkan => &self.vulkan,
        }
    }

    /// The router this PC should have: the merged one once it exists.
    pub fn best_router(&self) -> &Pinned {
        self.merged_router.as_ref().unwrap_or(&self.router)
    }

    /// The text a build's marker file holds, so a changed pin counts as not installed.
    fn build_marker(&self, build: Build) -> String {
        self.zips(build)
            .iter()
            .map(|z| z.sha256.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The builds for this PC's adapters: always the CPU one, plus CUDA on NVIDIA or Vulkan on another
/// discrete GPU.
pub fn builds_for(adapters: &[Adapter]) -> Vec<Build> {
    let discrete: Vec<&Adapter> = adapters.iter().filter(|a| a.discrete).collect();
    let best = discrete.iter().max_by_key(|a| a.vram);
    let mut builds = vec![Build::Cpu];
    match best {
        Some(a) if a.name.to_lowercase().contains("nvidia") => builds.push(Build::Cuda),
        Some(_) => builds.push(Build::Vulkan),
        None => {}
    }
    builds
}

/// Cay's data folder and what lives in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    /// `%LOCALAPPDATA%\Cay`, or the folder the command line named.
    pub fn resolve(data_dir: Option<PathBuf>) -> Option<Layout> {
        let root = data_dir.or_else(|| {
            env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("Cay"))
        })?;
        Some(Layout { root })
    }

    pub fn model(&self, file: &str) -> PathBuf {
        self.root.join("models").join(file)
    }

    pub fn build_dir(&self, build: Build) -> PathBuf {
        self.root.join("llama").join(build.folder())
    }

    pub fn build_marker(&self, build: Build) -> PathBuf {
        self.build_dir(build).join(".pinned")
    }

    pub fn download(&self, file: &str) -> PathBuf {
        self.root.join("downloads").join(file)
    }

    pub fn slots(&self) -> PathBuf {
        self.root.join("slots")
    }
}

pub fn whole(path: &Path, size: u64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// Whether a build is unpacked and its pins still match.
pub fn build_ready(layout: &Layout, manifest: &Manifest, build: Build) -> bool {
    let marker = fs::read_to_string(layout.build_marker(build)).unwrap_or_default();
    marker == manifest.build_marker(build)
        && layout.build_dir(build).join("llama-server.exe").is_file()
}

/// Writes the marker that says a build is whole.
pub fn mark_build(layout: &Layout, manifest: &Manifest, build: Build) -> std::io::Result<()> {
    fs::write(layout.build_marker(build), manifest.build_marker(build))
}

/// What is on this PC now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub router: Option<PathBuf>,
    /// The router in use has the fine-tune merged in.
    pub merged: bool,
    pub small_router: Option<PathBuf>,
    pub cpu_exe: Option<PathBuf>,
    pub gpu_exe: Option<(Build, PathBuf)>,
    pub slots: PathBuf,
    pub cores: usize,
}

impl Installed {
    /// Reads the data folder. Stats a few files, so it is cheap enough to do at each command.
    pub fn scan(layout: &Layout, manifest: &Manifest) -> Installed {
        let exe = |b: Build| {
            build_ready(layout, manifest, b).then(|| layout.build_dir(b).join("llama-server.exe"))
        };
        let file = |p: &Pinned| {
            let at = layout.model(&p.file);
            whole(&at, p.size).then_some(at)
        };
        let merged = manifest.merged_router.as_ref().and_then(file);
        let gpu_exe = [Build::Cuda, Build::Vulkan]
            .into_iter()
            .find_map(|b| exe(b).map(|e| (b, e)));
        Installed {
            merged: merged.is_some(),
            router: merged.or_else(|| file(&manifest.router)),
            small_router: file(&manifest.small_router),
            cpu_exe: exe(Build::Cpu),
            gpu_exe,
            slots: layout.slots(),
            // Half the logical processors: the spinning threads do badly on shared cores.
            cores: std::thread::available_parallelism().map_or(2, |n| n.get() / 2),
        }
    }

    /// The components that can actually run: a model file and a build to run it on.
    pub fn components(&self) -> BTreeSet<Component> {
        let mut out = BTreeSet::new();
        if self.router.is_some() && self.gpu_exe.is_some() {
            out.insert(Component::Router);
        }
        if self.small_router.is_some() && (self.cpu_exe.is_some() || self.gpu_exe.is_some()) {
            out.insert(Component::SmallRouter);
        }
        out
    }

    /// Whether any router can run; without one only rule commands work.
    pub fn can_route(&self) -> bool {
        !self.components().is_empty()
    }

    /// The backend a child runs on, for the plan's source.
    pub fn backend(&self, on: Placement) -> Backend {
        match (on, &self.gpu_exe) {
            (Placement::Gpu, Some((b, _))) => b.backend(),
            _ => Backend::Cpu,
        }
    }

    /// The launch line of a child; `None` when this PC cannot start it, which counts as a failed load.
    pub fn line(&self, spec: &ChildSpec) -> Option<LaunchSpec> {
        let model = match spec.kind {
            Child::Router => self.router.clone()?,
            Child::SmallRouter => self.small_router.clone()?,
            // The speech worker and the other models arrive with their own paths.
            Child::Srota | Child::Vision | Child::Stt => return None,
        };
        let (exe, device) = match spec.on {
            Placement::Gpu => {
                let (b, exe) = self.gpu_exe.as_ref()?;
                (exe.clone(), b.device().map(String::from))
            }
            Placement::Cpu => (self.cpu_exe.clone()?, None),
        };
        // A folder that cannot be made fails the child's load, which says so.
        let _ = fs::create_dir_all(&self.slots);
        server_line(
            spec,
            &ServerFiles {
                exe,
                model,
                mmproj: None,
                slot_dir: Some(self.slots.clone()),
                device,
                cores: self.cores,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::ProcPriority;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("cay-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest() -> Manifest {
        let p = |file: &str, size| Pinned {
            file: file.into(),
            url: String::new(),
            sha256: format!("hash-of-{file}"),
            size,
        };
        Manifest {
            router: p("router.gguf", 3),
            small_router: p("small.gguf", 2),
            merged_router: None,
            cpu: vec![p("cpu.zip", 1)],
            cuda: vec![p("cuda.zip", 1), p("rt.zip", 1)],
            vulkan: vec![p("vk.zip", 1)],
        }
    }

    fn put_build(l: &Layout, m: &Manifest, b: Build) {
        fs::create_dir_all(l.build_dir(b)).unwrap();
        fs::write(l.build_dir(b).join("llama-server.exe"), "x").unwrap();
        mark_build(l, m, b).unwrap();
    }

    fn put_model(l: &Layout, file: &str, size: usize) {
        fs::create_dir_all(l.root.join("models")).unwrap();
        fs::write(l.model(file), vec![0u8; size]).unwrap();
    }

    fn spec(kind: Child, on: Placement) -> ChildSpec {
        ChildSpec {
            kind,
            on,
            english_only: false,
            priority: ProcPriority::Normal,
        }
    }

    #[test]
    fn an_empty_folder_has_no_router() {
        let l = Layout {
            root: temp("empty"),
        };
        let i = Installed::scan(&l, &manifest());
        assert!(!i.can_route());
        assert_eq!(i.line(&spec(Child::SmallRouter, Placement::Cpu)), None);
    }

    #[test]
    fn a_truncated_model_does_not_count() {
        let (l, m) = (
            Layout {
                root: temp("short"),
            },
            manifest(),
        );
        put_build(&l, &m, Build::Cpu);
        put_model(&l, "small.gguf", 1);
        assert!(!Installed::scan(&l, &m).can_route());
        put_model(&l, "small.gguf", 2);
        assert!(Installed::scan(&l, &m).can_route());
    }

    #[test]
    fn a_model_without_a_build_cannot_run() {
        let (l, m) = (
            Layout {
                root: temp("nobuild"),
            },
            manifest(),
        );
        put_model(&l, "router.gguf", 3);
        put_model(&l, "small.gguf", 2);
        assert!(Installed::scan(&l, &m).components().is_empty());
    }

    #[test]
    fn the_big_router_needs_a_gpu_build_and_the_small_one_does_not() {
        let (l, m) = (
            Layout {
                root: temp("builds"),
            },
            manifest(),
        );
        put_model(&l, "router.gguf", 3);
        put_model(&l, "small.gguf", 2);
        put_build(&l, &m, Build::Cpu);
        let i = Installed::scan(&l, &m);
        assert_eq!(i.components(), [Component::SmallRouter].into());
        assert_eq!(i.line(&spec(Child::SmallRouter, Placement::Gpu)), None);
        assert!(i.line(&spec(Child::SmallRouter, Placement::Cpu)).is_some());
        put_build(&l, &m, Build::Cuda);
        let i = Installed::scan(&l, &m);
        assert_eq!(
            i.components(),
            [Component::Router, Component::SmallRouter].into()
        );
        let line = i.line(&spec(Child::Router, Placement::Gpu)).unwrap();
        assert!(line.args.iter().any(|a| a == "CUDA0"));
        assert_eq!(i.backend(Placement::Gpu), Backend::Cuda);
        assert_eq!(i.backend(Placement::Cpu), Backend::Cpu);
    }

    #[test]
    fn a_build_from_an_older_pin_does_not_count() {
        let (l, mut m) = (Layout { root: temp("pin") }, manifest());
        put_build(&l, &m, Build::Cpu);
        assert!(build_ready(&l, &m, Build::Cpu));
        m.cpu[0].sha256 = "new".into();
        assert!(!build_ready(&l, &m, Build::Cpu));
    }

    #[test]
    fn the_merged_router_takes_over_once_it_is_there() {
        let (l, mut m) = (
            Layout {
                root: temp("merged"),
            },
            manifest(),
        );
        put_build(&l, &m, Build::Cuda);
        put_model(&l, "router.gguf", 3);
        m.merged_router = Some(Pinned {
            file: "merged.gguf".into(),
            url: String::new(),
            sha256: "h".into(),
            size: 4,
        });
        let i = Installed::scan(&l, &m);
        assert!(!i.merged);
        assert_eq!(i.router, Some(l.model("router.gguf")));
        put_model(&l, "merged.gguf", 4);
        let i = Installed::scan(&l, &m);
        assert!(i.merged);
        assert_eq!(i.router, Some(l.model("merged.gguf")));
    }

    fn adapter(name: &str, vram: u64, discrete: bool) -> Adapter {
        Adapter {
            luid: 0,
            name: name.into(),
            vram,
            discrete,
        }
    }

    #[test]
    fn the_adapter_decides_the_builds() {
        assert_eq!(builds_for(&[]), [Build::Cpu]);
        assert_eq!(builds_for(&[adapter("Intel UHD", 1, false)]), [Build::Cpu]);
        assert_eq!(
            builds_for(&[
                adapter("AMD Radeon", 8, true),
                adapter("NVIDIA GeForce RTX 3060", 6, true)
            ]),
            [Build::Cpu, Build::Vulkan]
        );
        assert_eq!(
            builds_for(&[adapter("NVIDIA GeForce RTX 3060", 6, true)]),
            [Build::Cpu, Build::Cuda]
        );
    }
}
