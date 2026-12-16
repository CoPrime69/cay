//! File and folder skills for anything the user can name: delete, zip, move, copy, rename, find and open.
//! What a name means is `find`'s; nothing here replaces or permanently deletes anything.

pub(crate) mod find;
mod tree;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use cay_platform::{PlatformError, RecycleReceipt};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::lock::Lock;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    CancelToken, Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord,
    Verified,
};
use cay_skill_api::text::UserText;

use self::find::{folder, protected, said, things, within};
use self::tree::name;
use crate::fs::fail;

/// The manifests of the general skills, which only the rules reach.
pub const MANIFESTS: &[&str] = &[DELETE, ZIP, PUT, OPEN];
const DELETE: &str = include_str!("file.delete.toml");
const ZIP: &str = include_str!("file.zip.toml");
const PUT: &str = include_str!("file.put.toml");
const OPEN: &str = include_str!("file.open.toml");

/// Windows' codes for a move to another drive, a Bin too small for an item, and a taken place.
const NOT_SAME_DEVICE: i64 = 17;
const TOO_LARGE: i64 = 223;
const TAKEN: i64 = 183;

/// How long taking back a half-done step may take.
const TAKE_BACK: Duration = Duration::from_secs(30);

/// Kinds of files that only show what they hold. Anything else is shown in its folder instead of
/// opened, since opening a program or a script runs it.
const SAFE_TO_OPEN: &[&str] = &[
    "pdf", "txt", "md", "rtf", "csv", "tsv", "json", "toml", "yaml", "yml", "log", "xml", "ini",
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "epub", "ipynb", "tex",
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "heic", "svg", "tif", "tiff", "mp3", "wav", "flac",
    "m4a", "ogg", "mp4", "mkv", "mov", "avi", "webm", "zip", "7z", "rar", "tar", "gz", "srt",
];

fn precheck(locks: Vec<Lock>) -> Precheck {
    Precheck {
        ok: true,
        warnings: Vec::new(),
        needs_foreground: locks.contains(&Lock::Input),
        locks,
        sizes: None,
        target: None,
        looked_at: None,
    }
}

/// "venv" for one, "3 items" for more.
fn called(paths: &[PathBuf]) -> String {
    match paths {
        [one] => name(one),
        many => format!("{} items", many.len()),
    }
}

/// The things argument `arg` names.
fn targets(args: &Args, arg: &str, ctx: &Ctx) -> Result<Vec<PathBuf>, SkillError> {
    let text = said(args, arg)?.ok_or_else(|| fail("Say which file or folder.".into()))?;
    things(text, within(args, ctx)?.as_deref(), ctx)
}

fn op(args: &Args) -> &str {
    match args.get("op").map(|a| a.value()) {
        Some(ArgValue::Enum(op)) => op,
        _ => "",
    }
}

/// Refuses Windows' folders and the ones the user's things live in.
fn may_change(paths: &[PathBuf], ctx: &Ctx) -> Result<(), SkillError> {
    match paths.iter().find(|p| protected(p, ctx)) {
        Some(p) => Err(fail(format!(
            "{} holds too much to touch whole, so I won't. Name something in it.",
            p.display()
        ))),
        None => Ok(()),
    }
}

/// A step's outcome. A single path goes on to the next step.
fn outcome(summary: String, mut undo: Vec<UndoRecord>, made: &[PathBuf], hint: String) -> Outcome {
    Outcome {
        summary: UserText(summary),
        output: match made {
            [one] => Some(one.display().to_string()),
            _ => None,
        },
        undo: if undo.len() > 1 {
            Some(UndoRecord::Many(undo))
        } else {
            undo.pop()
        },
        verify_hint: Some(hint),
    }
}

fn lines(paths: &[PathBuf]) -> String {
    let all: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    all.join("\n")
}

fn hinted(out: &Outcome) -> impl Iterator<Item = &Path> {
    let hint = out.verify_hint.as_deref().unwrap_or_default();
    hint.lines().map(Path::new)
}

