//! Keeping, finding and forgetting what the user tells Cay. Any statement can be kept. One that names a
//! thing Cay can use ("my thesis folder is ...", "when I say vs I mean Visual Studio Code") is kept as a
//! name the other skills look up; everything else is a note in the user's words.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use cay_skill_api::args::{ArgValue, Args};
use cay_skill_api::card::Fingerprint;
use cay_skill_api::class::ActionClass;
use cay_skill_api::manifest::Manifest;
use cay_skill_api::memory::{Learn, MemoryRow, NAME, NotKept};
use cay_skill_api::skill::{
    Ctx, Outcome, Precheck, Preview, PreviewLine, Skill, SkillError, UndoRecord, Verified,
};
use cay_skill_api::text::UserText;

use crate::apps;
use crate::files::find::{folder, said};
use crate::fs::fail;

pub const MANIFESTS: &[&str] = &[SAVE, RECALL, FORGET, FORGET_ALL, LEARNING];
const SAVE: &str = include_str!("memory.save.toml");
const RECALL: &str = include_str!("memory.recall.toml");
const FORGET: &str = include_str!("memory.forget.toml");
const FORGET_ALL: &str = include_str!("memory.forget_all.toml");
const LEARNING: &str = include_str!("memory.learning.toml");

/// How a name's own last words say what kind of thing it names, longest first.
const KINDS: &[(&str, &str)] = &[
    ("chrome profile", "chrome_profile"),
    ("steam account", "steam_account"),
    ("directory", "folder"),
    ("profile", "chrome_profile"),
    ("folder", "folder"),
    ("app", "app"),
];

/// The most rows an answer lists.
const LISTED: usize = 8;

/// Words that say nothing about which row is meant.
const EMPTY_WORDS: &[&str] = &[
    "my", "the", "a", "an", "that", "about", "is", "are", "i", "your", "what", "mera", "meri",
];

pub fn skills() -> Vec<Arc<dyn Skill>> {
    vec![
        Arc::new(Keeper::Save),
        Arc::new(Keeper::Recall),
        Arc::new(Keeper::Forget),
        Arc::new(Keeper::ForgetAll),
        Arc::new(Keeper::Learning),
    ]
}

enum Keeper {
    Save,
    Recall,
    Forget,
    ForgetAll,
    Learning,
}

fn why(e: NotKept) -> SkillError {
    fail(
        match e {
            NotKept::Secret => {
                "That has a password or a number like one in it, so I didn't keep it."
            }
            NotKept::Code => "That looks like a code, so I didn't keep it.",
            NotKept::Off => "Learning is off, so I didn't keep it.",
            NotKept::Unavailable => "I couldn't reach my memory, so nothing changed.",
        }
        .into(),
    )
}

/// The first place one of `joints` stands in `text` as whole words, as what is before and after it.
fn cut<'a>(text: &'a str, joints: &[&str]) -> Option<(&'a str, &'a str)> {
    let lower = text.to_lowercase();
    // Lowercasing can change a letter's length, and then the places no longer match.
    if lower.len() != text.len() {
        return None;
    }
    joints
        .iter()
        .filter_map(|j| lower.find(&format!(" {j} ")).map(|i| (i, i + j.len() + 2)))
        .min()
        .map(|(from, to)| (text[..from].trim(), text[to..].trim()))
}

fn after<'a>(text: &'a str, starts: &[&str]) -> Option<&'a str> {
    starts.iter().find_map(|s| {
        let head = text.get(..s.len())?;
        (head.eq_ignore_ascii_case(s) && text[s.len()..].starts_with(' '))
            .then(|| text[s.len()..].trim())
    })
}

fn clean(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || "\"',.“”‘’".contains(c))
}

/// "thesis folder" as ("thesis", "folder").
fn kind_of(name: &str) -> Option<(&str, &'static str)> {
    KINDS.iter().find_map(|(words, kind)| {
        let cut = name.len().checked_sub(words.len())?;
        let (head, tail) = (name.get(..cut)?, name.get(cut..)?);
        let whole = head.is_empty() || head.ends_with(' ');
        (whole && tail.eq_ignore_ascii_case(words)).then(|| (head.trim(), *kind))
    })
}

