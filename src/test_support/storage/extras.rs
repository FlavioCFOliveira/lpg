//! [`ExtrasStorage`]: files and a directory the crate never creates, added
//! to each database directory (rmp #101).
//!
//! Lucene's `ExtrasFS` adds an `extra0` file or directory to every
//! directory it creates, since operating systems and tools add their own
//! files (`.DS_Store`, `.nfsXXX`), "and see what breaks"
//! (`mockfile/ExtrasFS.java:22-31` @ `3d903e3`). lpg's crate creates no
//! database directory, the application does, and the one directory it
//! creates, `tmp/`, holds only spill files and is emptied at every open
//! (TS-05 Leftovers). So the extras go into each directory where a call
//! first names `CONTROL` or `LOCK`, a database location or a backup
//! target, and never into `tmp/`: [`EXTRA_FILE`] holding [`EXTRA_BYTES`]
//! and the empty directory [`EXTRA_DIR`]. TS-05 says the crate never
//! removes a name it does not create. Adding them is best effort, as in
//! Lucene: a failure is ignored.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::storage::engine::{CONTROL, LOCK};
use crate::storage::spill::TMP;
use crate::storage::{Storage, StorageFile, StorageLock};

/// The extra file's name.
pub(crate) const EXTRA_FILE: &str = "extra0";
/// The extra directory's name.
pub(crate) const EXTRA_DIR: &str = "extra1";
/// The extra file's content.
pub(crate) const EXTRA_BYTES: &[u8] = b"a file lpg never creates\n";

/// A [`Storage`] that adds [`EXTRA_FILE`] and [`EXTRA_DIR`] to each
/// database directory (module documentation).
pub(crate) struct ExtrasStorage {
    inner: Box<dyn Storage>,
    seen: Mutex<BTreeSet<PathBuf>>,
}

impl ExtrasStorage {
    /// `inner`, with extras.
    #[must_use]
    pub(crate) fn new(inner: Box<dyn Storage>) -> ExtrasStorage {
        ExtrasStorage {
            inner,
            seen: Mutex::new(BTreeSet::new()),
        }
    }

    /// Adds the extras to the directory of `path` the first time a call
    /// names its `CONTROL` or `LOCK`.
    fn extras(&self, path: &Path) {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return;
        };
        if (name != CONTROL && name != LOCK) || dir.file_name().is_some_and(|d| d == TMP) {
            return;
        }
        if !self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(dir.to_path_buf())
        {
            return;
        }
        if let Ok(f) = self.inner.create(&dir.join(EXTRA_FILE)) {
            let _ = f.write_at(EXTRA_BYTES, 0);
        }
        let _ = self.inner.create_dir(&dir.join(EXTRA_DIR));
    }
}

impl Storage for ExtrasStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        self.extras(path);
        self.inner.open(path)
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        self.extras(path);
        self.inner.create(path)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.inner.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.inner.rename_noreplace(from, to)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        self.inner.list(dir)
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        self.inner.exists(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        self.inner.sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        self.extras(path);
        self.inner.try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        self.inner.available_space(dir)
    }
}
