//! The file skills on real files in a folder of the test's own.

use std::fs;
use std::ops::Deref;
use std::sync::atomic::{AtomicU32, Ordering};

use cay_platform::KnownFolder;
use cay_platform::disk::DiskFiles;
use cay_skill_api::args::ArgProvenance;
use cay_skill_api::ids::AliasId;

use super::*;
use crate::fs::Mkdir;
use crate::test_support::{World, args, said as by_user};

/// Desktop (with Projects), Documents and Downloads in a new folder, gone when the test ends.
struct Home {
    root: PathBuf,
    w: World,
}

impl Home {
    fn new() -> Home {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("cay-files-{}-{n}", std::process::id()));
        let mut w = World::new();
        w.platform.files = Box::new(DiskFiles::new(&root));
        for (k, name) in [
            (KnownFolder::Desktop, "Desktop"),
            (KnownFolder::Documents, "Documents"),
            (KnownFolder::Downloads, "Downloads"),
        ] {
            fs::create_dir_all(root.join(name)).unwrap();
            w.fakes.shell.state().folders.insert(k, root.join(name));
        }
        let h = Home { root, w };
        h.dir("Desktop/Projects");
        h
    }

    fn at(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.root.clone(), |p, part| p.join(part))
    }

    fn dir(&self, path: &str) -> PathBuf {
        fs::create_dir_all(self.at(path)).unwrap();
        self.at(path)
    }

    fn file(&self, path: &str, text: &str) -> PathBuf {
        fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
        fs::write(self.at(path), text).unwrap();
        self.at(path)
    }

    /// Runs a step as the executor would: look, act, check.
    fn run(&self, skill: &dyn Skill, a: &Args) -> Result<Outcome, String> {
        let ctx = self.w.ctx();
        let why = |e| match e {
            SkillError::Precondition(u) => u.0,
            other => format!("{other:?}"),
        };
        skill.check(a, &ctx).map_err(why)?;
        skill.preview(a, &ctx).map_err(why)?;
        let out = skill.run(a, &ctx).map_err(why)?;
        match skill.verify(&out, &ctx).map_err(why)? {
            Verified::Yes => Ok(out),
            other => Err(format!("{other:?}")),
        }
    }

    fn undo(&self, skill: &dyn Skill, out: &Outcome) {
        skill
            .undo(out.undo.as_ref().unwrap(), &self.w.ctx())
            .unwrap();
    }

    fn found(&self, text: &str) -> Result<PathBuf, String> {
        let a = words(&[("op", "find"), ("what", text)]);
        self.run(&Open, &a).map(|o| o.output.unwrap().into())
    }

    /// Every path below the folder, the bin left out.
    fn all(&self) -> Vec<String> {
        fn below(dir: &Path, root: &Path, out: &mut Vec<String>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let path = e.path();
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
                if path.is_dir() {
                    below(&path, root, out);
                }
            }
        }
        let mut out = Vec::new();
        below(&self.root, &self.root, &mut out);
        out.retain(|p| p != "bin" && !p.starts_with("bin/"));
        out.sort();
        out
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Deref for Home {
    type Target = World;
    fn deref(&self) -> &World {
        &self.w
    }
}

fn words(items: &[(&str, &str)]) -> Args {
    let value = |name: &str, v: &str| match name {
        "op" => ArgValue::Enum(v.into()),
        _ => ArgValue::Text(v.into()),
    };
    args(
        items
            .iter()
            .map(|(n, v)| (*n, value(n, v), by_user()))
            .collect(),
    )
}

const DELETE_ANY: Delete = Delete { general: true };
const ZIP_ANY: Zip = Zip { general: true };

#[test]
fn the_manifests_are_the_skills_own() {
    for (skill, id) in skills().iter().zip([
        "fs.recycle",
        "file.delete",
        "fs.zip",
        "file.zip",
        "file.put",
        "file.open",
    ]) {
        assert_eq!(&*skill.manifest().id.0, id);
    }
}