fn recycle(paths: &[PathBuf], ctx: &Ctx) -> Result<RecycleReceipt, SkillError> {
    let files = &ctx.platform.files;
    let mut stop = || ctx.cancel.is_cancelled() || Instant::now() > ctx.deadline;
    let receipt = files.recycle(paths, &mut stop).map_err(|e| {
        let what = called(paths);
        let why = match e.cause {
            PlatformError::Busy | PlatformError::Denied => format!(
                "Windows won't let go of {what}: something in it is open or not yours. Close it and try again."
            ),
            PlatformError::Os(TOO_LARGE) => {
                format!("{what} is too big for the Recycle Bin, so I left it.")
            }
            PlatformError::Unsupported => {
                format!("The drive {what} is on has no Recycle Bin, so I left it.")
            }
            PlatformError::NotFound => format!("{what} isn't there any more."),
            _ => format!("I couldn't move {what} to the Recycle Bin."),
        };
        match e.left_in_bin.items.len() {
            0 => fail(why),
            n => fail(format!("{why} {n} of them are in the Recycle Bin.")),
        }
    })?;
    if receipt.items.len() < paths.len() {
        // Stopped halfway: what went comes back, so a stop changes nothing.
        files.restore(&receipt)?;
        return Err(if ctx.cancel.is_cancelled() {
            SkillError::Cancelled
        } else {
            SkillError::Timeout
        });
    }
    Ok(receipt)
}

/// Moves one thing without replacing anything. Windows cannot rename across drives, so there it is
/// copied, and the original goes to the Recycle Bin.
fn relocate(from: &Path, to: &Path, ctx: &Ctx) -> Result<(), SkillError> {
    let dir = to.parent().unwrap_or(to);
    match ctx.platform.files.rename_no_replace(from, to) {
        Ok(()) => Ok(()),
        Err(PlatformError::Os(NOT_SAME_DEVICE)) => {
            let copied = tree::copy(from, dir, false, ctx)?;
            match recycle(&[from.to_path_buf()], ctx) {
                Ok(_) => Ok(()),
                Err(e) => Err(take_back(vec![UndoRecord::CreatedPath(copied)], e, ctx)),
            }
        }
        Err(PlatformError::Busy) if to.symlink_metadata().is_ok() => Err(fail(format!(
            "There's already {} in {}.",
            name(to),
            dir.display()
        ))),
        Err(PlatformError::Busy | PlatformError::Denied) => Err(fail(format!(
            "Windows won't let go of {}: something in it is open. Close it and try again.",
            name(from)
        ))),
        Err(PlatformError::NotFound) => Err(fail(format!(
            "I can't move {} to {}: one of them isn't there any more.",
            from.display(),
            dir.display()
        ))),
        Err(e) => Err(e.into()),
    }
}

/// Takes a file step back. Whatever the step made goes to the Recycle Bin, not away for good.
fn undo(rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
    match rec {
        UndoRecord::RecycledItems { items, size } => {
            let receipt = RecycleReceipt {
                items: items.clone(),
                size: *size,
            };
            ctx.platform.files.restore(&receipt).map_err(|e| {
                fail(match e {
                    PlatformError::NotFound => "It isn't in the Recycle Bin any more.".into(),
                    PlatformError::Os(TAKEN) | PlatformError::Busy => {
                        "Something else has its place now, so I left it in the Recycle Bin.".into()
                    }
                    _ => "I couldn't bring it back. It is still in the Recycle Bin.".into(),
                })
            })
        }
        UndoRecord::CreatedPath(path) if path.symlink_metadata().is_err() => Ok(()),
        UndoRecord::CreatedPath(path) => recycle(std::slice::from_ref(path), ctx).map(|_| ()),
        UndoRecord::Moved { from, to } => relocate(to, from, ctx),
        UndoRecord::Many(all) => all.iter().rev().try_for_each(|r| undo(r, ctx)),
        _ => Err(fail("I can't undo that here.".into())),
    }
}

