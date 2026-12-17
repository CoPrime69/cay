//! Which file or folder the user means by the words they used: a path, a name they taught, a place
//! Windows has, or a search of their own folders. It only reads, and only where the user keeps things:
//! the projects folder, Desktop, Documents, Downloads and the top of their home folder.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cay_platform::{KnownFolder, STAGING_SUFFIX};
use cay_skill_api::args::{Arg, ArgProvenance, ArgValue, Args};
use cay_skill_api::files::{Described, describe};
use cay_skill_api::skill::{Ctx, SkillError};

use crate::fs::fail;

/// How deep a search goes below a folder the user named, and below the places searched when none was.
const DEPTH_WITHIN: usize = 3;
const DEPTH_ANYWHERE: usize = 2;
/// A search reads at most this many entries, so it always ends soon (est.).
const MAX_ENTRIES: usize = 20_000;
/// A shorter name matches only whole: too many names hold two or three letters.
const MIN_PART: usize = 4;
/// "The venv in alpha in projects" is a name in two places, the most read.
const PLACES: usize = 2;
/// How many of several matches are named.
const NAMED: usize = 3;

const DETERMINERS: &[&str] = &[
    "the", "my", "a", "an", "this", "that", "its", "mera", "meri", "mere", "iska", "iski", "iske",
];
const FOLDER_WORDS: &[&str] = &["folder", "folders", "project", "directory", "dir", "repo"];
const FILE_WORDS: &[&str] = &["file", "files", "document"];
const VENV_WORDS: &[&str] = &["venv", "env", "virtualenv", "virtualenvironment"];
/// Never searched below: big, and nothing in them is asked for by name.
const CLOSED: &[&str] = &["node_modules", "appdata", "site-packages", "__pycache__"];

/// Said between a thing and where it is ("notes in documents"), and the other way round ("project A ka
/// venv").
const THING_FIRST: &[&str] = &["in", "inside", "from", "within", "under", "on", "of"];
const PLACE_FIRST: &[&str] = &["ka", "ki", "ke", "mein", "se", "wala", "wali", "wale"];

const ALL_WORDS: &[&str] = &[
    "all",
    "every",
    "everything",
    "saare",
    "saari",
    "sare",
    "sab",
];
const TYPES: &[(&[&str], &[&str])] = &[
    (&["pdf", "pdfs"], &["pdf"]),
    (&["zip", "zips"], &["zip", "7z", "rar"]),
    (
        &[
            "image",
            "images",
            "photo",
            "photos",
            "picture",
            "pictures",
            "screenshot",
            "screenshots",
        ],
        &["png", "jpg", "jpeg", "webp", "gif", "bmp", "heic"],
    ),
    (&["video", "videos"], &["mp4", "mkv", "mov", "avi", "webm"]),
    (&["text"], &["txt", "md"]),
    (&["word"], &["doc", "docx"]),
    (&["installer", "installers"], &["exe", "msi"]),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Any,
    Folder,
    File,
}

/// A name in the form names are compared in: "Weather-Bot", "weather bot" and "weather_bot" are one.
fn key(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || "\"',.?!;:“”‘’".contains(c) && c != '.')
        .trim_end_matches(['.', ','])
}

fn lower(word: &str) -> String {
    trimmed(word).to_lowercase()
}

/// The folder projects go in: the one saved, else `Projects` on the Desktop if it is there.
pub(crate) fn projects_folder(ctx: &Ctx) -> Option<PathBuf> {
    if let Some(p) = ctx.memory.place("projects", None) {
        return Some(p.into());
    }
    let desktop = ctx.platform.shell.known_folder(KnownFolder::Desktop).ok()?;
    Some(desktop.join("Projects")).filter(|p| p.is_dir())
}

/// The user's home folder, which holds the Desktop unless that was moved.
fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn known(ctx: &Ctx, name: &str) -> Option<PathBuf> {
    let folder = match name {
        "desktop" => KnownFolder::Desktop,
        "documents" | "mydocuments" => KnownFolder::Documents,
        "downloads" | "download" => KnownFolder::Downloads,
        "projects" => return projects_folder(ctx),
        _ => return None,
    };
    ctx.platform.shell.known_folder(folder).ok()
}

