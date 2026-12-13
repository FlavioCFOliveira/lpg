//! [`VerboseStorage`]: every call and its result written to the standard
//! error, for `LPG_TEST_VERBOSE=1` (rmp #101), as Lucene's `VerboseFS`
//! writes each file-system operation to the test's info stream
//! (`mockfile/VerboseFS.java:38-94` @ `3d903e3`). Each line starts with
//! `VerboseStorage:` and the calling thread's name.

use std::ffi::OsString;
use std::fmt::Debug;
use std::io;
use std::path::{Path, PathBuf};

use crate::storage::{Storage, StorageFile, StorageLock};

/// Writes one line for a call with result `r`.
fn log<T>(call: &str, args: impl Debug, r: &io::Result<T>) {
    let thread = std::thread::current();
    let outcome = match r {
        Ok(_) => "ok".to_owned(),
        Err(e) => format!("error {e}"),
    };
    eprintln!(
        "VerboseStorage: [{}] {call} {args:?} -> {outcome}",
        thread.name().unwrap_or("unnamed")
    );
}

/// A [`Storage`] that logs every call (module documentation).
pub(crate) struct VerboseStorage {
    inner: Box<dyn Storage>,
}

impl VerboseStorage {
    /// `inner`, logged.
    #[must_use]
    pub(crate) fn new(inner: Box<dyn Storage>) -> VerboseStorage {
        VerboseStorage { inner }
    }
}

impl Storage for VerboseStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let r = self.inner.open(path);
        log("open", path, &r);
        r.map(|f| Box::new(VerboseFile(f, path.to_path_buf())) as Box<dyn StorageFile>)
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let r = self.inner.create(path);
        log("create", path, &r);
        r.map(|f| Box::new(VerboseFile(f, path.to_path_buf())) as Box<dyn StorageFile>)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let r = self.inner.remove(path);
        log("remove", path, &r);
        r
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let r = self.inner.rename(from, to);
        log("rename", (from, to), &r);
        r
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let r = self.inner.rename_noreplace(from, to);
        log("rename_noreplace", (from, to), &r);
        r
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        let r = self.inner.list(dir);
        log("list", dir, &r);
        r
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        let r = self.inner.exists(path);
        log("exists", path, &r);
        r
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        let r = self.inner.create_dir(path);
        log("create_dir", path, &r);
        r
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let r = self.inner.sync_dir(dir);
        log("sync_dir", dir, &r);
        r
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        let r = self.inner.try_lock(path);
        log("try_lock", path, &r);
        r
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        let r = self.inner.available_space(dir);
        log("available_space", dir, &r);
        r
    }
}

/// A file of [`VerboseStorage`], with the path it was opened at.
struct VerboseFile(Box<dyn StorageFile>, PathBuf);

impl StorageFile for VerboseFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let r = self.0.read_at(buf, offset);
        log("read_at", (&self.1, offset, buf.len()), &r);
        r
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        let r = self.0.write_at(buf, offset);
        log("write_at", (&self.1, offset, buf.len()), &r);
        r
    }

    fn sync_data(&self) -> io::Result<()> {
        let r = self.0.sync_data();
        log("sync_data", &self.1, &r);
        r
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        let r = self.0.set_len(len);
        log("set_len", (&self.1, len), &r);
        r
    }

    fn len(&self) -> io::Result<u64> {
        let r = self.0.len();
        log("len", &self.1, &r);
        r
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        let r = self.0.reserve(offset, len);
        log("reserve", (&self.1, offset, len), &r);
        r
    }
}
