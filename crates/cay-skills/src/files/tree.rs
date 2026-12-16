//! Reading, copying and zipping files and folders. Links are never followed, copied or zipped, and what
//! is written is staged beside its place and renamed there, so a stopped run leaves nothing under a real
//! name.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use cay_platform::{PlatformError, STAGING_SUFFIX};
use cay_skill_api::skill::{Ctx, SkillError};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

use crate::fs::{fail, numbered};

/// A size is read from at most this many entries, so a preview always comes soon (est.).
const MAX_SIZED: usize = 200_000;
/// `name (2)` to `name (LAST)` are tried before giving up.
const LAST: u32 = 99;
const CHUNK: usize = 256 * 1024;

fn stopped(ctx: &Ctx) -> Result<(), SkillError> {
    if ctx.cancel.is_cancelled() {
        return Err(SkillError::Cancelled);
    }
    if Instant::now() > ctx.deadline {
        return Err(SkillError::Timeout);
    }
    Ok(())
}

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Everything below `root`, folders before what is in them, each as a path from `root`.
fn walk(
    root: &Path,
    each: &mut dyn FnMut(&Path, &fs::Metadata) -> Result<bool, SkillError>,
) -> Result<(), SkillError> {
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        let at = root.join(&dir);
        let entries = fs::read_dir(&at).map_err(|_| cannot_read(&at))?;
        for entry in entries {
            let entry = entry.map_err(|_| cannot_read(&at))?;
            let meta = entry.metadata().map_err(|_| cannot_read(&entry.path()))?;
            if meta.is_symlink() {
                continue;
            }
            let below = dir.join(entry.file_name());
            if !each(&below, &meta)? {
                return Ok(());
            }
            if meta.is_dir() {
                stack.push(below);
            }
        }
    }
    Ok(())
}

fn cannot_read(path: &Path) -> SkillError {
    fail(format!("I couldn't read {}, so I stopped.", path.display()))
}

/// The bytes in `path`. What cannot be read counts for nothing here.
pub fn size(path: &Path, ctx: &Ctx) -> Result<u64, SkillError> {
    let meta = fs::symlink_metadata(path).map_err(|_| cannot_read(path))?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let (mut bytes, mut seen) = (0, 0);
    let walked = walk(path, &mut |_, m| {
        stopped(ctx)?;
        seen += 1;
        if m.is_file() {
            bytes += m.len();
        }
        Ok(seen < MAX_SIZED)
    });
    match walked {
        Err(e @ (SkillError::Cancelled | SkillError::Timeout)) => Err(e),
        _ => Ok(bytes),
    }
}

/// Copies through `write`, asking between chunks whether to stop.
fn pour(from: &Path, to: &mut dyn Write, ctx: &Ctx) -> Result<(), SkillError> {
    let mut from_file = File::open(from).map_err(|_| cannot_read(from))?;
    let mut chunk = vec![0; CHUNK];
    loop {
        stopped(ctx)?;
        match from_file.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => to.write_all(&chunk[..n]).map_err(|e| cannot_write(&e))?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(cannot_read(from)),
        }
    }
}

fn cannot_write(e: &io::Error) -> SkillError {
    fail(match e.kind() {
        io::ErrorKind::StorageFull => {
            "There isn't enough space on that drive, so I stopped.".into()
        }
        _ => "I couldn't write there, so I stopped.".into(),
    })
}

/// A staging path for `name` in `dir` that nothing has.
fn staging(dir: &Path, name: &str) -> PathBuf {
    let mut at = dir.join(format!(".{name}{STAGING_SUFFIX}"));
    let mut n = 2;
    while at.symlink_metadata().is_ok() && n <= LAST {
        at = dir.join(format!(".{name} {n}{STAGING_SUFFIX}"));
        n += 1;
    }
    at
}