#[test]
fn names_are_found_however_they_are_said() {
    let h = Home::new();
    let bot = h.dir("Desktop/Projects/Weather-Bot");
    let resume = h.file("Documents/Resume.pdf", "r");
    let notes = h.dir("Desktop/Old_Notes 2023");
    for (text, want) in [
        ("weather bot", &bot),
        ("the weather bot project", &bot),
        ("Project weather bot,", &bot),
        ("my resume", &resume),
        ("resume.pdf", &resume),
        ("the resume file", &resume),
        ("resume in documents", &resume),
        ("my old notes folder", &notes),
    ] {
        assert_eq!(h.found(text).as_ref(), Ok(want), "{text}");
    }
    assert!(
        h.found("the resume folder")
            .unwrap_err()
            .contains("can't find")
    );
}

#[test]
fn a_thing_is_found_in_the_folder_it_is_said_to_be_in() {
    let h = Home::new();
    let a = h.dir("Desktop/Projects/alpha/venv");
    h.dir("Desktop/Projects/beta/venv");
    for text in [
        "the venv in alpha",
        "alpha's venv",
        "alpha ka venv",
        "venv from project alpha",
        "the venv inside the alpha folder in projects",
    ] {
        assert_eq!(h.found(text).as_ref(), Ok(&a), "{text}");
    }
    let two = h.found("venv").unwrap_err();
    assert!(two.contains("I found 2") && two.contains("beta"), "{two}");
}

#[test]
fn a_virtual_environment_is_known_by_what_it_holds() {
    let h = Home::new();
    h.file("Desktop/Projects/alpha/.myenv/pyvenv.cfg", "");
    let venv = h.at("Desktop/Projects/alpha/.myenv");
    assert_eq!(h.found("alpha's virtual env"), Ok(venv));
}

#[test]
fn a_name_the_user_taught_comes_first() {
    let mut h = Home::new();
    h.dir("Desktop/thesis");
    let real = h.dir("Documents/uni/msc-final");
    h.w.memory.aliases = vec![(
        AliasId(1),
        "thesis".into(),
        real.display().to_string(),
        false,
    )];
    assert_eq!(h.found("my thesis folder"), Ok(real));
}

#[test]
fn delete_goes_to_the_bin_and_comes_back() {
    let h = Home::new();
    h.file("Desktop/Projects/alpha/venv/lib/x.py", "x");
    h.file("Desktop/Projects/alpha/main.py", "m");
    let before = h.all();
    let a = words(&[("what", "its venv,"), ("within", "alpha")]);
    let p = DELETE_ANY.preview(&a, &h.ctx()).unwrap();
    let venv = h.at("Desktop/Projects/alpha/venv");
    assert_eq!(p.lines, [PreviewLine::Path(venv.clone(), 1)]);
    assert_eq!(p.class, ActionClass::Destructive);

    let out = h.run(&DELETE_ANY, &a).unwrap();
    assert!(!venv.exists() && h.at("Desktop/Projects/alpha/main.py").exists());
    assert_eq!(out.summary.0, "Moved venv to the Recycle Bin");
    h.undo(&DELETE_ANY, &out);
    assert_eq!(h.all(), before);
}

#[test]
fn a_list_and_a_kind_of_file_are_each_shown_and_deleted_whole() {
    let h = Home::new();
    for f in ["a.pdf", "b.PDF", "c.txt", "old.zip"] {
        h.file(&format!("Downloads/{f}"), "x");
    }
    h.dir("Downloads/pdf stuff");
    let a = words(&[("what", "all the pdfs in downloads")]);
    let p = DELETE_ANY.preview(&a, &h.ctx()).unwrap();
    assert_eq!(
        (p.title.0.as_str(), p.lines.len()),
        ("Move 2 items to the Recycle Bin", 2)
    );
    h.run(&DELETE_ANY, &a).unwrap();
    let a = words(&[("what", "c.txt and old.zip in downloads")]);
    h.run(&DELETE_ANY, &a).unwrap();
    assert!(
        !h.all()
            .iter()
            .any(|p| p.ends_with(".txt") || p.ends_with(".zip"))
    );
    assert!(h.at("Downloads/pdf stuff").exists());
}

#[test]
fn one_missing_name_in_a_list_deletes_nothing() {
    let h = Home::new();
    h.file("Downloads/c.txt", "x");
    let before = h.all();
    let a = words(&[("what", "c.txt and nothing.txt in downloads")]);
    assert!(h.run(&DELETE_ANY, &a).unwrap_err().contains("nothing.txt"));
    assert_eq!(h.all(), before);
}