fn named(kind: &str, spoken: &str, target: String) -> Learn {
    Learn::Name {
        kind: kind.into(),
        spoken: spoken.to_lowercase(),
        target,
        not: false,
    }
}

/// What a statement says to keep.
fn read(text: &str, ctx: &Ctx) -> Result<Learn, SkillError> {
    let text = clean(text);
    let path = |p: PathBuf| p.display().to_string();
    let note = || Ok(Learn::Note(text.to_string()));
    if let Some((name, value)) = after(text, &["when i say", "jab main bolu", "jab main bolun"])
        .and_then(|rest| cut(rest, &["i mean", "open", "use", "to", "matlab"]))
    {
        let (name, value) = (clean(name), clean(value));
        if let Ok(p) = folder(value, None, ctx) {
            return Ok(named("folder", name, path(p)));
        }
        // "Mata Z on WhatsApp" is somebody there, not an app.
        if cut(value, &["on"]).is_none()
            && let Some(app) = apps::only(value, ctx)?
        {
            return Ok(named("app", name, app));
        }
        return Ok(named(NAME, name, value.to_string()));
    }
    if let Some((name, value)) = cut(text, &["is saved as"]) {
        let name = after(name, &["my", "our", "mera", "meri", "mere"]).unwrap_or(name);
        let value = clean(value);
        // "My mummy's WhatsApp is saved as ..." names mummy, and says where.
        let owned = name.split_once("'s ").or_else(|| name.split_once("’s "));
        return Ok(match owned {
            Some((who, place)) => named(NAME, clean(who), format!("{value} on {}", clean(place))),
            None => named(NAME, clean(name), value.to_string()),
        });
    }
    if let Some((name, place)) = after(text, &["i keep my", "i put my", "i save my", "i store my"])
        .and_then(|rest| cut(rest, &["in", "inside", "on"]))
        && let Ok(p) = folder(clean(place), None, ctx)
    {
        return Ok(named("folder", clean(name), path(p)));
    }
    let Some((name, value)) = after(text, &["my", "our", "mera", "meri", "mere"])
        .and_then(|rest| cut(rest, &["is", "are", "hai"]))
    else {
        return note();
    };
    let (name, value) = (clean(name), clean(value));
    let Some((spoken, kind)) = kind_of(name) else {
        return note();
    };
    // "My chrome profile is ..." names the usual one.
    let spoken = if spoken.is_empty() { "main" } else { spoken };
    let target = match kind {
        "folder" => path(folder(value, None, ctx)?),
        "app" => apps::only(value, ctx)?
            .ok_or_else(|| fail(format!("I can't find one app called {value}.")))?,
        _ => value.to_string(),
    };
    Ok(named(kind, spoken, target))
}

/// The start two notes about one thing share: "my wifi name is".
fn subject(note: &str) -> Option<String> {
    let rest = after(note, &["my", "our", "mera", "meri", "mere"])?;
    let (name, _) = cut(rest, &["is", "are"])?;
    Some(clean(name).to_lowercase())
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !EMPTY_WORDS.contains(w))
        .map(str::to_string)
        .collect()
}

/// The one row the words mean.
fn meant(text: &str, ctx: &Ctx) -> Result<MemoryRow, SkillError> {
    let asked = words(text);
    let mut rows = ctx.memory.rows();
    rows.retain(|r| {
        let has = words(&r.what.shown());
        !asked.is_empty() && asked.iter().all(|w| has.contains(w))
    });
    match &rows[..] {
        [one] => Ok(one.clone()),
        [] => Err(fail(format!(
            "I don't have anything about {}.",
            clean(text)
        ))),
        many => Err(fail(format!("Which one: {}?", listed(many)))),
    }
}

fn listed(rows: &[MemoryRow]) -> String {
    let all: Vec<String> = rows.iter().map(|r| r.what.shown()).collect();
    short_list(&all)
}

fn short_list(all: &[String]) -> String {
    let mut text = all
        .iter()
        .take(LISTED)
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if let Some(more) = all.len().checked_sub(LISTED).filter(|n| *n > 0) {
        text.push_str(&format!("; and {more} more"));
    }
    text
}