/// One step does all of it or nothing: what it did before it failed is undone.
fn take_back(did: Vec<UndoRecord>, why: SkillError, ctx: &Ctx) -> SkillError {
    // The stop that ended the step must not end this too.
    let ctx = Ctx {
        cancel: CancelToken::new(),
        deadline: Instant::now() + TAKE_BACK,
        profile: None,
        ..*ctx
    };
    let _ = undo(&UndoRecord::Many(did), &ctx);
    why
}

fn preview(title: String, lines: Vec<PreviewLine>, class: ActionClass) -> Preview {
    Preview {
        title: UserText(title),
        lines,
        full_text: None,
        target: None,
        class,
    }
}

/// Moves files and folders to the Recycle Bin, after a card that shows each one's path and size.
pub struct Delete {
    general: bool,
}

/// Zips files and folders beside themselves.
pub struct Zip {
    general: bool,
}

/// Moves, copies and renames.
pub struct Put;

/// Finds and opens.
pub struct Open;

/// `fs.recycle` and `fs.zip`, which the model router knows, and the general ones.
pub fn skills() -> Vec<Arc<dyn Skill>> {
    vec![
        Arc::new(Delete { general: false }),
        Arc::new(Delete { general: true }),
        Arc::new(Zip { general: false }),
        Arc::new(Zip { general: true }),
        Arc::new(Put),
        Arc::new(Open),
    ]
}

impl Delete {
    fn targets(&self, args: &Args, ctx: &Ctx) -> Result<Vec<PathBuf>, SkillError> {
        let found = targets(args, if self.general { "what" } else { "target" }, ctx)?;
        may_change(&found, ctx)?;
        Ok(found)
    }
}

impl Skill for Delete {
    fn manifest(&self) -> &Manifest {
        static ONE: OnceLock<Manifest> = OnceLock::new();
        static GENERAL: OnceLock<Manifest> = OnceLock::new();
        if self.general {
            crate::manifest(&GENERAL, DELETE)
        } else {
            crate::manifest(&ONE, include_str!("../../../../skills/fs.recycle.toml"))
        }
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        self.targets(args, ctx)?;
        Ok(precheck(Vec::new()))
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let found = self.targets(args, ctx)?;
        let title = format!("Move {} to the Recycle Bin", called(&found));
        let lines = found
            .into_iter()
            .map(|p| tree::size(&p, ctx).map(|bytes| PreviewLine::Path(p, bytes)))
            .collect::<Result<_, _>>()?;
        Ok(preview(title, lines, ActionClass::Destructive))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let found = self.targets(args, ctx)?;
        let RecycleReceipt { items, size } = recycle(&found, ctx)?;
        let summary = format!("Moved {} to the Recycle Bin", called(&found));
        let undo = UndoRecord::RecycledItems { items, size };
        Ok(outcome(summary, vec![undo], &[], lines(&found)))
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(match hinted(out).find(|p| p.symlink_metadata().is_ok()) {
            Some(p) => Verified::No(UserText(format!("{} is still there.", p.display()))),
            None => Verified::Yes,
        })
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        undo(rec, ctx)
    }
}

impl Zip {
    fn targets(&self, args: &Args, ctx: &Ctx) -> Result<Vec<PathBuf>, SkillError> {
        targets(args, if self.general { "what" } else { "dir" }, ctx)
    }
}