/// Windows' own folders and the ones everything else is kept in, which no command may delete, move or
/// rename.
pub(crate) fn protected(path: &Path, ctx: &Ctx) -> bool {
    let shell = &ctx.platform.shell;
    let mut kept: Vec<PathBuf> = [
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Downloads,
        KnownFolder::LocalAppData,
        KnownFolder::RoamingAppData,
    ]
    .into_iter()
    .filter_map(|k| shell.known_folder(k).ok())
    .collect();
    kept.extend(home());
    kept.extend(projects_folder(ctx));
    let path = plain(path);
    let holds_one = kept.iter().any(|k| plain(k).starts_with(&path));
    let system = [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .any(|s| path.starts_with(plain(Path::new(&s))));
    path.parent().is_none() || holds_one || system
}

/// Windows paths compare without case.
fn plain(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(absolute.to_string_lossy().to_lowercase())
}

/// What the words name, as names to look for, best first.
fn wanted(text: &str) -> Vec<(String, Kind)> {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    while words.len() > 1 && DETERMINERS.contains(&&*lower(words[0])) {
        words.remove(0);
    }
    let mut out = vec![(key(&words.concat()), Kind::Any)];
    let kind = |w: &str| {
        if FOLDER_WORDS.contains(&&*lower(w)) {
            Some(Kind::Folder)
        } else {
            FILE_WORDS.contains(&&*lower(w)).then_some(Kind::File)
        }
    };
    if let [rest @ .., last] = &words[..]
        && !rest.is_empty()
        && let Some(kind) = kind(last)
    {
        out.push((key(&rest.concat()), kind));
    }
    if let [first, rest @ ..] = &words[..]
        && !rest.is_empty()
        && let Some(kind) = kind(first)
    {
        // "folder called notes"
        let rest = match rest {
            [called, name @ ..]
                if !name.is_empty() && ["called", "named"].contains(&&*lower(called)) =>
            {
                name
            }
            all => all,
        };
        out.push((key(&rest.concat()), kind));
    }
    out.retain(|(name, _)| !name.is_empty());
    out
}

struct Search<'a, 'c> {
    ctx: &'a Ctx<'c>,
    left: usize,
}

impl Search<'_, '_> {
    /// Everything that matches best: an exact name before a name without its extension, and either
    /// before a longer name that holds the words, which counts only if `parts`.
    fn look(
        &mut self,
        wanted: &[(String, Kind)],
        roots: &[(PathBuf, usize)],
        parts: bool,
    ) -> Result<Vec<PathBuf>, SkillError> {
        let mut best: Option<(usize, usize)> = None;
        let mut found: Vec<PathBuf> = Vec::new();
        for (root, depth) in roots {
            let mut queue = VecDeque::from([(root.clone(), 1)]);
            while let Some((dir, at)) = queue.pop_front() {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    if self.ctx.cancel.is_cancelled() {
                        return Err(SkillError::Cancelled);
                    }
                    if self.left == 0 {
                        break;
                    }
                    self.left -= 1;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let Ok(kind) = entry.file_type() else {
                        continue;
                    };
                    if kind.is_symlink() || name.ends_with(STAGING_SUFFIX) {
                        continue;
                    }
                    let path = entry.path();
                    let venv = kind.is_dir() && path.join("pyvenv.cfg").is_file();
                    if let Some(rank) = rank(wanted, &name, kind.is_dir(), venv, parts) {
                        let score = (rank, at);
                        if best.is_none_or(|b| score < b) {
                            best = Some(score);
                            found.clear();
                        }
                        if best == Some(score) && !found.iter().any(|f| plain(f) == plain(&path)) {
                            found.push(path.clone());
                        }
                    }
                    let closed = name.starts_with(['.', '$'])
                        || CLOSED.contains(&&*name.to_lowercase())
                        || venv;
                    if kind.is_dir() && at < *depth && !closed {
                        queue.push_back((path, at + 1));
                    }
                }
            }
        }
        Ok(found)
    }
}