fn what(args: &Args) -> Result<&str, SkillError> {
    said(args, "what")?.ok_or_else(|| fail("Say what.".into()))
}

fn on(args: &Args) -> bool {
    matches!(args.get("state").map(|a| a.value()), Some(ArgValue::Enum(s)) if s == "on")
}

impl Skill for Keeper {
    fn manifest(&self) -> &Manifest {
        static ALL: [OnceLock<Manifest>; 5] = [const { OnceLock::new() }; 5];
        let i = match self {
            Keeper::Save => 0,
            Keeper::Recall => 1,
            Keeper::Forget => 2,
            Keeper::ForgetAll => 3,
            Keeper::Learning => 4,
        };
        crate::manifest(&ALL[i], MANIFESTS[i])
    }

    fn check(&self, args: &Args, ctx: &Ctx) -> Result<Precheck, SkillError> {
        match self {
            Keeper::Save => drop(read(what(args)?, ctx)?),
            Keeper::Forget => drop(meant(what(args)?, ctx)?),
            _ => {}
        }
        let count = ctx.memory.rows().len() as u64;
        Ok(Precheck {
            ok: true,
            warnings: Vec::new(),
            needs_foreground: false,
            locks: Vec::new(),
            sizes: None,
            // The card is asked again if what would go has changed since.
            target: matches!(self, Keeper::ForgetAll)
                .then(|| Fingerprint::Paths(vec![(PathBuf::from("memory"), count)])),
            looked_at: None,
        })
    }

    fn preview(&self, args: &Args, ctx: &Ctx) -> Result<Preview, SkillError> {
        let (title, line, class) = match self {
            Keeper::Save => (
                "Remember this",
                read(what(args)?, ctx)?.shown(),
                ActionClass::LocalUndoable,
            ),
            Keeper::Recall => ("What I know", String::new(), ActionClass::Navigate),
            Keeper::Forget => (
                "Forget this",
                meant(what(args)?, ctx)?.what.shown(),
                ActionClass::LocalUndoable,
            ),
            Keeper::ForgetAll => (
                "Forget everything",
                "Every name, note and undo I keep goes for good. Your files stay.".into(),
                ActionClass::Destructive,
            ),
            Keeper::Learning => ("Change learning", String::new(), ActionClass::LocalUndoable),
        };
        Ok(Preview {
            title: UserText(title.into()),
            lines: vec![PreviewLine::Kv("What".into(), line)],
            full_text: None,
            target: None,
            class,
        })
    }

    fn run(&self, args: &Args, ctx: &Ctx) -> Result<Outcome, SkillError> {
        let (summary, undo) = match self {
            Keeper::Save => {
                let learn = read(what(args)?, ctx)?;
                let old: Vec<MemoryRow> = match &learn {
                    Learn::Note(text) => {
                        let about = subject(text);
                        let same = |r: &MemoryRow| matches!(&r.what, Learn::Note(t) if about.is_some() && subject(t) == about && t != text);
                        ctx.memory.rows().into_iter().filter(same).collect()
                    }
                    Learn::Name { .. } | Learn::Way(_) => Vec::new(),
                };
                let mut kept = ctx.memory.learn(&learn, true).map_err(why)?;
                kept.replaced
                    .extend(old.into_iter().filter(|r| ctx.memory.forget(&r.id)));
                let undo = UndoRecord::Many(vec![
                    UndoRecord::Forgot(kept.replaced),
                    UndoRecord::Learned(kept.id),
                ]);
                (format!("I'll remember: {}", learn.shown()), Some(undo))
            }
            Keeper::Recall => {
                let found = match said(args, "about")? {
                    Some(about) => ctx.memory.about(about),
                    None => ctx.memory.rows().iter().map(|r| r.what.shown()).collect(),
                };
                let line = if found.is_empty() {
                    "I don't know anything about that yet. Tell me with \"remember that\".".into()
                } else {
                    short_list(&found)
                };
                (line, None)
            }
            Keeper::Forget => {
                let row = meant(what(args)?, ctx)?;
                if !ctx.memory.forget(&row.id) {
                    return Err(why(NotKept::Unavailable));
                }
                let line = format!("Forgot: {}", row.what.shown());
                (line, Some(UndoRecord::Forgot(vec![row])))
            }
            Keeper::ForgetAll => {
                let gone = ctx.memory.forget_everything();
                gone.map_err(|_| {
                    fail("I couldn't clear all of it, so some may remain. Try again.".into())
                })?;
                ("I've forgotten everything.".into(), None)
            }
            Keeper::Learning => {
                ctx.memory.set_learning(on(args)).map_err(why)?;
                let line = if on(args) {
                    "I'll learn from what you do, on this PC only."
                } else {
                    "I've stopped learning. What you tell me to remember, I still keep."
                };
                (line.into(), None)
            }
        };
        Ok(Outcome {
            output: matches!(self, Keeper::Recall).then(|| summary.clone()),
            summary: UserText(summary),
            undo,
            verify_hint: None,
        })
    }