#[test]
fn a_folder_called_this_and_that_is_one_folder() {
    let h = Home::new();
    let both = h.dir("Documents/salt and pepper");
    h.dir("Documents/salt");
    h.dir("Documents/pepper");
    assert_eq!(h.found("salt and pepper"), Ok(both));
}

#[test]
fn the_folders_everything_is_in_are_never_changed() {
    let h = Home::new();
    let up = h.root.display().to_string();
    for what in [
        "desktop",
        "my documents",
        "the projects folder",
        "downloads",
        &up,
    ] {
        let a = words(&[("what", what)]);
        assert!(
            h.run(&DELETE_ANY, &a).unwrap_err().contains("so I won't"),
            "{what}"
        );
        let a = words(&[("op", "rename"), ("what", what), ("name", "x")]);
        assert!(
            h.run(&Put, &a).unwrap_err().contains("so I won't"),
            "{what}"
        );
    }
}

#[test]
fn a_page_never_names_a_file() {
    let h = Home::new();
    h.dir("Downloads/x");
    let a = args(vec![(
        "what",
        ArgValue::Text("x".into()),
        ArgProvenance::Page,
    )]);
    assert!(h.run(&DELETE_ANY, &a).unwrap_err().contains("you named"));
}

#[test]
fn a_zip_holds_everything_takes_a_free_name_and_is_undone() {
    let h = Home::new();
    h.file("Desktop/Projects/alpha/src/main.py", "print()");
    h.file("Desktop/Projects/alpha/big.bin", &"z".repeat(700_000));
    h.dir("Desktop/Projects/alpha/empty");
    let taken = h.file("Desktop/Projects/alpha.zip", "mine");
    let before = h.all();
    let out = h
        .run(&ZIP_ANY, &words(&[("what", "project alpha")]))
        .unwrap();
    let zip = h.at("Desktop/Projects/alpha (2).zip");
    assert_eq!(out.output.as_deref(), Some(&*zip.display().to_string()));
    assert_eq!(fs::read_to_string(taken).unwrap(), "mine");
    assert_eq!(tree::entries(&zip), Some(5));
    let mut z = zip::ZipArchive::new(fs::File::open(&zip).unwrap()).unwrap();
    let text = std::io::read_to_string(z.by_name("alpha/src/main.py").unwrap()).unwrap();
    assert_eq!(text, "print()");
    drop(z);
    h.undo(&ZIP_ANY, &out);
    assert_eq!(h.all(), before);
}

#[test]
fn a_stopped_zip_leaves_nothing() {
    let h = Home::new();
    h.file("Desktop/Projects/alpha/a.txt", "a");
    let before = h.all();
    h.cancel.cancel();
    let r = tree::zip(&h.at("Desktop/Projects/alpha"), &h.ctx());
    assert!(matches!(r, Err(SkillError::Cancelled)));
    assert_eq!(h.all(), before);
}

#[test]
fn moves_copies_and_renames_never_replace_and_are_undone() {
    let h = Home::new();
    h.file("Downloads/report.pdf", "r");
    h.file("Downloads/set/one.txt", "1");
    h.file("Documents/set/mine.txt", "m");
    let before = h.all();
    let put = |op, what, rest: &[(&'static str, &'static str)]| {
        let mut all = vec![("op", op), ("what", what)];
        all.extend_from_slice(rest);
        h.run(&Put, &words(&all))
    };

    let out = put("move", "report.pdf", &[("to", "my documents")]).unwrap();
    assert!(h.at("Documents/report.pdf").exists() && !h.at("Downloads/report.pdf").exists());
    assert_eq!(out.summary.0, "Moved report.pdf to Documents");
    h.undo(&Put, &out);

    let out = put(
        "copy",
        "the set folder in downloads",
        &[("to", "documents")],
    )
    .unwrap();
    assert!(h.at("Documents/set (2)/one.txt").exists());
    h.undo(&Put, &out);

    let out = put("copy", "report.pdf", &[]).unwrap();
    assert!(h.at("Downloads/report (2).pdf").exists());
    h.undo(&Put, &out);

    let out = put("rename", "the report", &[("name", "thesis")]).unwrap();
    assert!(h.at("Downloads/thesis.pdf").exists());
    h.undo(&Put, &out);

    let taken = put("move", "set in downloads", &[("to", "documents")]).unwrap_err();
    assert!(taken.contains("already set in"), "{taken}");
    let inside = h.dir("Downloads/set/deep");
    let itself = put("move", "set in downloads", &[("to", "deep")]).unwrap_err();
    assert!(itself.contains("inside itself"), "{itself}");
    fs::remove_dir(inside).unwrap();
    assert_eq!(h.all(), before);
}

