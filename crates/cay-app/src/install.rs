//! What Cay's model path needs on disk: the pinned download list, where each file goes and what is
//! there now (docs/architecture.md, "Model files"). A file reaches its final name only after its hash
//! passed, so a scan at each command only stats files; a child starts only once its files pass their
//! hashes again.

use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cay_core::model::{Child, ChildSpec, Component, Placement, ServerFiles, server_line};
use cay_platform::{Adapter, Crypto, LaunchSpec};
use cay_skill_api::plan::Backend;

use crate::fetch::hex;

/// A build's marker file, inside its folder: its zips' hashes, a blank line, then one line per unpacked
/// file, `<sha256> <path from the folder>`.
const MARKER: &str = ".pinned";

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
    /// Qwen3-0.6B with the fine-tune merged in, so it reads the trained prefix.
    pub small_router: Pinned,
    /// The router with the fine-tune merged in. `None` until it is built and published; while it is
    /// `None` the unmodified router is fetched and used.
    pub merged_router: Option<Pinned>,
    /// Srota and IndicXlit, which only work together.
    pub speech: Option<SpeechPins>,
    pub cpu: Vec<Pinned>,
    pub cuda: Vec<Pinned>,
    pub vulkan: Vec<Pinned>,
}

/// What push-to-talk needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechPins {
    pub srota: Pinned,
    /// Srota's audio encoder.
    pub mmproj: Pinned,
    pub xlit: [Pinned; 3],
    /// What Cay speaks with. Without it, the PC's own voice does.
    pub voice: [Pinned; 4],
}

const MODELS: &str = "https://huggingface.co/cay-ai/cay/resolve/main";
const LLAMA: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b11714";

/// The voice's model as its makers published it, at one revision.
const KITTEN: &str = "https://huggingface.co/KittenML/kitten-tts-2-mini/resolve/\
8e89ae2a718ee4bb893c67d67657e520e6112faf";
/// Its folder in the models folder.
const VOICE: &str = "kitten-tts-2-mini";

/// One of the voice's files, all of which go in one folder.
fn voice_pin(path: &str, sha256: &str, size: u64) -> Pinned {
    let name = path.rsplit('/').next().unwrap_or(path);
    Pinned {
        file: format!("{VOICE}/{name}"),
        ..pinned(KITTEN, path, sha256, size)
    }
}