impl Skill for Zip {
    fn manifest(&self) -> &Manifest {
        static ONE: OnceLock<Manifest> = OnceLock::new();
        static GENERAL: OnceLock<Manifest> = OnceLock::new();
        if self.general {
            crate::manifest(&GENERAL, ZIP)
        } else {
            crate::manifest(&ONE, include_str!("../../../../skills/fs.zip.toml"))
        }
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        self.targets(args, ctx)?;
        Ok(precheck(Vec::new()))
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let found = self.targets(args, ctx)?;
        let title = format!("Zip {}", called(&found));
        let lines = found
            .iter()
            .map(|p| PreviewLine::Kv("From".into(), p.display().to_string()))
            .collect();
        Ok(preview(title, lines, ActionClass::LocalUndoable))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let found = self.targets(args, ctx)?;
        let (mut made, mut undo, mut hint) = (Vec::new(), Vec::new(), String::new());
        for path in &found {
            match tree::zip(path, ctx) {
                Ok((zip, entries)) => {
                    hint.push_str(&format!("{entries} {}\n", zip.display()));
                    undo.push(UndoRecord::CreatedPath(zip.clone()));
                    made.push(zip);
                }
                Err(e) => return Err(take_back(undo, e, ctx)),
            }
        }
        let summary = match &made[..] {
            [one] => format!("Zipped {} to {}", called(&found), name(one)),
            many => format!("Made {} zips", many.len()),
        };
        Ok(outcome(summary, undo, &made, hint))
    }

    /// Each zip opens and lists as many entries as were put in.
    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        for line in out.verify_hint.as_deref().unwrap_or_default().lines() {
            let (n, path) = line.split_once(' ').unwrap_or_default();
            if tree::entries(Path::new(path)) != n.parse().ok() {
                return Ok(Verified::No(UserText(format!(
                    "{path} didn't come out right. Don't rely on it."
                ))));
            }
        }
        Ok(Verified::Yes)
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        undo(rec, ctx)
    }
}

/// Each thing a `file.put` names and its new path.
fn moves(args: &Args, ctx: &Ctx) -> Result<Vec<(PathBuf, PathBuf)>, SkillError> {
    let found = targets(args, "what", ctx)?;
    if op(args) == "rename" {
        let [one] = &found[..] else {
            return Err(fail("I can rename one thing at a time.".into()));
        };
        may_change(&found, ctx)?;
        let raw = said(args, "name")?.unwrap_or_default();
        let mut new = ctx
            .platform
            .files
            .clean_name(raw.trim_matches(['"', '\'', ',']))
            .ok_or_else(|| fail(format!("\"{raw}\" can't be a name.")))?;
        // "rename report.pdf to thesis" keeps it a PDF.
        if let (false, None, Some(x)) = (one.is_dir(), Path::new(&new).extension(), one.extension())
        {
            new = format!("{new}.{}", x.to_string_lossy());
        }
        return Ok(vec![(one.clone(), one.with_file_name(new))]);
    }
    let copy = op(args) == "copy";
    let to = match said(args, "to")? {
        // A folder in the one being worked in comes first: "go to project A and move the notes to docs".
        Some(text) => Some(
            match within(args, ctx)?.map(|w| folder(text, Some(&w), ctx)) {
                Some(Ok(p)) => p,
                _ => folder(text, None, ctx)?,
            },
        ),
        None if copy => None,
        None => return Err(fail("Say where it should go.".into())),
    };
    if !copy {
        may_change(&found, ctx)?;
    }
    let place = |from: PathBuf| {
        let dir = match &to {
            Some(to) => to.clone(),
            None => from.parent().unwrap_or(&from).to_path_buf(),
        };
        let place = dir.join(name(&from));
        if dir.starts_with(&from) {
            Err(fail(format!("{} can't go inside itself.", name(&from))))
        } else if !copy && place == from {
            Err(fail(format!("{} is already there.", name(&from))))
        } else {
            Ok((from, place))
        }
    };
    found.into_iter().map(place).collect()
}

