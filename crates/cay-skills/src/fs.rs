//! File skills.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use cay_platform::{KnownFolder, PlatformError, STAGING_SUFFIX};
use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use crate::files::find::{folder, projects_folder, said};

/// `name (2)` to `name (LAST_SUFFIX)` are tried before giving up, so the rename loop always ends.
const LAST_SUFFIX: u32 = 999;

/// Creates a folder by the write rule: staged as `.<name>.cay-partial`, then renamed without replacing,
/// so nothing that exists is touched and a stopped run leaves nothing under the real name.
pub struct Mkdir;

pub(crate) fn fail(text: String) -> SkillError {
    SkillError::Precondition(UserText(text))
}

/// The new folder's name and the folder it goes in: the one the user gave, or named after "in"
/// ("notes in Downloads"), else where projects go, else the Desktop.
fn place(args: &Args, ctx: &Ctx) -> Result<(String, PathBuf), SkillError> {
    let raw = args.text("name").unwrap_or_default();
    let clean = |raw: &str| {
        let named = ctx.platform.files.clean_name(raw);
        named.ok_or_else(|| fail(format!("\"{raw}\" can't be a folder name.")))
    };
    if args.get("parent").is_some() {
        return Ok((clean(raw)?, parent(args, ctx)?));
    }
    for joint in [" inside ", " in ", " on "] {
        if let Some((name, place)) = raw.rsplit_once(joint)
            && let Ok(dir) = folder(place, None, ctx)
        {
            return Ok((clean(name)?, dir));
        }
    }
    let dir = match projects_folder(ctx) {
        Some(p) => p,
        None => ctx.platform.shell.known_folder(KnownFolder::Desktop)?,
    };
    Ok((clean(raw)?, dir))
}

/// The folder the `parent` argument names.
fn parent(args: &Args, ctx: &Ctx) -> Result<PathBuf, SkillError> {
    if let Some(ArgValue::Alias(id, shown)) = args.get("parent").map(|a| a.value()) {
        return ctx
            .memory
            .aliases("folder")
            .into_iter()
            .find(|(row, _, _, negative)| row == id && !negative)
            .map(|(_, _, target, _)| target.into())
            .ok_or_else(|| fail(format!("I don't know where {shown} is.")));
    }
    let text = said(args, "parent")?.unwrap_or_default();
    if Path::new(text).is_absolute() {
        return Ok(text.into());
    }
    folder(text, None, ctx)
}