/// An IndicXlit file: in its own folder in the repo, under one flat name in the models folder.
fn xlit_pin(name: &str, sha256: &str, size: u64) -> Pinned {
    Pinned {
        file: format!("indicxlit-{name}"),
        url: format!("{MODELS}/indicxlit/{name}"),
        sha256: sha256.into(),
        size,
    }
}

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
                "cay-router-0.6b-Q4_K_M.gguf",
                "c3f4ac0c7ef5211be0c28d87e74defa6ad47169dee9522469983070df7b4e7b1",
                396_704_576,
            ),
            merged_router: Some(pinned(
                MODELS,
                "cay-router-1.7b-Q4_K_M.gguf",
                "ccfcf384c3950f4a1f8b03d787640543f25496acadf16410b2199e1a050e4a70",
                1_107_408_704,
            )),
            speech: Some(SpeechPins {
                srota: pinned(
                    MODELS,
                    "srota-0.6b-hinglish-188ae2b6-Q8_0.gguf",
                    "ca18ec8f0dd9583307da3ac06170fa67e222778b7525ebacdb27f5180f07843f",
                    639_444_000,
                ),
                mmproj: pinned(
                    MODELS,
                    "mmproj-srota-0.6b-hinglish-188ae2b6-Q8_0.gguf",
                    "ba1c70e3a96620e834d18618c8adc78486439f304a14ebad40ab5b0a53f281a2",
                    214_393_536,
                ),
                xlit: [
                    xlit_pin(
                        "encoder.onnx",
                        "33253fbdf96d7b48427a58fcbce87f6d729f95b155019b3189d31cd80decc002",
                        5_185_884,
                    ),
                    xlit_pin(
                        "decoder.onnx",
                        "b9dd0c2e03c7ea5d148171560980dc16c219f5d4cccab1a5d7ae2023bca699e9",
                        6_769_324,
                    ),
                    xlit_pin(
                        "vocab.json",
                        "660e59922425047f6fe4e7f68b546fd8e8fa45a7fc56ee24a767ab4a66fcae04",
                        10_065,
                    ),
                ],
                voice: [
                    voice_pin(
                        "kitten_tts_2_mini.onnx",
                        "fa821c1cdd8f7fbfdbd5d1cae0a767673871d62696b85af7db059a9bd26b42d2",
                        82_711_386,
                    ),
                    voice_pin(
                        "voices_en.npz",
                        "5c18573d075f53f6f218c2056dfc84ad10e976e81e23d55e5a7a6adc6e9135a4",
                        5_747_328,
                    ),
                    voice_pin(
                        "voices_hi.npz",
                        "ce6d14445f10b16347daa9385f411d87f8cc73d989f5467c0fd975abdf906329",
                        2_089_954,
                    ),
                    voice_pin(
                        "g2p/cmu_misaki_us.json",
                        "ae564e1a76df3501058a5ec99d135d016759c9475042fb6c3811374daee1ef04",
                        3_418_388,
                    ),
                ],
            }),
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
    pub(crate) fn build_marker(&self, build: Build) -> String {
        self.zips(build)
            .iter()
            .map(|z| z.sha256.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The adapter Cay would run its models on.
pub fn best_gpu(adapters: &[Adapter]) -> Option<&Adapter> {
    let discrete = adapters.iter().filter(|a| a.discrete);
    discrete.max_by_key(|a| a.vram)
}

/// The builds for this PC's adapters: always the CPU one, plus CUDA on NVIDIA or Vulkan on another
/// discrete GPU.
pub fn builds_for(adapters: &[Adapter]) -> Vec<Build> {
    let mut builds = vec![Build::Cpu];
    match best_gpu(adapters) {
        Some(a) if a.name.to_lowercase().contains("nvidia") => builds.push(Build::Cuda),
        Some(_) => builds.push(Build::Vulkan),
        None => {}
    }
    builds
}

/// The folder `cay.exe` runs from; empty, which trusts nothing, if the OS won't say.
pub fn own_folder() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned))
        .unwrap_or_default()
}

/// Cay's data folder and what lives in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub root: PathBuf,
}

impl Layout {
    /// `%LOCALAPPDATA%\Cay`, or the folder the command line named. Only a full path counts: a child's
    /// program lives under it, and the current folder must never decide which one starts.
    pub fn resolve(data_dir: Option<PathBuf>) -> Option<Layout> {
        let root = data_dir.or_else(|| {
            env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(|v| PathBuf::from(v).join("Cay"))
        })?;
        root.is_absolute().then_some(Layout { root })
    }

    pub fn model(&self, file: &str) -> PathBuf {
        self.root.join("models").join(file)
    }