impl Skill for Put {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, PUT)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        moves(args, ctx)?;
        Ok(precheck(Vec::new()))
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let all = moves(args, ctx)?;
        let what: Vec<PathBuf> = all.iter().map(|(from, _)| from.clone()).collect();
        let verb = match op(args) {
            "copy" => "Copy",
            "rename" => "Rename",
            _ => "Move",
        };
        let lines = all
            .iter()
            .map(|(from, to)| PreviewLine::Diff {
                before: from.display().to_string(),
                after: to.display().to_string(),
            })
            .collect();
        let title = format!("{verb} {}", called(&what));
        Ok(preview(title, lines, ActionClass::LocalUndoable))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let all = moves(args, ctx)?;
        let (mut made, mut undo) = (Vec::new(), Vec::new());
        for (from, to) in &all {
            let done = if ctx.cancel.is_cancelled() {
                Err(SkillError::Cancelled)
            } else if op(args) == "copy" {
                tree::copy(from, to.parent().unwrap_or(to), true, ctx)
                    .map(|p| (p.clone(), UndoRecord::CreatedPath(p)))
            } else {
                relocate(from, to, ctx).map(|()| {
                    let (from, to) = (from.clone(), to.clone());
                    (to.clone(), UndoRecord::Moved { from, to })
                })
            };
            match done {
                Ok((path, record)) => {
                    made.push(path);
                    undo.push(record);
                }
                Err(e) => return Err(take_back(undo, e, ctx)),
            }
        }
        let what: Vec<PathBuf> = all.into_iter().map(|(from, _)| from).collect();
        let what = called(&what);
        let place = made[0].parent().map(name).unwrap_or_default();
        let summary = match op(args) {
            "copy" => format!("Copied {what} to {place}"),
            "rename" => format!("Renamed {what} to {}", name(&made[0])),
            _ => format!("Moved {what} to {place}"),
        };
        let hint = lines(&made);
        Ok(outcome(summary, undo, &made, hint))
    }

    fn verify(&self, out: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(match hinted(out).find(|p| p.symlink_metadata().is_err()) {
            Some(p) => Verified::No(UserText(format!("{} isn't there.", p.display()))),
            None => Verified::Yes,
        })
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        undo(rec, ctx)
    }
}

/// Whether opening `path` only shows it.
fn only_shows(path: &Path) -> bool {
    let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase());
    path.is_dir() || ext.is_some_and(|x| SAFE_TO_OPEN.contains(&&*x))
}

impl Skill for Open {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, OPEN)
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        let found = targets(args, "what", ctx)?;
        if op(args) != "open" {
            return Ok(precheck(Vec::new()));
        }
        if found.len() > 1 {
            return Err(fail("I can open one thing at a time.".into()));
        }
        Ok(precheck(vec![Lock::Input]))
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let found = targets(args, "what", ctx)?;
        let verb = if op(args) == "open" { "Open" } else { "Find" };
        let lines = found
            .iter()
            .map(|p| PreviewLine::Kv("At".into(), p.display().to_string()))
            .collect();
        let title = format!("{verb} {}", called(&found));
        Ok(preview(title, lines, ActionClass::Navigate))
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let found = targets(args, "what", ctx)?;
        let summary = match &found[..] {
            [one] if op(args) == "open" => {
                if ctx.cancel.is_cancelled() {
                    return Err(SkillError::Cancelled);
                }
                let shows = only_shows(one);
                let path = if shows {
                    one
                } else {
                    one.parent().unwrap_or(one)
                };
                ctx.platform.shell.open(&path.to_string_lossy())?;
                if shows {
                    format!("Opened {}", name(one))
                } else {
                    format!(
                        "Opened the folder {} is in, since opening it would run it",
                        name(one)
                    )
                }
            }
            [one] => format!("It's at {}", one.display()),
            many => format!("They're at {}", lines(many).replace('\n', ", ")),
        };
        Ok(outcome(summary, Vec::new(), &found, String::new()))
    }

    fn verify(&self, _: &Outcome, _: &Ctx) -> Result<Verified, SkillError> {
        Ok(Verified::Yes)
    }

    fn undo(&self, _: &UndoRecord, _: &Ctx) -> Result<(), SkillError> {
        Err(fail("There is nothing to undo.".into()))
    }
}

#[cfg(test)]
mod tests;
