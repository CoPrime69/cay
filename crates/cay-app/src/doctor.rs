//! `cay doctor`: says what the model path has on this PC, and with `--fetch-models` downloads what is
//! missing, listing it first (docs/architecture.md, "Model files").

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

use cay_platform::{Adapter, Crypto};

use crate::fetch::{self, Client, FetchError};
use crate::install::{
    Build, Layout, Manifest, Pinned, Verified, build_intact, build_ready, builds_for, mark_build,
    own_folder, whole,
};

const NO_MERGED: &str = "Note: the fine-tuned router isn't ready yet, so Cay uses the unmodified \
router. Commands the rules don't know may route less well, and a later run fetches the fine-tuned \
one.";

const CUDA_NOTICE: &str = "The CUDA build includes NVIDIA software (the CUDA runtime and cuBLAS) under \
NVIDIA's CUDA EULA, fetched from llama.cpp's own release.";

/// What this PC gets besides the small router and the CPU build, which every PC needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picks {
    /// The bigger router and the build that runs it on the graphics card.
    pub graphics: bool,
    pub speech: bool,
}

impl Picks {
    /// Speech asks for a usable GPU for now; typing and the rules never need it.
    pub fn recommended(adapters: &[Adapter]) -> Picks {
        let gpu = builds_for(adapters).len() > 1;
        Picks {
            graphics: gpu,
            speech: gpu,
        }
    }
}

/// One thing to bring in.
enum Item<'m> {
    Model(&'m Pinned),
    Build(Build, &'m [Pinned]),
}

impl Item<'_> {
    fn size(&self) -> u64 {
        match self {
            Item::Model(p) => p.size,
            Item::Build(_, zips) => zips.iter().map(|z| z.size).sum(),
        }
    }

    fn name(&self) -> String {
        match self {
            Item::Model(p) => p.file.clone(),
            Item::Build(b, _) => format!("llama.cpp build ({})", b.folder()),
        }
    }

    /// Whether it is here and passes its hashes, so "installed" means what a child's start will find.
    fn present(
        &self,
        layout: &Layout,
        manifest: &Manifest,
        crypto: &dyn Crypto,
        seen: &mut Verified,
    ) -> bool {
        match self {
            Item::Model(p) => seen.file(crypto, &layout.model(&p.file), &p.sha256),
            Item::Build(b, _) => build_intact(layout, manifest, *b, crypto, seen),
        }
    }

    /// Downloads it; `at` hears the bytes of the file at hand.
    fn bring(
        &self,
        client: &Client,
        crypto: &dyn Crypto,
        layout: &Layout,
        manifest: &Manifest,
        at: &mut dyn FnMut(&Pinned, u64),
    ) -> Result<(), FetchError> {
        match self {
            Item::Model(p) => {
                let dest = layout.model(&p.file);
                fetch::fetch(client, crypto, p, &dest, &mut |n| at(p, n))
            }
            Item::Build(b, zips) => get_build(client, crypto, layout, manifest, *b, zips, at),
        }
    }

    /// The same by size and marker alone, which is quick.
    fn here(&self, layout: &Layout, manifest: &Manifest) -> bool {
        match self {
            Item::Model(p) => whole(&layout.model(&p.file), p.size),
            Item::Build(b, _) => build_ready(layout, manifest, *b),
        }
    }

    fn source(&self) -> String {
        let url = match self {
            Item::Model(p) => p.url.as_str(),
            Item::Build(_, zips) => zips.first().map_or("", |z| z.url.as_str()),
        };
        url.split("://")
            .nth(1)
            .and_then(|r| r.split('/').next())
            .unwrap_or_default()
            .to_string()
    }
}