    pub fn build_dir(&self, build: Build) -> PathBuf {
        self.root.join("llama").join(build.folder())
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

/// The file lines of a build's marker, if it was made from these pins.
fn recorded(layout: &Layout, manifest: &Manifest, build: Build) -> Option<String> {
    let marker = fs::read_to_string(layout.build_dir(build).join(MARKER)).ok()?;
    let (zips, files) = marker.split_once("\n\n")?;
    (zips == manifest.build_marker(build)).then(|| files.to_string())
}

/// Whether a build is unpacked and its pins still match. Stats only: [`build_intact`] reads the files.
pub fn build_ready(layout: &Layout, manifest: &Manifest, build: Build) -> bool {
    recorded(layout, manifest, build).is_some()
        && layout.build_dir(build).join("llama-server.exe").is_file()
}

/// Writes the marker into a folder just unpacked from zips whose hashes passed, recording every file.
pub fn mark_build(
    dir: &Path,
    manifest: &Manifest,
    build: Build,
    crypto: &dyn Crypto,
) -> io::Result<()> {
    let mut text = manifest.build_marker(build);
    text.push_str("\n\n");
    for file in files_under(dir)? {
        let hash = crypto
            .sha256(&mut File::open(dir.join(&file))?)
            .map_err(io::Error::other)?;
        let _ = writeln!(text, "{} {file}", hex(&hash));
    }
    fs::write(dir.join(MARKER), text)
}

/// Every file under a folder but its marker, as sorted paths from it with `/`. A link fails: no build
/// holds one, and a hash through it would say nothing about what runs.
fn files_under(dir: &Path) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut todo = vec![String::new()];
    while let Some(folder) = todo.pop() {
        for entry in fs::read_dir(dir.join(&folder))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if folder.is_empty() {
                name
            } else {
                format!("{folder}/{name}")
            };
            if kind.is_dir() {
                todo.push(path);
            } else if kind.is_file() {
                out.push(path);
            } else {
                return Err(io::Error::other("a link in a build"));
            }
        }
    }
    out.retain(|p| p != MARKER);
    out.sort();
    Ok(out)
}

/// The hashes taken so far this run. Reading a child's files takes seconds (docs/architecture.md, "Model
/// files"), so a file is read once, and again only when its size or time changes; every later start of a
/// child still looks.
#[derive(Default)]
pub struct Verified(HashMap<PathBuf, ((u64, Option<SystemTime>), String)>);

impl Verified {
    /// Whether a plain file has this hash.
    pub fn file(&mut self, crypto: &dyn Crypto, path: &Path, sha256: &str) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let stamp = (meta.len(), meta.modified().ok());
        if let Some((seen, hash)) = self.0.get(path)
            && *seen == stamp
        {
            return hash == sha256;
        }
        let Some(hash) = File::open(path)
            .ok()
            .and_then(|mut f| crypto.sha256(&mut f).ok())
        else {
            return false;
        };
        let hash = hex(&hash);
        let same = hash == sha256;
        self.0.insert(path.to_path_buf(), (stamp, hash));
        same
    }
}

/// Whether a build's folder holds what its marker recorded: no file changed, none gone, none added,
/// since a DLL dropped beside `llama-server.exe` would load into it.
pub fn build_intact(
    layout: &Layout,
    manifest: &Manifest,
    build: Build,
    crypto: &dyn Crypto,
    seen: &mut Verified,
) -> bool {
    let dir = layout.build_dir(build);
    let (Some(files), Ok(on_disk)) = (recorded(layout, manifest, build), files_under(&dir)) else {
        return false;
    };
    let Some(lines) = files
        .lines()
        .map(|l| l.split_once(' '))
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let exe = "llama-server.exe";
    on_disk.iter().any(|f| f == exe)
        && on_disk
            .iter()
            .map(String::as_str)
            .eq(lines.iter().map(|l| l.1))
        && lines
            .iter()
            .all(|(hash, file)| seen.file(crypto, &dir.join(file), hash))
}