/// Gives what was staged its name, or `name (2)` and so on when that is taken and `number` says so.
fn place(
    staged: &Path,
    dir: &Path,
    (stem, ext): (&str, &str),
    number: bool,
    ctx: &Ctx,
) -> Result<PathBuf, SkillError> {
    for n in 1..=if number { LAST } else { 1 } {
        let to = dir.join(format!("{}{ext}", numbered(stem, n)));
        match ctx.platform.files.rename_no_replace(staged, &to) {
            Ok(()) => return Ok(to),
            Err(PlatformError::Busy) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(fail(format!(
        "There's already {stem}{ext} in {}.",
        dir.display()
    )))
}

/// "report.pdf" as "report" and ".pdf". A folder's name has no extension.
fn split(path: &Path) -> (String, String) {
    let name = name(path);
    match Path::new(&name).extension() {
        Some(x) if !path.is_dir() => {
            let ext = format!(".{}", x.to_string_lossy());
            (name[..name.len() - ext.len()].to_string(), ext)
        }
        _ => (name, String::new()),
    }
}

/// Copies `from` into `dir`, whole or not at all.
pub fn copy(from: &Path, dir: &Path, number: bool, ctx: &Ctx) -> Result<PathBuf, SkillError> {
    let (stem, ext) = split(from);
    let staged = staging(dir, &name(from));
    let done =
        copy_to(from, &staged, ctx).and_then(|()| place(&staged, dir, (&stem, &ext), number, ctx));
    if done.is_err() {
        // Only what this run made: `staging` gave a path nothing had.
        let _ = if staged.is_dir() {
            fs::remove_dir_all(&staged)
        } else {
            fs::remove_file(&staged)
        };
    }
    done
}

fn copy_file(from: &Path, to: &Path, ctx: &Ctx) -> Result<(), SkillError> {
    let mut out = File::create_new(to).map_err(|e| cannot_write(&e))?;
    pour(from, &mut out, ctx)?;
    if let Ok(at) = fs::metadata(from).and_then(|m| m.modified()) {
        let _ = out.set_modified(at);
    }
    Ok(())
}

fn copy_to(from: &Path, to: &Path, ctx: &Ctx) -> Result<(), SkillError> {
    if !from.is_dir() {
        return copy_file(from, to, ctx);
    }
    fs::create_dir(to).map_err(|e| cannot_write(&e))?;
    walk(from, &mut |below, meta| {
        stopped(ctx)?;
        let to = to.join(below);
        if meta.is_dir() {
            fs::create_dir(&to).map_err(|e| cannot_write(&e))?;
        } else {
            copy_file(&from.join(below), &to, ctx)?;
        }
        Ok(true)
    })
}

/// Zips `from` beside itself and returns the zip and how many entries it holds. A folder keeps its own
/// name at the top, so unpacking never spills files.
pub fn zip(from: &Path, ctx: &Ctx) -> Result<(PathBuf, usize), SkillError> {
    let dir = from
        .parent()
        .ok_or_else(|| fail("I can't zip a whole drive.".into()))?;
    let (stem, _) = split(from);
    let staged = staging(dir, &format!("{stem}.zip"));
    let done = write_zip(from, &staged, ctx)
        .and_then(|n| Ok((place(&staged, dir, (&stem, ".zip"), true, ctx)?, n)));
    if done.is_err() {
        let _ = fs::remove_file(&staged);
    }
    done
}

fn write_zip(from: &Path, to: &Path, ctx: &Ctx) -> Result<usize, SkillError> {
    let bad = |e: zip::result::ZipError| match e {
        zip::result::ZipError::Io(e) => cannot_write(&e),
        _ => fail(format!("I couldn't zip {}.", name(from))),
    };
    let out = File::create_new(to).map_err(|e| cannot_write(&e))?;
    let mut zip = ZipWriter::new(BufWriter::with_capacity(CHUNK, out));
    let options = |meta: &fs::Metadata| {
        let at = meta.modified().ok().and_then(dos_time).unwrap_or_default();
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(at)
            .large_file(meta.len() >= u64::from(u32::MAX))
    };
    let top = name(from);
    let mut n = 1;
    let meta = fs::metadata(from).map_err(|_| cannot_read(from))?;
    if meta.is_dir() {
        zip.add_directory(top.as_str(), options(&meta))
            .map_err(bad)?;
        walk(from, &mut |below, meta| {
            stopped(ctx)?;
            let entry = format!("{top}/{}", below.to_string_lossy().replace('\\', "/"));
            if meta.is_dir() {
                zip.add_directory(entry, options(meta)).map_err(bad)?;
            } else {
                zip.start_file(entry, options(meta)).map_err(bad)?;
                pour(&from.join(below), &mut zip, ctx)?;
            }
            n += 1;
            Ok(true)
        })?;
    } else {
        zip.start_file(top.as_str(), options(&meta)).map_err(bad)?;
        pour(from, &mut zip, ctx)?;
    }
    let out = zip.finish().map_err(bad)?;
    let file = out.into_inner().map_err(|e| cannot_write(e.error()))?;
    file.sync_all().map_err(|e| cannot_write(&e))?;
    Ok(n)
}

/// How many entries the zip at `path` lists, or `None` if it does not open.
pub fn entries(path: &Path) -> Option<usize> {
    let file = BufReader::new(File::open(path).ok()?);
    ZipArchive::new(file).ok().map(|z| z.len())
}

/// A zip's own form of a time. It has no zone; this writes UTC, since `std` knows no other.
fn dos_time(at: SystemTime) -> Option<DateTime> {
    let secs = at.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    // The civil date of a day number, by Howard Hinnant's algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    DateTime::from_date_and_time(
        u16::try_from(year).ok()?,
        month as u8,
        day as u8,
        (rest / 3600) as u8,
        (rest / 60 % 60) as u8,
        (rest % 60) as u8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_zip_time_is_the_civil_date() {
        let at = |s| dos_time(UNIX_EPOCH + Duration::from_secs(s)).unwrap();
        let t = at(1_709_210_096);
        assert_eq!((t.year(), t.month(), t.day()), (2024, 2, 29));
        assert_eq!((t.hour(), t.minute(), t.second()), (12, 34, 56));
        let t = at(1_735_689_599);
        assert_eq!((t.year(), t.month(), t.day()), (2024, 12, 31));
    }
}