#[test]
fn a_move_that_fails_halfway_puts_back_what_went() {
    let h = Home::new();
    h.file("Downloads/a.txt", "a");
    h.file("Downloads/b.txt", "b");
    h.file("Documents/b.txt", "mine");
    let before = h.all();
    let a = words(&[
        ("op", "move"),
        ("what", "a.txt and b.txt in downloads"),
        ("to", "documents"),
    ]);
    assert!(h.run(&Put, &a).unwrap_err().contains("already"));
    assert_eq!(h.all(), before);
}

#[test]
fn a_program_is_shown_in_its_folder_and_never_run() {
    let h = Home::new();
    h.file("Downloads/setup.exe", "");
    h.file("Downloads/notes.txt", "");
    for (what, want) in [
        ("setup.exe", h.at("Downloads")),
        ("notes.txt", h.at("Downloads/notes.txt")),
        ("downloads", h.at("Downloads")),
    ] {
        h.run(&Open, &words(&[("op", "open"), ("what", what)]))
            .unwrap();
        let call = format!("open({:?})", want.to_string_lossy());
        assert_eq!(h.fakes.shell.log.calls().last(), Some(&call), "{what}");
    }
}

#[test]
fn a_new_folder_goes_where_it_is_said_to() {
    let h = Home::new();
    for (name, parent, at) in [
        ("bot", None, "Desktop/Projects/bot"),
        ("bills in downloads", None, "Downloads/bills"),
        ("notes in hindi", None, "Desktop/Projects/notes in hindi"),
        ("tests", Some("bot"), "Desktop/Projects/bot/tests"),
    ] {
        let mut all = vec![("name", name)];
        all.extend(parent.map(|p| ("parent", p)));
        h.run(&Mkdir, &words(&all)).unwrap();
        assert!(h.at(at).is_dir(), "{at}");
    }
}

/// A file that came this many days ago, by the clock the skills read it with.
#[cfg(windows)]
fn came(h: &Home, path: &str, days: u64) -> PathBuf {
    use std::os::windows::fs::FileTimesExt;
    let path = h.file(path, "x");
    let at = std::time::SystemTime::now() - Duration::from_secs(days * 24 * 3600);
    let file = fs::File::options().write(true).open(&path).unwrap();
    file.set_times(fs::FileTimes::new().set_created(at))
        .unwrap();
    path
}

#[cfg(windows)]
#[test]
fn a_file_is_found_by_what_is_said_about_it() {
    let h = Home::new();
    let new = came(&h, "Downloads/b.zip", 0);
    let old = came(&h, "Downloads/design.zip", 3);
    let oldest = came(&h, "Downloads/c.zip", 60);
    let invoice = came(&h, "Downloads/Invoice-88.pdf", 1);
    came(&h, "Documents/other.zip", 2);
    for (text, want) in [
        ("the zip I downloaded today", &new),
        ("the latest zip in downloads", &new),
        ("the second zip file in my downloads folder", &old),
        ("zip downloaded 3 days ago", &old),
        ("the design zip I downloaded", &old),
        ("the oldest zip in my download folder", &oldest),
        ("the invoice I downloaded yesterday", &invoice),
        ("the pdf in downloads", &invoice),
    ] {
        assert_eq!(h.found(text).as_ref(), Ok(want), "{text}");
    }
    let many = h.found("the zip in downloads").unwrap_err();
    assert!(
        many.starts_with("3 fit") && many.contains("b.zip"),
        "{many}"
    );
    let none = h.found("the pdf I downloaded today").unwrap_err();
    assert!(none.contains("nothing fits"), "{none}");
    assert!(h.found("the fifth zip in downloads").is_err());
    // A name is tried first.
    let named = h.file("Documents/latest zip.txt", "x");
    assert_eq!(h.found("latest zip"), Ok(named));
}