fn rank(
    wanted: &[(String, Kind)],
    name: &str,
    dir: bool,
    venv: bool,
    parts: bool,
) -> Option<usize> {
    let whole = key(name);
    let stem = Path::new(name)
        .file_stem()
        .map_or_else(String::new, |s| key(&s.to_string_lossy()));
    let fits = |k: &Kind| *k == Kind::Any || (*k == Kind::Folder) == dir;
    for (i, (want, kind)) in wanted.iter().enumerate() {
        if !fits(kind) {
            continue;
        }
        if *want == whole || (venv && VENV_WORDS.contains(&&**want)) {
            return Some(i * 2);
        }
        if !dir && *want == stem {
            return Some(i * 2 + 1);
        }
    }
    let part = |(want, kind): &(String, Kind)| {
        fits(kind) && want.chars().count() >= MIN_PART && whole.contains(want.as_str())
    };
    (parts && wanted.iter().any(part)).then_some(usize::MAX)
}

/// The places searched when the user named none, each once and never below another.
fn anywhere(text: &str, ctx: &Ctx) -> Vec<Vec<(PathBuf, usize)>> {
    let projects: Vec<_> = projects_folder(ctx)
        .map(|p| (p, DEPTH_ANYWHERE))
        .into_iter()
        .collect();
    let mut all = projects.clone();
    for k in [
        KnownFolder::Desktop,
        KnownFolder::Documents,
        KnownFolder::Downloads,
    ] {
        if let Ok(p) = ctx.platform.shell.known_folder(k) {
            all.push((p, DEPTH_ANYWHERE));
        }
    }
    // Only when the Desktop is in it, so a test or a moved profile never reaches someone's real home.
    let holds_desktop = |h: &PathBuf| {
        ctx.platform
            .shell
            .known_folder(KnownFolder::Desktop)
            .is_ok_and(|d| plain(&d).starts_with(plain(h)))
    };
    if let Some(h) = home().filter(holds_desktop) {
        all.push((h, 1));
    }
    let says_project = text.split_whitespace().any(|w| lower(w) == "project");
    if says_project && !projects.is_empty() {
        vec![projects, all]
    } else {
        vec![all]
    }
}

/// A path the words are: written out, or a name that means one place.
fn direct(text: &str, ctx: &Ctx) -> Option<PathBuf> {
    let text = trimmed(text);
    let path = Path::new(text);
    // "C:" alone is the current folder of that drive, so only a whole path counts.
    if path.is_absolute() && path.exists() {
        return Some(path.to_path_buf());
    }
    // "documents/uni" starts at a folder that has a name.
    if let Some((first, rest)) = text.split_once(['/', '\\'])
        && let Some(at) = direct(first, ctx)
    {
        return Some(rest.split(['/', '\\']).fold(at, |p, part| p.join(part)))
            .filter(|p| p.exists() && !rest.contains(".."));
    }
    let names = wanted(text);
    let alias = ctx
        .memory
        .aliases("folder")
        .into_iter()
        .filter(|(_, _, _, negative)| !negative)
        .find(|(_, spoken, _, _)| {
            let spoken = wanted(spoken);
            names
                .iter()
                .any(|(n, _)| spoken.iter().any(|(s, _)| s == n))
        })
        .map(|(_, _, target, _)| PathBuf::from(target))
        .filter(|p| p.exists());
    alias.or_else(|| names.iter().find_map(|(n, _)| known(ctx, n)))
}

/// "X in Y" and "Y ka X" as (X, Y), the last such word first, then "Y's X".
fn with_place(text: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut out = Vec::new();
    for i in (1..words.len().saturating_sub(1)).rev() {
        let (before, after) = (words[..i].join(" "), words[i + 1..].join(" "));
        let w = lower(words[i]);
        if THING_FIRST.contains(&&*w) {
            out.push((before, after));
        } else if PLACE_FIRST.contains(&&*w) {
            out.push((after, before));
        }
    }
    for i in (0..words.len().saturating_sub(1)).rev() {
        if let Some(owner) = words[i].strip_suffix("'s").or(words[i].strip_suffix("’s")) {
            let place = [&words[..i], &[owner]].concat().join(" ");
            out.push((words[i + 1..].join(" "), place));
        }
    }
    out
}