/// What this PC needs, in the order it is fetched: the build first, so a small download tells early
/// if the network or a host is wrong.
fn wanted<'m>(manifest: &'m Manifest, adapters: &[Adapter], picks: Picks) -> Vec<Item<'m>> {
    let mut builds = builds_for(adapters);
    if !picks.graphics {
        builds.truncate(1);
    }
    let mut items: Vec<Item> = builds
        .iter()
        .map(|&b| Item::Build(b, manifest.zips(b)))
        .collect();
    // The CPU router is needed on every PC, for a busy GPU; the big router only where a GPU can hold it.
    items.push(Item::Model(&manifest.small_router));
    if builds.len() > 1 {
        items.push(Item::Model(manifest.best_router()));
        // With every model on the CPU, the voice as well would take more memory than Cay may (est.).
        items.extend(
            manifest
                .speech
                .iter()
                .flat_map(|s| &s.voice)
                .map(Item::Model),
        );
    }
    if let Some(s) = manifest.speech.as_ref().filter(|_| picks.speech) {
        items.push(Item::Model(&s.srota));
        items.push(Item::Model(&s.mmproj));
    }
    // Small, and cloud speech needs it too: OpenAI often writes Hinglish in Devanagari.
    let xlit = manifest.speech.iter().flat_map(|s| &s.xlit);
    items.extend(xlit.map(Item::Model));
    items
}

/// Bytes to download for these picks, by sizes alone.
pub fn missing(layout: &Layout, manifest: &Manifest, adapters: &[Adapter], picks: Picks) -> u64 {
    let items = wanted(manifest, adapters, picks);
    let gone = items.iter().filter(|i| !i.here(layout, manifest));
    gone.map(Item::size).sum()
}

/// Brings in everything these picks need and this PC lacks. `at` hears the bytes here and in all, and
/// the rest still arrive when one file fails. The error names the first that did.
pub fn fetch_missing(
    client: &Client,
    crypto: &dyn Crypto,
    layout: &Layout,
    manifest: &Manifest,
    adapters: &[Adapter],
    picks: Picks,
    at: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let mut seen = Verified::default();
    let mut items = wanted(manifest, adapters, picks);
    items.retain(|i| !i.present(layout, manifest, crypto, &mut seen));
    let all = items.iter().map(Item::size).sum();
    let mut before = 0;
    let mut failed = None;
    for item in &items {
        // A build's zips count on from one another.
        let (mut zip, mut earlier) = (None, 0);
        let done = item.bring(client, crypto, layout, manifest, &mut |pin, n| {
            if let Some((file, size)) = zip.replace((pin.file.clone(), pin.size))
                && file != pin.file
            {
                earlier += size;
            }
            at(before + earlier + n, all);
        });
        if let Err(e) = done {
            failed.get_or_insert(format!("{}: {e}", item.name()));
        }
        before += item.size();
    }
    failed.map_or(Ok(()), Err)
}

fn gib(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / 1_000_000_000.0)
}

/// Lists what the model path needs and what is there. Returns whether anything is missing.
fn list(
    out: &mut dyn Write,
    layout: &Layout,
    manifest: &Manifest,
    items: &[Item],
    crypto: &dyn Crypto,
    seen: &mut Verified,
) -> io::Result<bool> {
    writeln!(out, "Cay's data folder: {}", layout.root.display())?;
    let mut missing = 0;
    for item in items {
        let present = item.present(layout, manifest, crypto, seen);
        let state = if present { "installed" } else { "missing" };
        writeln!(
            out,
            "  {:<9} {:<45} {:>8}  from {}",
            state,
            item.name(),
            gib(item.size()),
            item.source()
        )?;
        if !present {
            missing += item.size();
        }
    }
    if manifest.merged_router.is_none() {
        writeln!(out, "{NO_MERGED}")?;
    }
    if items
        .iter()
        .any(|i| matches!(i, Item::Build(Build::Cuda, _)))
    {
        writeln!(out, "{CUDA_NOTICE}")?;
    }
    if missing > 0 {
        writeln!(out, "To fetch: {}", gib(missing))?;
    }
    Ok(missing > 0)
}