/// A parent that is gone (a disconnected drive) is the user's to fix, so it gets a sentence.
fn parent_ready(parent: &Path, ctx: &Ctx) -> Result<(), SkillError> {
    match ctx.platform.files.dir_is_empty(parent) {
        Ok(_) => Ok(()),
        Err(PlatformError::NotFound) => Err(fail(format!(
            "I can't reach {}. Where should it go?",
            parent.display()
        ))),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn numbered(name: &str, n: u32) -> String {
    if n == 1 {
        name.to_string()
    } else {
        format!("{name} ({n})")
    }
}

impl Skill for Mkdir {
    fn manifest(&self) -> &Manifest {
        static M: OnceLock<Manifest> = OnceLock::new();
        crate::manifest(&M, include_str!("../../../skills/fs.mkdir.toml"))
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        parent_ready(&place(args, ctx)?.1, ctx)?;
        Ok(Precheck {
            target: None,
            ok: true,
            warnings: Vec::new(),
            locks: Vec::new(),
            sizes: None,
            needs_foreground: false,
            looked_at: None,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let (name, parent) = place(args, ctx)?;
        Ok(Preview {
            title: UserText(format!("Create {name}")),
            lines: vec![PreviewLine::Kv(
                "Folder".into(),
                parent.join(&name).display().to_string(),
            )],
            full_text: None,
            target: None,
            class: ActionClass::LocalUndoable,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (name, parent) = place(args, ctx)?;
        let files = &ctx.platform.files;
        let staging = parent.join(format!(".{name}{STAGING_SUFFIX}"));
        if ctx.cancel.is_cancelled() {
            return Err(SkillError::Cancelled);
        }
        match files.create_dir(&staging) {
            // An empty leftover of a run that died is as good as a new one.
            Err(PlatformError::Busy) if files.dir_is_empty(&staging) == Ok(true) => {}
            other => other?,
        }
        for n in 1..=LAST_SUFFIX {
            if ctx.cancel.is_cancelled() {
                let _ = files.remove_staging_dir(&staging);
                return Err(SkillError::Cancelled);
            }
            let path = parent.join(numbered(&name, n));
            match files.rename_no_replace(&staging, &path) {
                Ok(()) => {
                    let shown = path.display().to_string();
                    return Ok(Outcome {
                        summary: UserText(format!("Created {}", numbered(&name, n))),
                        output: Some(shown.clone()),
                        undo: Some(UndoRecord::CreatedPath(path)),
                        verify_hint: Some(shown),
                    });
                }
                Err(PlatformError::Busy) => {}
                // Another run of the same name took the folder, or the drive went.
                Err(PlatformError::NotFound) => {
                    return Err(fail(format!(
                        "I couldn't create {name}. Check {} and try again.",
                        parent.display()
                    )));
                }
                Err(e) => {
                    let _ = files.remove_staging_dir(&staging);
                    return Err(e.into());
                }
            }
        }
        let _ = files.remove_staging_dir(&staging);
        Err(fail(format!("Too many folders are called {name}.")))
    }

    fn verify(&self, out: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        let path = PathBuf::from(out.verify_hint.as_deref().unwrap_or_default());
        match ctx.platform.files.dir_is_empty(&path) {
            Ok(true) => Ok(Verified::Yes),
            Ok(false) => Ok(Verified::No(UserText("The new folder isn't empty.".into()))),
            Err(PlatformError::NotFound) => {
                Ok(Verified::No(UserText("The folder wasn't created.".into())))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        let UndoRecord::CreatedPath(path) = rec else {
            return Err(fail("I can't undo that here.".into()));
        };
        let files = &ctx.platform.files;
        match files.dir_is_empty(path) {
            Ok(true) => {}
            Ok(false) => {
                return Err(fail(format!(
                    "{} has files in it now, so I left it.",
                    path.display()
                )));
            }
            Err(PlatformError::NotFound) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        let receipt = files
            .recycle(std::slice::from_ref(path), &mut || {
                ctx.cancel.is_cancelled()
            })
            .map_err(|e| e.cause)?;
        if receipt.items.is_empty() {
            return Err(SkillError::Cancelled);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use cay_platform::fakes::FakeFiles;
    use cay_platform::{Files, RecycleReceipt};
    use cay_skill_api::args::ArgProvenance;
    use cay_skill_api::ids::AliasId;
    use cay_skill_api::skill::CancelToken;

    use super::*;
    use crate::test_support::{World, args, said};

    /// Absolute on the OS the tests run on.
    const ROOT: &str = if cfg!(windows) { "C:/P" } else { "/P" };

    fn world() -> World {
        let w = World::new();
        w.fakes.files.state().dirs.insert(ROOT.into());
        w
    }

    fn named(name: &str) -> Args {
        args(vec![
            ("name", ArgValue::Text(name.into()), said()),
            ("parent", ArgValue::Text(ROOT.into()), said()),
        ])
    }

    fn under(name: &str) -> PathBuf {
        Path::new(ROOT).join(name)
    }

    fn has(w: &World, p: &Path) -> bool {
        w.fakes.files.state().dirs.contains(p)
    }

    #[test]
    fn the_manifest_is_fs_mkdir() {
        assert_eq!(&*Mkdir.manifest().id.0, "fs.mkdir");
    }

    #[test]
    fn check_and_preview_change_nothing() {
        let w = world();
        Mkdir.check(&named("bot"), &w.ctx()).unwrap();
        let p = Mkdir.preview(&named("b/o/t"), &w.ctx()).unwrap();
        assert_eq!(p.title, UserText("Create bot".into()));
        assert_eq!(p.class, ActionClass::LocalUndoable);
        assert!(w.fakes.files.log.calls().is_empty());
    }

    #[test]
    fn run_stages_then_renames_without_replacing() {
        let w = world();
        let out = Mkdir.run(&named("bot"), &w.ctx()).unwrap();
        let staging = under(".bot.cay-partial");
        assert_eq!(
            w.fakes.files.log.calls(),
            [
                format!("create_dir({staging:?})"),
                format!("rename_no_replace({staging:?}, {:?})", under("bot")),
            ]
        );
        assert!(has(&w, &under("bot")) && !has(&w, &staging));
        assert_eq!(out.undo, Some(UndoRecord::CreatedPath(under("bot"))));
        assert_eq!(
            out.output.as_deref(),
            Some(&*under("bot").display().to_string())
        );
        assert!(matches!(Mkdir.verify(&out, &w.ctx()), Ok(Verified::Yes)));
    }

    #[test]
    fn a_taken_name_is_never_replaced_and_gets_the_next_number() {
        let w = world();
        w.fakes
            .files
            .state()
            .dirs
            .extend([under("bot"), under("bot (2)"), under("bot/keep")]);
        let out = Mkdir.run(&named("bot"), &w.ctx()).unwrap();
        assert_eq!(out.undo, Some(UndoRecord::CreatedPath(under("bot (3)"))));
        assert_eq!(out.summary, UserText("Created bot (3)".into()));
        assert!(has(&w, &under("bot/keep")));
        assert!(!has(&w, &under(".bot.cay-partial")));
    }

    #[test]
    fn an_empty_leftover_staging_folder_is_reused_and_a_full_one_refused() {
        let w = world();
        w.fakes.files.state().dirs.insert(under(".bot.cay-partial"));
        assert!(Mkdir.run(&named("bot"), &w.ctx()).is_ok());

        let w = world();
        w.fakes
            .files
            .state()
            .dirs
            .extend([under(".bot.cay-partial"), under(".bot.cay-partial/x")]);
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Busy))
        ));
    }

    #[test]
    fn a_failed_rename_leaves_no_staging_folder() {
        let w = world();
        w.fakes
            .files
            .log
            .fail_next("rename_no_replace", PlatformError::Denied);
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Platform(PlatformError::Denied))
        ));
        assert!(!has(&w, &under(".bot.cay-partial")));
    }

    #[test]
    fn a_staging_folder_another_run_took_gets_a_sentence() {
        let w = world();
        w.fakes
            .files
            .log
            .fail_next("rename_no_replace", PlatformError::NotFound);
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
    }

    #[test]
    fn every_number_taken_ends_in_a_sentence_and_no_staging_folder() {
        let w = world();
        {
            let mut s = w.fakes.files.state();
            for n in 1..=LAST_SUFFIX {
                s.dirs.insert(under(&numbered("bot", n)));
            }
        }
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        assert!(!has(&w, &under(".bot.cay-partial")));
    }

    #[test]
    fn a_cancel_stops_before_anything_changes() {
        let w = world();
        w.cancel.cancel();
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Cancelled)
        ));
        assert!(w.fakes.files.log.calls().is_empty());
    }

    #[test]
    fn the_default_parent_is_the_projects_place_then_the_desktop() {
        let only_name = args(vec![("name", ArgValue::Text("bot".into()), said())]);
        let mut w = world();
        w.memory.projects = Some(ROOT.into());
        let out = Mkdir.run(&only_name, &w.ctx()).unwrap();
        assert_eq!(out.undo, Some(UndoRecord::CreatedPath(under("bot"))));

        let w = world();
        w.fakes
            .shell
            .state()
            .folders
            .insert(KnownFolder::Desktop, ROOT.into());
        let out = Mkdir.run(&only_name, &w.ctx()).unwrap();
        assert_eq!(out.undo, Some(UndoRecord::CreatedPath(under("bot"))));
    }

    #[test]
    fn an_alias_parent_uses_its_target_and_ignores_a_not_this_one_row() {
        let a = args(vec![
            ("name", ArgValue::Text("bot".into()), said()),
            (
                "parent",
                ArgValue::Alias(AliasId(7), "work".into()),
                ArgProvenance::Alias(AliasId(7)),
            ),
        ]);
        let mut w = world();
        w.memory.aliases = vec![(AliasId(7), "work".into(), ROOT.into(), true)];
        assert!(matches!(
            Mkdir.check(&a, &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        w.memory.aliases = vec![(AliasId(7), "work".into(), ROOT.into(), false)];
        assert!(Mkdir.check(&a, &w.ctx()).is_ok());
    }

    #[test]
    fn a_parent_from_a_page_or_a_missing_drive_is_refused() {
        let w = world();
        let page = args(vec![
            ("name", ArgValue::Text("bot".into()), said()),
            ("parent", ArgValue::Text(ROOT.into()), ArgProvenance::Page),
        ]);
        assert!(matches!(
            Mkdir.check(&page, &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        let gone = args(vec![
            ("name", ArgValue::Text("bot".into()), said()),
            ("parent", ArgValue::Text("/gone".into()), said()),
        ]);
        assert!(matches!(
            Mkdir.check(&gone, &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
    }

    #[test]
    fn verify_fails_on_a_missing_or_full_folder() {
        let w = world();
        let out = Mkdir.run(&named("bot"), &w.ctx()).unwrap();
        w.fakes.files.state().dirs.insert(under("bot/x"));
        assert!(matches!(Mkdir.verify(&out, &w.ctx()), Ok(Verified::No(_))));
        w.fakes.files.state().dirs.clear();
        assert!(matches!(Mkdir.verify(&out, &w.ctx()), Ok(Verified::No(_))));
    }

    #[test]
    fn undo_recycles_an_empty_folder_only() {
        let w = world();
        let rec = Mkdir.run(&named("bot"), &w.ctx()).unwrap().undo.unwrap();
        w.fakes.files.state().dirs.insert(under("bot/new"));
        assert!(matches!(
            Mkdir.undo(&rec, &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        assert!(w.fakes.files.state().bin.is_empty());
        w.fakes.files.state().dirs.remove(&under("bot/new"));
        Mkdir.undo(&rec, &w.ctx()).unwrap();
        assert_eq!(w.fakes.files.state().bin, [under("bot")]);
        Mkdir.undo(&rec, &w.ctx()).unwrap();
        assert_eq!(w.fakes.files.state().bin.len(), 1, "already gone is done");
    }

    #[test]
    fn a_name_the_platform_refuses_stops_every_step() {
        let w = world();
        assert!(matches!(
            Mkdir.check(&named("//"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        assert!(matches!(
            Mkdir.run(&named("//"), &w.ctx()),
            Err(SkillError::Precondition(_))
        ));
        assert!(w.fakes.files.log.calls().is_empty());
    }

    /// Cancels the task as soon as the staging folder exists.
    struct CancelOnCreate(FakeFiles, CancelToken);

    impl Files for CancelOnCreate {
        fn recycle(
            &self,
            paths: &[PathBuf],
            stop: &mut dyn FnMut() -> bool,
        ) -> std::result::Result<RecycleReceipt, cay_platform::RecycleError> {
            self.0.recycle(paths, stop)
        }
        fn restore(&self, r: &RecycleReceipt) -> cay_platform::Result<()> {
            self.0.restore(r)
        }
        fn bin_quota(&self, vol: &Path) -> cay_platform::Result<u64> {
            self.0.bin_quota(vol)
        }
        fn create_dir(&self, path: &Path) -> cay_platform::Result<()> {
            self.1.cancel();
            self.0.create_dir(path)
        }
        fn rename_no_replace(&self, from: &Path, to: &Path) -> cay_platform::Result<()> {
            self.0.rename_no_replace(from, to)
        }
        fn dir_is_empty(&self, path: &Path) -> cay_platform::Result<bool> {
            self.0.dir_is_empty(path)
        }
        fn remove_staging_dir(&self, path: &Path) -> cay_platform::Result<()> {
            self.0.remove_staging_dir(path)
        }
        fn clean_name(&self, raw: &str) -> Option<String> {
            self.0.clean_name(raw)
        }
    }

    #[test]
    fn a_cancel_after_staging_removes_the_staging_folder() {
        let mut w = world();
        w.platform.files = Box::new(CancelOnCreate(w.fakes.files.clone(), w.cancel.clone()));
        assert!(matches!(
            Mkdir.run(&named("bot"), &w.ctx()),
            Err(SkillError::Cancelled)
        ));
        assert!(!has(&w, &under(".bot.cay-partial")));
        assert!(!has(&w, &under("bot")));
    }

    #[test]
    fn undo_answers_cancelled_when_the_recycle_was_stopped() {
        let w = world();
        let rec = Mkdir.run(&named("bot"), &w.ctx()).unwrap().undo.unwrap();
        w.cancel.cancel();
        assert!(matches!(
            Mkdir.undo(&rec, &w.ctx()),
            Err(SkillError::Cancelled)
        ));
        assert!(has(&w, &under("bot")));
    }
}