fn search(
    text: &str,
    within: Option<&Path>,
    ctx: &Ctx,
    parts: bool,
) -> Result<Vec<PathBuf>, SkillError> {
    if let Some(p) = direct(text, ctx)
        && (within.is_none() || Path::new(trimmed(text)).is_absolute())
    {
        return Ok(vec![p]);
    }
    let wanted = wanted(text);
    let mut s = Search {
        ctx,
        left: MAX_ENTRIES,
    };
    if let Some(dir) = within {
        return s.look(&wanted, &[(dir.to_path_buf(), DEPTH_WITHIN)], parts);
    }
    for roots in anywhere(text, ctx) {
        let found = s.look(&wanted, &roots, parts)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// Every reading of one name, exact ones first.
fn matches(text: &str, within: Option<&Path>, ctx: &Ctx) -> Result<Vec<PathBuf>, SkillError> {
    for parts in [false, true] {
        let found = read_as(text, within, ctx, parts, PLACES)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// The whole text as a name, else as a name in a place, which may itself be in up to `places` more.
fn read_as(
    text: &str,
    within: Option<&Path>,
    ctx: &Ctx,
    parts: bool,
    places: usize,
) -> Result<Vec<PathBuf>, SkillError> {
    let found = search(text, within, ctx, parts)?;
    if !found.is_empty() || places == 0 {
        return Ok(found);
    }
    for (thing, place) in with_place(text) {
        let place = read_as(&place, within, ctx, parts, places - 1)?;
        let [place] = &place[..] else { continue };
        if !place.is_dir() {
            continue;
        }
        let found = match all_of(&thing, Some(place)) {
            Some(all) => all?,
            None => search(&thing, Some(place), ctx, parts)?,
        };
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// Longer words after "all the" are part of a name.
const MAX_EXT: usize = 4;

/// "all the pdfs" of a folder: what is in it, not below it. `None` if the words are a name.
fn all_of(text: &str, folder: Option<&Path>) -> Option<Result<Vec<PathBuf>, SkillError>> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(lower)
        .filter(|w| !DETERMINERS.contains(&&**w))
        .collect();
    let [all, rest @ ..] = &words[..] else {
        return None;
    };
    if !ALL_WORDS.contains(&&**all) {
        return None;
    }
    let mut dirs = None;
    let mut types: Vec<&str> = Vec::new();
    for w in rest {
        if let Some((_, exts)) = TYPES.iter().find(|(names, _)| names.contains(&&**w)) {
            types.extend(*exts);
        } else if FILE_WORDS.contains(&&**w) {
            dirs = Some(false);
        } else if FOLDER_WORDS.contains(&&**w) {
            dirs = Some(true);
        } else {
            // "pngs", ".py files": any other short word is an extension.
            let ext = w.trim_start_matches('.');
            let ext = ext.strip_suffix('s').unwrap_or(ext);
            if !(2..=MAX_EXT).contains(&ext.len()) {
                return None;
            }
            types.push(ext);
        }
    }
    let Some(folder) = folder else {
        return Some(Err(fail("Say which folder they are in.".into())));
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return Some(Err(cant_open(folder)));
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let ext = Path::new(&name).extension().map(|x| x.to_string_lossy());
            let typed = types.is_empty() || ext.is_some_and(|x| types.contains(&&*x));
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            let kind = if types.is_empty() { dirs } else { Some(false) };
            // Windows keeps one in many folders to remember how they look.
            name != "desktop.ini"
                && typed
                && kind.is_none_or(|d| d == is_dir)
                && e.file_type().is_ok_and(|t| !t.is_symlink())
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    Some(Ok(found))
}

fn listed(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths
        .iter()
        .take(NAMED)
        .map(|p| p.display().to_string())
        .collect();
    shown.join(", ")
}

fn one_of(text: &str, found: Vec<PathBuf>, within: Option<&Path>) -> Result<PathBuf, SkillError> {
    let name = trimmed(text);
    match &found[..] {
        [one] => Ok(one.clone()),
        [] => Err(fail(match within {
            Some(w) => format!("I can't find {name} in {}.", w.display()),
            None => format!("I can't find {name}. Say which folder it's in."),
        })),
        many => Err(fail(format!(
            "I found {} called {name}: {}. Say which folder it's in.",
            many.len(),
            listed(many)
        ))),
    }
}

/// The one folder the words name.
pub(crate) fn folder(text: &str, within: Option<&Path>, ctx: &Ctx) -> Result<PathBuf, SkillError> {
    let found: Vec<PathBuf> = matches(text, within, ctx)?
        .into_iter()
        .filter(|p| p.is_dir())
        .collect();
    one_of(text, found, within)
}

/// Every file or folder the words name: one, a list ("a, b and c") or a kind ("all the pdfs in
/// Downloads"). Each must be found, so a list is never half done.
pub(crate) fn things(
    text: &str,
    within: Option<&Path>,
    ctx: &Ctx,
) -> Result<Vec<PathBuf>, SkillError> {
    if let Some(all) = all_of(text, within) {
        return all.and_then(|found| some(text, found));
    }
    let found = matches(text, within, ctx)?;
    if found.is_empty()
        && let Some(d) = describe(text)
    {
        return described(text, &d, within, ctx);
    }
    let names = names(text);
    let bulk = with_place(text)
        .iter()
        .any(|(t, _)| all_of(t, None).is_some());
    if found.len() == 1 || names.len() == 1 || bulk {
        return if bulk {
            some(text, found)
        } else {
            one_of(text, found, within).map(|p| vec![p])
        };
    }
    let mut out = Vec::new();
    for name in names {
        let found = one_of(&name, matches(&name, within, ctx)?, within)?;
        if !out.contains(&found) {
            out.push(found);
        }
    }
    Ok(out)
}

const DAY: i64 = 24 * 3600;

/// How far this PC's clock is ahead of UTC, in seconds.
fn ahead(ctx: &Ctx) -> i64 {
    let day = i64::from(ctx.platform.shell.time_of_day()) - seconds(SystemTime::now());
    // To a quarter of an hour, between 12 hours behind and 14 ahead, as every zone is.
    let ahead = (day + 450).div_euclid(900) * 900;
    (ahead + DAY / 2 - 900).rem_euclid(DAY) - DAY / 2 + 900
}

fn seconds(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// What a description fits, straight in the folder it names or, without one, where new files land. By
/// when each came to that folder.
fn described(
    text: &str,
    d: &Described,
    within: Option<&Path>,
    ctx: &Ctx,
) -> Result<Vec<PathBuf>, SkillError> {
    let shell = &ctx.platform.shell;
    let dirs: Vec<PathBuf> = if let Some(place) = &d.place {
        vec![folder(place, within, ctx)?]
    } else if let Some(w) = within {
        vec![w.to_path_buf()]
    } else {
        let all = [
            KnownFolder::Downloads,
            KnownFolder::Desktop,
            KnownFolder::Documents,
        ];
        let n = if d.downloaded { 1 } else { all.len() };
        all[..n]
            .iter()
            .filter_map(|k| shell.known_folder(*k).ok())
            .collect()
    };
    let ahead = ahead(ctx);
    let day = |t: SystemTime| (seconds(t) + ahead).div_euclid(DAY);
    let days = match d.when {
        Some(w) => Some(
            w.days(day(SystemTime::now()))
                .ok_or_else(|| fail("There is no such date.".into()))?,
        ),
        None => None,
    };
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for dir in &dirs {
        let entries = fs::read_dir(dir).map_err(|_| cant_open(dir))?;
        for e in entries.flatten() {
            let (Ok(kind), Ok(meta)) = (e.file_type(), e.metadata()) else {
                continue;
            };
            let name = e.file_name().to_string_lossy().to_lowercase();
            let ext = Path::new(&name).extension().map(|x| x.to_string_lossy());
            let typed =
                d.types.is_empty() || !kind.is_dir() && ext.is_some_and(|x| d.types.contains(&&*x));
            let held = key(&name);
            let Ok(came) = meta.created().or_else(|_| meta.modified()) else {
                continue;
            };
            if typed
                && !kind.is_symlink()
                && name != "desktop.ini"
                && !name.ends_with(STAGING_SUFFIX)
                && d.folders.is_none_or(|f| f == kind.is_dir())
                && d.name.iter().all(|w| held.contains(&key(w)))
                && days.as_ref().is_none_or(|r| r.contains(&day(came)))
            {
                found.push((came, e.path()));
            }
        }
    }
    found.sort();
    if !d.oldest {
        found.reverse();
    }
    let found: Vec<PathBuf> = found.into_iter().map(|(_, p)| p).collect();
    let name = trimmed(text);
    let at: Vec<String> = dirs.iter().map(|p| p.display().to_string()).collect();
    let at = at.join(", ");
    match (d.nth, &found[..]) {
        (_, []) => Err(fail(format!(
            "I looked in {at} and nothing fits \"{name}\"."
        ))),
        (Some(n), _) => match n.checked_sub(1).and_then(|i| found.get(i)) {
            Some(p) => Ok(vec![p.clone()]),
            None => Err(fail(format!("Only {} like that are in {at}.", found.len()))),
        },
        (None, [_]) => Ok(found),
        (None, _) if d.all => Ok(found),
        (None, many) => Err(fail(format!(
            "{} fit \"{name}\", the newest first: {}. Say \"the latest\" or part of its name.",
            many.len(),
            listed(many)
        ))),
    }
}

fn cant_open(dir: &Path) -> SkillError {
    fail(format!("I can't open {}.", dir.display()))
}

fn some(text: &str, found: Vec<PathBuf>) -> Result<Vec<PathBuf>, SkillError> {
    if found.is_empty() {
        return Err(fail(format!("There is nothing like {}.", trimmed(text))));
    }
    Ok(found)
}

/// "a, b and c" as its names. A place said once, after the last, is the place of all of them.
fn names(text: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    for w in text.split_whitespace() {
        if ["and", "aur", "&"].contains(&&*lower(w)) {
            out.push(String::new());
            continue;
        }
        let last = out.last_mut().expect("never empty");
        if !last.is_empty() {
            last.push(' ');
        }
        last.push_str(w.trim_end_matches(','));
        if w.ends_with(',') {
            out.push(String::new());
        }
    }
    out.retain(|n| !n.trim().is_empty());
    if let Some((_, place)) = out.last().and_then(|l| {
        with_place(l)
            .into_iter()
            .find(|(t, p)| l.ends_with(p.as_str()) && l.starts_with(t.as_str()))
    }) {
        for n in out.iter_mut() {
            if with_place(n).is_empty() {
                *n = format!("{n} in {place}");
            }
        }
    }
    out
}

/// The text of an argument that says where or what. A page or the screen never names a file.
pub(crate) fn said<'a>(args: &'a Args, name: &str) -> Result<Option<&'a str>, SkillError> {
    let Some(arg) = args.get(name) else {
        return Ok(None);
    };
    let from_user = |a: &Arg| {
        !matches!(
            a.prov(),
            ArgProvenance::Page | ArgProvenance::AppList { .. } | ArgProvenance::Trigger(_)
        )
    };
    match arg.value() {
        ArgValue::Text(t) | ArgValue::Alias(_, t) if from_user(arg) => Ok(Some(t)),
        _ => Err(fail("I can only use a file or folder you named.".into())),
    }
}

/// The folder the `within` argument names, if there is one.
pub(crate) fn within(args: &Args, ctx: &Ctx) -> Result<Option<PathBuf>, SkillError> {
    said(args, "within")?
        .map(|t| folder(t, None, ctx))
        .transpose()
}