/// `cay doctor`: the list, and with `fetch` a client to bring in what is missing. Returns whether the
/// model path is whole.
pub fn run(
    out: &mut dyn Write,
    layout: &Layout,
    manifest: &Manifest,
    adapters: &[Adapter],
    crypto: &dyn Crypto,
    fetch: Option<&Client>,
) -> io::Result<bool> {
    let items = wanted(manifest, adapters, Picks::recommended(adapters));
    let mut seen = Verified::default();
    let missing = list(out, layout, manifest, &items, crypto, &mut seen)?;
    if !missing {
        writeln!(out, "Everything the model path needs is here.")?;
        return Ok(true);
    }
    let Some(client) = fetch else {
        writeln!(out, "Run `cay doctor --fetch-models` to download it.")?;
        return Ok(false);
    };
    let mut whole_set = true;
    for item in &items {
        if item.present(layout, manifest, crypto, &mut seen) {
            continue;
        }
        writeln!(out, "Fetching {}", item.name())?;
        let mut shown = 0;
        let done = item.bring(client, crypto, layout, manifest, &mut |pin, at| {
            if at < shown * REPORT_EVERY {
                shown = 0;
            }
            if at / REPORT_EVERY > shown {
                shown = at / REPORT_EVERY;
                // Progress that can't be written doesn't stop the download.
                let _ = writeln!(out, "  {} of {}", gib(at), gib(pin.size));
            }
        });
        if let Err(e) = done {
            writeln!(out, "Couldn't fetch {}: {e}", item.name())?;
            whole_set = false;
        }
    }
    writeln!(
        out,
        "{}",
        if whole_set {
            "Done. Rule commands and model routing are ready."
        } else {
            "Not everything arrived. Run this again to resume; rule commands still work."
        }
    )?;
    Ok(whole_set)
}

const REPORT_EVERY: u64 = 100_000_000;

/// Downloads a build's zips, unpacks them beside each other in a temporary folder, records its files
/// and only then gives it the build's name, so a build is either whole or absent. The zips go once it
/// is whole.
fn get_build(
    client: &Client,
    crypto: &dyn Crypto,
    layout: &Layout,
    manifest: &Manifest,
    build: Build,
    zips: &[Pinned],
    at: &mut dyn FnMut(&Pinned, u64),
) -> Result<(), FetchError> {
    let mut paths = Vec::new();
    for z in zips {
        let dest = layout.download(&z.file);
        fetch::fetch(client, crypto, z, &dest, &mut |n| at(z, n))?;
        paths.push(dest);
    }
    let dir = layout.build_dir(build);
    let mut unpacking = dir.as_os_str().to_owned();
    unpacking.push(".unpacking");
    let unpacking = Path::new(&unpacking);
    if unpacking.exists() {
        fs::remove_dir_all(unpacking)?;
    }
    fs::create_dir_all(unpacking)?;
    for zip in &paths {
        unzip(zip, unpacking)?;
    }
    if !unpacking.join("llama-server.exe").is_file() {
        return Err(io::Error::other("the build has no llama-server.exe").into());
    }
    add_runtime(&own_folder(), unpacking)?;
    mark_build(unpacking, manifest, build, crypto)?;
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::rename(unpacking, &dir)?;
    for zip in &paths {
        fs::remove_file(zip)?;
    }
    Ok(())
}

/// The Visual C++ runtime, which llama.cpp's zips need and don't carry. It ships beside `cay.exe`.
const RUNTIME: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/// Puts the runtime next to the build, where Windows looks for it first. A build of Cay from source has
/// none beside it and counts on the one in System32.
fn add_runtime(from: &Path, into: &Path) -> io::Result<()> {
    for name in RUNTIME {
        let dll = from.join(name);
        if dll.is_file() {
            fs::copy(dll, into.join(name))?;
        }
    }
    Ok(())
}

/// Windows has carried `tar` since 2018 and it reads zips. The zip's hash has already passed, and tar
/// refuses a path that climbs out of the folder.
fn unzip(zip: &Path, into: &Path) -> io::Result<()> {
    let status = tar().arg("-xf").arg(zip).arg("-C").arg(into).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "couldn't unpack {}",
            zip.display()
        )))
    }
}

