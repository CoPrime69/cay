//! [`Files`] on a real folder a test made, for skills that read and write files themselves: the
//! "Recycle Bin" is another folder, so nothing of the user's is ever touched.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::{Files, PlatformError, RecycleError, RecycleReceipt, Result, STAGING_SUFFIX};

pub struct DiskFiles {
    /// Everything these files may touch. Any other path is a test's mistake, and panics.
    root: PathBuf,
    /// What is in the bin: where it was, and where it is now.
    bin: Mutex<Vec<(PathBuf, PathBuf)>>,
}

impl DiskFiles {
    /// `root` must be a folder the test made for itself.
    pub fn new(root: &Path) -> Arc<DiskFiles> {
        fs::create_dir_all(root.join("bin")).expect("the test's folder can be written");
        Arc::new(DiskFiles {
            root: root.to_path_buf(),
            bin: Mutex::default(),
        })
    }

    fn ours<'a>(&self, path: &'a Path) -> &'a Path {
        assert!(path.starts_with(&self.root), "outside the test's folder");
        path
    }
}

fn error(e: std::io::Error) -> PlatformError {
    match e.kind() {
        ErrorKind::NotFound => PlatformError::NotFound,
        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty => PlatformError::Busy,
        _ => PlatformError::Denied,
    }
}

/// Shared, so a test can start the app twice over one disk.
impl Files for Arc<DiskFiles> {
    fn recycle(
        &self,
        paths: &[PathBuf],
        stop: &mut dyn FnMut() -> bool,
    ) -> std::result::Result<RecycleReceipt, RecycleError> {
        let mut bin = self.bin.lock().expect("no test panicked holding it");
        let mut items = Vec::new();
        for p in paths.iter().take_while(|_| !stop()) {
            let to = self.root.join("bin").join(bin.len().to_string());
            fs::rename(self.ours(p), &to).map_err(error)?;
            bin.push((p.clone(), to));
            items.push((p.clone(), SystemTime::now()));
        }
        Ok(RecycleReceipt { items, size: 0 })
    }

    fn restore(&self, r: &RecycleReceipt) -> Result<()> {
        let mut bin = self.bin.lock().expect("no test panicked holding it");
        for (path, _) in &r.items {
            let at = bin
                .iter()
                .rposition(|(from, to)| from == path && to.exists());
            let (from, to) = &bin[at.ok_or(PlatformError::NotFound)?];
            if from.exists() {
                return Err(PlatformError::Busy);
            }
            fs::rename(to, from).map_err(error)?;
        }
        bin.retain(|(_, to)| to.exists());
        Ok(())
    }

    fn bin_quota(&self, _: &Path) -> Result<u64> {
        Ok(u64::MAX)
    }

    fn create_dir(&self, path: &Path) -> Result<()> {
        fs::create_dir(self.ours(path)).map_err(error)
    }

    fn rename_no_replace(&self, from: &Path, to: &Path) -> Result<()> {
        if self.ours(to).exists() {
            return Err(PlatformError::Busy);
        }
        fs::rename(self.ours(from), to).map_err(error)
    }

    fn dir_is_empty(&self, path: &Path) -> Result<bool> {
        Ok(fs::read_dir(path).map_err(error)?.next().is_none())
    }

    fn remove_staging_dir(&self, path: &Path) -> Result<()> {
        if !path.to_string_lossy().ends_with(STAGING_SUFFIX) {
            return Err(PlatformError::Denied);
        }
        fs::remove_dir(self.ours(path)).map_err(error)
    }

    fn clean_name(&self, raw: &str) -> Option<String> {
        let kept: String = raw.chars().filter(|c| !"/\\:".contains(*c)).collect();
        let name = kept.trim();
        (!name.is_empty()).then(|| name.to_string())
    }
}