    fn verify(&self, _: &Outcome, ctx: &Ctx) -> Result<Verified, SkillError> {
        Ok(match self {
            Keeper::ForgetAll if !ctx.memory.rows().is_empty() => {
                Verified::No(UserText("Some of it is still there. Try again.".into()))
            }
            _ => Verified::Yes,
        })
    }

    fn undo(&self, rec: &UndoRecord, ctx: &Ctx) -> Result<(), SkillError> {
        match rec {
            UndoRecord::Many(all) => all.iter().rev().try_for_each(|r| self.undo(r, ctx)),
            UndoRecord::Learned(id) => {
                ctx.memory.forget(id);
                Ok(())
            }
            UndoRecord::Forgot(rows) => rows
                .iter()
                .try_for_each(|r| ctx.memory.learn(&r.what, true).map(|_| ()).map_err(why)),
            _ => Err(fail("There is nothing to undo.".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use cay_platform::InstalledApp;
    use cay_platform::KnownFolder;
    use cay_platform::disk::DiskFiles;
    use cay_skill_api::memory::{Kept, MemoryId, MemoryView};

    use super::*;
    use crate::test_support::{World, args, said as by_user};

    #[derive(Default)]
    struct Book(Mutex<Vec<MemoryRow>>);

    impl MemoryView for Book {
        fn learn(&self, what: &Learn, _: bool) -> Result<Kept, NotKept> {
            let mut rows = self.0.lock().unwrap();
            let id = MemoryId::Name(rows.len() as i64 + 1);
            rows.push(MemoryRow {
                id: id.clone(),
                what: what.clone(),
            });
            Ok(Kept {
                id,
                replaced: Vec::new(),
            })
        }
        fn rows(&self) -> Vec<MemoryRow> {
            self.0.lock().unwrap().clone()
        }
        fn forget(&self, id: &MemoryId) -> bool {
            let mut rows = self.0.lock().unwrap();
            let n = rows.len();
            rows.retain(|r| r.id != *id);
            rows.len() < n
        }
    }

    struct T {
        root: PathBuf,
        w: World,
        book: Book,
    }

    impl Drop for T {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn t(name: &str) -> T {
        let root = std::env::temp_dir().join(format!("cay-mem-{}-{name}", std::process::id()));
        let mut w = World::new();
        w.platform.files = Box::new(DiskFiles::new(&root));
        for (k, name) in [
            (KnownFolder::Desktop, "Desktop"),
            (KnownFolder::Documents, "Documents"),
            (KnownFolder::Downloads, "Downloads"),
        ] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            w.fakes.shell.state().folders.insert(k, root.join(name));
        }
        std::fs::create_dir_all(root.join("Documents").join("uni")).unwrap();
        w.fakes.shell.state().apps = vec![InstalledApp {
            id: "vs".into(),
            name: "Visual Studio Code".into(),
            exe: None,
        }];
        T {
            root,
            w,
            book: Book::default(),
        }
    }

    impl T {
        fn run(&self, k: Keeper, what: &str) -> Result<Outcome, String> {
            let mut ctx = self.w.ctx();
            ctx.memory = &self.book;
            let a = args(vec![("what", ArgValue::Text(what.into()), by_user())]);
            k.check(&a, &ctx)
                .and_then(|_| k.run(&a, &ctx))
                .map_err(|e| match e {
                    SkillError::Precondition(u) => u.0,
                    other => format!("{other:?}"),
                })
        }
        fn undo(&self, k: Keeper, out: &Outcome) {
            let mut ctx = self.w.ctx();
            ctx.memory = &self.book;
            k.undo(out.undo.as_ref().unwrap(), &ctx).unwrap();
        }
        fn shown(&self) -> Vec<String> {
            self.book.rows().iter().map(|r| r.what.shown()).collect()
        }
    }

    #[test]
    fn a_name_for_a_thing_is_kept_as_one_and_anything_else_as_said() {
        let t = t("kinds");
        let uni = t.root.join("Documents").join("uni").display().to_string();
        let downloads = t.root.join("Downloads").display().to_string();
        for (said, want) in [
            (
                "my thesis folder is documents/uni",
                format!("your thesis folder is {uni}"),
            ),
            (
                "my projects folder is uni in documents.",
                format!("your projects folder is {uni}"),
            ),
            (
                "I keep my bills in downloads",
                format!("your bills folder is {downloads}"),
            ),
            (
                "when I say vs I mean visual studio code",
                "your vs app is Visual Studio Code".into(),
            ),
            (
                "when I say stuff I mean downloads",
                format!("your stuff folder is {downloads}"),
            ),
            (
                "when I say mummy I mean Mata Z on WhatsApp",
                "mummy is Mata Z on WhatsApp".into(),
            ),
            (
                "my mummy's WhatsApp is saved as Mata Z",
                "mummy is Mata Z on WhatsApp".into(),
            ),
            (
                "mummy is saved as Mata Z on WhatsApp",
                "mummy is Mata Z on WhatsApp".into(),
            ),
            (
                "my college Chrome profile is a@b.in",
                "your college chrome profile is a@b.in".into(),
            ),
            (
                "my main steam account is someone",
                "your main steam account is someone".into(),
            ),
            (
                "I like dark mode everywhere",
                "I like dark mode everywhere".into(),
            ),
            (
                "my sister's name is Asha",
                "my sister's name is Asha".into(),
            ),
        ] {
            let out = t.run(Keeper::Save, said).unwrap();
            assert_eq!(out.summary.0, format!("I'll remember: {want}"), "{said}");
            // Settings offers it for a change as a sentence that means the same.
            let kept = t.book.rows().pop().unwrap().what;
            t.run(Keeper::Save, &kept.said().unwrap()).unwrap();
            assert!(t.book.rows().pop().unwrap().what == kept, "{said}");
        }
        let none = t
            .run(Keeper::Save, "my notes folder is nowhere at all")
            .unwrap_err();
        assert!(none.contains("can't find"), "{none}");
    }

    #[test]
    fn a_newer_note_on_the_same_thing_replaces_the_old_and_undo_brings_it_back() {
        let t = t("replace");
        t.run(Keeper::Save, "my bus is the 8 am one").unwrap();
        let out = t.run(Keeper::Save, "My bus is the 9 am one").unwrap();
        assert_eq!(t.shown(), ["My bus is the 9 am one"]);
        t.undo(Keeper::Save, &out);
        assert_eq!(t.shown(), ["my bus is the 8 am one"]);
    }

    #[test]
    fn forget_takes_the_one_meant_and_undo_keeps_it_again() {
        let t = t("forget");
        t.run(Keeper::Save, "my bus is the 8 am one").unwrap();
        t.run(Keeper::Save, "my bus card is in the drawer").unwrap();
        assert!(
            t.run(Keeper::Forget, "my bus")
                .unwrap_err()
                .starts_with("Which one")
        );
        assert!(
            t.run(Keeper::Forget, "my car")
                .unwrap_err()
                .contains("anything about my car")
        );
        let out = t.run(Keeper::Forget, "my bus card").unwrap();
        assert_eq!(t.shown(), ["my bus is the 8 am one"]);
        t.undo(Keeper::Forget, &out);
        assert_eq!(t.shown().len(), 2);
    }
}