/// The system's own `tar`, by its full path, never one from the current folder or `PATH`.
#[cfg(windows)]
fn tar() -> Command {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let system = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let mut c = Command::new(Path::new(&system).join("System32").join("tar.exe"));
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(not(windows))]
fn tar() -> Command {
    Command::new("tar")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::env;
    use std::path::PathBuf;

    use cay_platform::fakes;

    use super::*;
    use crate::fetch::Hosts;
    use crate::fetch::testserver::{Serve, serve};
    use crate::install::{Installed, whole};

    pub(crate) fn temp(name: &str) -> PathBuf {
        let d = env::temp_dir().join(format!("cay-doctor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn crypto() -> fakes::FakeCrypto {
        fakes::platform().1.crypto
    }

    fn hex_of(bytes: &[u8]) -> String {
        let hash = crypto().sha256(&mut &bytes[..]).unwrap();
        hash.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) fn pin(port: u16, file: &str, bytes: &[u8]) -> Pinned {
        Pinned {
            file: file.into(),
            url: format!("http://127.0.0.1:{port}/{file}"),
            sha256: hex_of(bytes),
            size: bytes.len() as u64,
        }
    }

    fn nvidia() -> Vec<Adapter> {
        vec![Adapter {
            luid: 1,
            name: "NVIDIA GeForce RTX 3060".into(),
            vram: 6 << 30,
            discrete: true,
        }]
    }

    /// A zip holding a `llama-server.exe`, made with the same `tar` the doctor unpacks with.
    #[cfg(windows)]
    pub(crate) fn zip_with_server(dir: &Path, name: &str) -> Vec<u8> {
        let src = dir.join(format!("{name}-src"));
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("llama-server.exe"), name).unwrap();
        let zip = dir.join(format!("{name}.zip"));
        let ok = tar()
            .arg("-a")
            .arg("-cf")
            .arg(&zip)
            .arg("-C")
            .arg(&src)
            .arg("llama-server.exe")
            .status()
            .unwrap();
        assert!(ok.success());
        fs::read(zip).unwrap()
    }

    fn listed(layout: &Layout, manifest: &Manifest, adapters: &[Adapter]) -> String {
        let mut out = Vec::new();
        let whole = run(&mut out, layout, manifest, adapters, &crypto(), None).unwrap();
        assert!(!whole);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn it_lists_each_file_and_the_total_before_fetching_anything() {
        let root = temp("list");
        let text = listed(&Layout { root }, &Manifest::shipped(), &nvidia());
        assert!(text.contains("cay-router-1.7b-Q4_K_M.gguf"), "{text}");
        assert!(text.contains("cay-router-0.6b-Q4_K_M.gguf"), "{text}");
        assert!(text.contains("llama.cpp build (cuda)"), "{text}");
        assert!(text.contains("llama.cpp build (cpu)"), "{text}");
        assert!(text.contains("from huggingface.co"), "{text}");
        assert!(text.contains("from github.com"), "{text}");
        assert!(text.contains("To fetch: 3.14 GB"), "{text}");
        assert!(text.contains("NVIDIA's CUDA EULA"), "{text}");
    }

    #[test]
    fn a_build_gets_the_runtime_that_ships_with_cay() {
        let (from, into) = (temp("runtime-from"), temp("runtime-into"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&into).unwrap();
        add_runtime(&from, &into).unwrap();
        assert_eq!(fs::read_dir(&into).unwrap().count(), 0);
        for name in RUNTIME {
            fs::write(from.join(name), name).unwrap();
        }
        add_runtime(&from, &into).unwrap();
        for name in RUNTIME {
            assert_eq!(fs::read_to_string(into.join(name)).unwrap(), name);
        }
    }

    #[test]
    fn a_pc_without_a_gpu_gets_only_the_small_router_and_the_cpu_build() {
        let root = temp("cpuonly");
        let text = listed(&Layout { root }, &Manifest::shipped(), &[]);
        assert!(!text.contains("1.7b"), "{text}");
        assert!(!text.contains("cuda"), "{text}");
        assert!(!text.contains("EULA"), "{text}");
        assert!(text.contains("0.6b"), "{text}");
    }

    #[test]
    fn a_usable_gpu_also_gets_speech_and_a_pc_without_one_does_not() {
        let m = Manifest::shipped();
        let text = listed(
            &Layout {
                root: temp("speech"),
            },
            &m,
            &nvidia(),
        );
        assert!(text.contains("srota-0.6b-hinglish"), "{text}");
        assert!(text.contains("mmproj-srota"), "{text}");
        assert!(text.contains("indicxlit-encoder.onnx"), "{text}");
        let text = listed(
            &Layout {
                root: temp("no-speech"),
            },
            &m,
            &[],
        );
        assert!(!text.contains("srota"), "{text}");
        assert!(
            text.contains("indicxlit-encoder.onnx"),
            "for cloud speech: {text}"
        );
    }

    #[test]
    fn it_notes_the_unmodified_router_until_the_merged_one_is_pinned() {
        let root = temp("note");
        let mut m = Manifest::shipped();
        m.merged_router = None;
        assert!(listed(&Layout { root: root.clone() }, &m, &nvidia()).contains("unmodified"));
        m.merged_router = Some(Pinned {
            file: "merged.gguf".into(),
            url: "https://huggingface.co/x/merged.gguf".into(),
            sha256: "00".into(),
            size: 5,
        });
        let text = listed(&Layout { root }, &m, &nvidia());
        assert!(!text.contains("unmodified"), "{text}");
        assert!(text.contains("merged.gguf"), "{text}");
        assert!(!text.contains("Qwen3-1.7B"), "{text}");
    }

    #[test]
    #[cfg(windows)]
    fn a_fetch_brings_the_whole_set_and_cay_can_then_route() {
        let root = temp("fetch");
        let zips = temp("fetch-zips");
        let zip = zip_with_server(&zips, "cpu");
        let small = vec![7u8; 4000];
        // One server per file, since each answers with one body.
        let (zip_s, small_s) = (
            serve(zip.clone(), vec![Serve::CutAfter(100), Serve::Honest]),
            serve(small.clone(), vec![Serve::Honest]),
        );
        let m = Manifest {
            router: pin(1, "router.gguf", b"unused"),
            small_router: pin(small_s.port, "small.gguf", &small),
            merged_router: None,
            speech: None,
            cpu: vec![pin(zip_s.port, "cpu.zip", &zip)],
            cuda: vec![],
            vulkan: vec![],
        };
        let layout = Layout { root };
        let mut out = Vec::new();
        // No adapter, so the CPU build and the small router are the whole set.
        let client = Client::new(Hosts::local());
        assert!(run(&mut out, &layout, &m, &[], &crypto(), Some(&client)).unwrap());
        let text = String::from_utf8(out).unwrap();
        // The list comes before the first download.
        assert!(
            text.find("To fetch").unwrap() < text.find("Fetching").unwrap(),
            "{text}"
        );
        let installed = Installed::scan(&layout, &m);
        assert!(installed.can_route());
        assert!(!layout.download("cpu.zip").exists(), "the zip went");
        assert!(
            layout
                .build_dir(Build::Cpu)
                .join("llama-server.exe")
                .is_file()
        );
        assert_eq!(fs::read(layout.model("small.gguf")).unwrap(), small);
        // A second run finds everything and makes no request.
        let before = zip_s.requests.lock().unwrap().len();
        let mut out = Vec::new();
        assert!(run(&mut out, &layout, &m, &[], &crypto(), Some(&client)).unwrap());
        assert_eq!(zip_s.requests.lock().unwrap().len(), before);
    }

    #[test]
    fn progress_only_grows_and_counts_every_zip_once() {
        let root = temp("progress");
        let (a, b, small) = (vec![1u8; 3000], vec![2u8; 5000], vec![7u8; 2000]);
        let serve_one = |bytes: &Vec<u8>| serve(bytes.clone(), vec![Serve::Honest]);
        let (a_s, b_s, small_s) = (serve_one(&a), serve_one(&b), serve_one(&small));
        let m = Manifest {
            router: pin(1, "router.gguf", b"unused"),
            small_router: pin(small_s.port, "small.gguf", &small),
            merged_router: None,
            speech: None,
            cpu: vec![pin(a_s.port, "a.zip", &a), pin(b_s.port, "b.zip", &b)],
            cuda: vec![],
            vulkan: vec![],
        };
        let layout = Layout { root };
        assert_eq!(missing(&layout, &m, &[], Picks::default()), 10_000);
        let mut seen = Vec::new();
        let done = fetch_missing(
            &Client::new(Hosts::local()),
            &crypto(),
            &layout,
            &m,
            &[],
            Picks::default(),
            &mut |got, all| seen.push((got, all)),
        );
        // They aren't zips, so the build fails, is named, and the model still arrives.
        assert!(done.unwrap_err().contains("llama.cpp build (cpu)"));
        assert!(seen.is_sorted() && seen.iter().all(|(got, all)| got <= all));
        assert!(seen.contains(&(8000, 10_000)), "{seen:?}");
        assert_eq!(seen.last(), Some(&(10_000, 10_000)));
        assert_eq!(missing(&layout, &m, &[], Picks::default()), 8000);
    }

    #[test]
    fn a_model_of_the_right_size_with_the_wrong_bytes_is_missing_and_a_fetch_replaces_it() {
        let root = temp("corrupt");
        let small = vec![7u8; 400];
        let s = serve(small.clone(), vec![Serve::Honest]);
        let m = Manifest {
            router: pin(1, "router.gguf", b"unused"),
            small_router: pin(s.port, "small.gguf", &small),
            merged_router: None,
            speech: None,
            cpu: vec![],
            vulkan: vec![],
            cuda: vec![],
        };
        let layout = Layout { root };
        fs::create_dir_all(layout.root.join("models")).unwrap();
        fs::write(layout.model("small.gguf"), vec![8u8; 400]).unwrap();
        let mut out = Vec::new();
        let client = Client::new(Hosts::local());
        // The CPU build, with no zips, can't be whole here, so this is about the model alone.
        let _ = run(&mut out, &layout, &m, &[], &crypto(), Some(&client));
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("missing   small.gguf"), "{text}");
        assert_eq!(fs::read(layout.model("small.gguf")).unwrap(), small);
    }

    #[test]
    #[cfg(windows)]
    fn a_build_with_no_server_is_not_done_and_leaves_the_old_one() {
        let root = temp("noserver");
        let zips = temp("noserver-zips");
        let src = zips.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("readme.txt"), "no server here").unwrap();
        let zip = zips.join("x.zip");
        let ok = tar()
            .arg("-a")
            .arg("-cf")
            .arg(&zip)
            .arg("-C")
            .arg(&src)
            .arg("readme.txt")
            .status()
            .unwrap();
        assert!(ok.success());
        let bytes = fs::read(zip).unwrap();
        let small = vec![7u8; 40];
        let (zip_s, small_s) = (
            serve(bytes.clone(), vec![Serve::Honest]),
            serve(small.clone(), vec![Serve::Honest]),
        );
        let m = Manifest {
            router: pin(1, "router.gguf", b"unused"),
            small_router: pin(small_s.port, "small.gguf", &small),
            merged_router: None,
            speech: None,
            cpu: vec![pin(zip_s.port, "cpu.zip", &bytes)],
            cuda: vec![],
            vulkan: vec![],
        };
        let layout = Layout { root };
        fs::create_dir_all(layout.build_dir(Build::Cpu)).unwrap();
        fs::write(layout.build_dir(Build::Cpu).join("old.txt"), "old").unwrap();
        let mut out = Vec::new();
        let client = Client::new(Hosts::local());
        assert!(!run(&mut out, &layout, &m, &[], &crypto(), Some(&client)).unwrap());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("no llama-server.exe"), "{text}");
        assert!(!text.contains("Done."), "{text}");
        assert!(layout.build_dir(Build::Cpu).join("old.txt").is_file());
    }

    #[test]
    fn a_failed_file_is_reported_and_the_rest_still_arrive() {
        let root = temp("partial");
        let small = vec![7u8; 400];
        let gone = serve(vec![0u8; 1], vec![Serve::Status(404)]);
        let good = serve(small.clone(), vec![Serve::Honest]);
        let m = Manifest {
            router: pin(1, "router.gguf", b"unused"),
            small_router: pin(good.port, "small.gguf", &small),
            merged_router: None,
            speech: None,
            cpu: vec![pin(gone.port, "cpu.zip", b"x")],
            cuda: vec![],
            vulkan: vec![],
        };
        let layout = Layout { root };
        let mut out = Vec::new();
        let client = Client::new(Hosts::local());
        assert!(!run(&mut out, &layout, &m, &[], &crypto(), Some(&client)).unwrap());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("isn't published"), "{text}");
        assert!(text.contains("Run this again"), "{text}");
        assert!(whole(&layout.model("small.gguf"), 400));
    }
}