/// What is on this PC now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installed {
    pub router: Option<PathBuf>,
    /// The router in use has the fine-tune merged in.
    pub merged: bool,
    pub small_router: Option<PathBuf>,
    /// Srota's model and audio encoder, when IndicXlit is there too.
    pub srota: Option<(PathBuf, PathBuf)>,
    /// Cay's own voice, all of it.
    pub voice: bool,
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
        let srota = manifest
            .speech
            .as_ref()
            .filter(|s| s.xlit.iter().all(|p| file(p).is_some()))
            .and_then(|s| Some((file(&s.srota)?, file(&s.mmproj)?)));
        let voice = manifest.speech.as_ref();
        let voice = voice.is_some_and(|s| s.voice.iter().all(|p| file(p).is_some()));
        let gpu_exe = [Build::Cuda, Build::Vulkan]
            .into_iter()
            .find_map(|b| exe(b).map(|e| (b, e)));
        Installed {
            merged: merged.is_some(),
            router: merged.or_else(|| file(&manifest.router)),
            small_router: file(&manifest.small_router),
            srota,
            voice,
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
        if self.srota.is_some() && (self.cpu_exe.is_some() || self.gpu_exe.is_some()) {
            out.insert(Component::Srota);
        }
        out
    }

    /// Whether any router can run; without one only rule commands work.
    pub fn can_route(&self) -> bool {
        let c = self.components();
        c.contains(&Component::Router) || c.contains(&Component::SmallRouter)
    }

    /// The backend a child runs on, for the plan's source.
    pub fn backend(&self, on: Placement) -> Backend {
        match (on, &self.gpu_exe) {
            (Placement::Gpu, Some((b, _))) => b.backend(),
            _ => Backend::Cpu,
        }
    }

    /// The launch line of a child once its model and its build pass their hashes: Cay never runs an
    /// unverified file. `None`, a failed load, otherwise; `cay doctor` then lists it as missing.
    pub fn verified_line(
        &self,
        spec: &ChildSpec,
        layout: &Layout,
        manifest: &Manifest,
        crypto: &dyn Crypto,
        seen: &mut Verified,
    ) -> Option<LaunchSpec> {
        let pins = match spec.kind {
            Child::Router if self.merged => vec![manifest.merged_router.as_ref()?],
            Child::Router => vec![&manifest.router],
            Child::SmallRouter => vec![&manifest.small_router],
            Child::Srota => {
                let s = manifest.speech.as_ref()?;
                vec![&s.srota, &s.mmproj]
            }
            Child::Vision | Child::Stt => return None,
        };
        let build = match spec.on {
            Placement::Gpu => self.gpu_exe.as_ref()?.0,
            Placement::Cpu => Build::Cpu,
        };
        let intact = pins
            .iter()
            .all(|p| seen.file(crypto, &layout.model(&p.file), &p.sha256))
            && build_intact(layout, manifest, build, crypto, seen);
        if intact { self.line(spec) } else { None }
    }

    /// The speech worker's launch line once IndicXlit passes its hashes. `None`, a failed load, otherwise.
    pub fn stt_line(
        layout: &Layout,
        manifest: &Manifest,
        crypto: &dyn Crypto,
        seen: &mut Verified,
        exe: &Path,
    ) -> Option<LaunchSpec> {
        let pins = &manifest.speech.as_ref()?.xlit;
        pins.iter()
            .all(|p| seen.file(crypto, &layout.model(&p.file), &p.sha256))
            .then(|| LaunchSpec {
                exe: exe.to_path_buf(),
                args: vec!["--xlit".into(), layout.root.join("models").into_os_string()],
                ..LaunchSpec::default()
            })
    }

    /// The voice's launch line once its files pass their hashes. The speech worker's program holds it too.
    pub fn voice_line(
        layout: &Layout,
        manifest: &Manifest,
        crypto: &dyn Crypto,
        seen: &mut Verified,
        exe: &Path,
    ) -> Option<LaunchSpec> {
        let pins = &manifest.speech.as_ref()?.voice;
        pins.iter()
            .all(|p| seen.file(crypto, &layout.model(&p.file), &p.sha256))
            .then(|| LaunchSpec {
                exe: exe.to_path_buf(),
                args: vec!["--voice".into(), layout.model(VOICE).into_os_string()],
                ..LaunchSpec::default()
            })
    }

    /// The launch line of a child, or `None` when this PC cannot start it. It reads no file: Cay starts
    /// a child through [`Self::verified_line`].
    pub fn line(&self, spec: &ChildSpec) -> Option<LaunchSpec> {
        let (model, mmproj) = match spec.kind {
            Child::Router => (self.router.clone()?, None),
            Child::SmallRouter => (self.small_router.clone()?, None),
            Child::Srota => {
                let (model, mmproj) = self.srota.clone()?;
                (model, Some(mmproj))
            }
            // Vision arrives with its own path; the speech worker is no `llama-server`.
            Child::Vision | Child::Stt => return None,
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
                mmproj,
                slot_dir: Some(self.slots.clone()),
                device,
                cores: self.cores,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::{ProcPriority, fakes};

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
            speech: Some(SpeechPins {
                srota: p("srota.gguf", 4),
                mmproj: p("mmproj.gguf", 5),
                xlit: [p("x1", 1), p("x2", 1), p("x3", 1)],
                voice: ["v1", "v2", "v3", "v4"].map(|f| p(f, 1)),
            }),
            cpu: vec![p("cpu.zip", 1)],
            cuda: vec![p("cuda.zip", 1), p("rt.zip", 1)],
            vulkan: vec![p("vk.zip", 1)],
        }
    }

    fn crypto() -> fakes::FakeCrypto {
        fakes::platform().1.crypto
    }

    fn hash_of(bytes: &[u8]) -> String {
        hex(&crypto().sha256(&mut &bytes[..]).unwrap())
    }

    fn put_build(l: &Layout, m: &Manifest, b: Build) {
        fs::create_dir_all(l.build_dir(b)).unwrap();
        fs::write(l.build_dir(b).join("llama-server.exe"), "x").unwrap();
        mark_build(&l.build_dir(b), m, b, &crypto()).unwrap();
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

    /// A data folder whose small router and CPU build pass their hashes.
    fn intact(name: &str) -> (Layout, Manifest) {
        let l = Layout { root: temp(name) };
        let mut m = manifest();
        m.small_router.sha256 = hash_of(&[0, 0]);
        put_build(&l, &m, Build::Cpu);
        put_model(&l, "small.gguf", 2);
        (l, m)
    }

    fn line_of(l: &Layout, m: &Manifest, seen: &mut Verified) -> Option<LaunchSpec> {
        Installed::scan(l, m).verified_line(
            &spec(Child::SmallRouter, Placement::Cpu),
            l,
            m,
            &crypto(),
            seen,
        )
    }

    #[test]
    fn a_child_starts_only_when_its_files_pass_their_hashes() {
        let (l, m) = intact("hash-ok");
        assert!(line_of(&l, &m, &mut Verified::default()).is_some());
    }

    #[test]
    fn a_model_of_the_right_size_with_the_wrong_bytes_does_not_start() {
        let (l, m) = intact("hash-model");
        fs::write(l.model("small.gguf"), [9u8, 9]).unwrap();
        assert!(Installed::scan(&l, &m).can_route(), "a scan only stats");
        assert_eq!(line_of(&l, &m, &mut Verified::default()), None);
    }

    #[test]
    fn a_swapped_or_missing_build_file_does_not_start() {
        let (l, m) = intact("hash-exe");
        let dir = l.build_dir(Build::Cpu);
        fs::write(dir.join("llama-server.exe"), "y").unwrap();
        assert!(build_ready(&l, &m, Build::Cpu), "a stat sees nothing wrong");
        assert_eq!(line_of(&l, &m, &mut Verified::default()), None);

        let (l, m) = intact("hash-gone");
        fs::write(l.build_dir(Build::Cpu).join("ggml.dll"), "z").unwrap();
        mark_build(&l.build_dir(Build::Cpu), &m, Build::Cpu, &crypto()).unwrap();
        assert!(line_of(&l, &m, &mut Verified::default()).is_some());
        fs::remove_file(l.build_dir(Build::Cpu).join("ggml.dll")).unwrap();
        assert_eq!(line_of(&l, &m, &mut Verified::default()), None);
    }

    #[test]
    fn a_library_dropped_beside_the_program_does_not_start() {
        let (l, m) = intact("hash-extra");
        fs::write(l.build_dir(Build::Cpu).join("version.dll"), "evil").unwrap();
        assert_eq!(line_of(&l, &m, &mut Verified::default()), None);
    }

    #[test]
    fn a_marker_that_names_a_file_outside_the_build_does_not_start() {
        let (l, m) = intact("hash-climb");
        let marker = l.build_dir(Build::Cpu).join(MARKER);
        let text = fs::read_to_string(&marker).unwrap();
        fs::write(&marker, format!("{text}00 ../outside.dll\n")).unwrap();
        assert_eq!(line_of(&l, &m, &mut Verified::default()), None);
    }

    #[test]
    fn a_file_is_read_once_until_its_size_changes() {
        let (l, m) = intact("hash-once");
        let c = crypto();
        let path = l.model("small.gguf");
        let hash = m.small_router.sha256.clone();
        let mut seen = Verified::default();
        assert!(seen.file(&c, &path, &hash));
        c.log
            .fail_next("sha256", cay_platform::PlatformError::NotFound);
        assert!(seen.file(&c, &path, &hash), "the first answer stands");
        fs::write(&path, [0u8, 0, 0]).unwrap();
        assert!(!seen.file(&c, &path, &hash), "a changed file is read again");
    }

    /// A data folder with Srota, IndicXlit and a CPU build, whose hashes pass.
    fn with_speech(name: &str) -> (Layout, Manifest) {
        let l = Layout { root: temp(name) };
        let mut m = manifest();
        put_build(&l, &m, Build::Cpu);
        let s = m.speech.as_mut().unwrap();
        s.srota.sha256 = hash_of(&[0; 4]);
        s.mmproj.sha256 = hash_of(&[0; 5]);
        put_model(&l, "srota.gguf", 4);
        put_model(&l, "mmproj.gguf", 5);
        for x in ["x1", "x2", "x3"] {
            put_model(&l, x, 1);
        }
        (l, m)
    }

    #[test]
    fn srota_starts_with_its_audio_encoder_once_both_pass_their_hashes() {
        let (l, m) = with_speech("srota-ok");
        let i = Installed::scan(&l, &m);
        assert_eq!(i.components(), [Component::Srota].into());
        assert!(!i.can_route(), "speech alone routes nothing");
        let want = spec(Child::Srota, Placement::Cpu);
        let mut seen = Verified::default();
        let line = i
            .verified_line(&want, &l, &m, &crypto(), &mut seen)
            .unwrap();
        let at = line.args.iter().position(|a| a == "--mmproj").unwrap();
        assert_eq!(line.args[at + 1], l.model("mmproj.gguf").into_os_string());

        fs::write(l.model("mmproj.gguf"), [9u8; 5]).unwrap();
        let mut seen = Verified::default();
        assert_eq!(i.verified_line(&want, &l, &m, &crypto(), &mut seen), None);
    }

    #[test]
    fn the_worker_starts_only_when_indicxlit_passes_its_hashes() {
        let (l, mut m) = with_speech("stt-hash");
        let exe = Path::new("cay-stt.exe");
        let line =
            |m: &Manifest| Installed::stt_line(&l, m, &crypto(), &mut Verified::default(), exe);
        assert_eq!(line(&m), None);
        for (pin, name) in m
            .speech
            .as_mut()
            .unwrap()
            .xlit
            .iter_mut()
            .zip(["x1", "x2", "x3"])
        {
            pin.sha256 = hash_of(&[0]);
            assert_eq!(pin.file, name);
        }
        let got = line(&m).unwrap();
        assert_eq!(got.exe, exe);
        assert_eq!(got.args[1], l.root.join("models").into_os_string());
    }

    #[test]
    fn srota_does_not_count_without_romanising() {
        let (l, m) = with_speech("srota-noxlit");
        fs::remove_file(l.model("x2")).unwrap();
        assert!(Installed::scan(&l, &m).components().is_empty());
    }

    #[test]
    fn only_a_full_path_can_be_the_data_folder() {
        assert_eq!(Layout::resolve(Some("relative".into())), None);
        assert_eq!(Layout::resolve(Some("".into())), None);
        let full = env::temp_dir();
        assert_eq!(
            Layout::resolve(Some(full.clone())),
            Some(Layout { root: full })
        );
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
