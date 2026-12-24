//! [`HandleTrackingStorage`]: every open handle recorded with the
//! backtrace of its creation, and a limit on how many are open (rmp #101).
//!
//! Lucene's `LeakFS` keeps each open stream with an `Exception` created at
//! its opening and fails the suite if any is left open, printing those
//! stack traces (`mockfile/LeakFS.java:31-63` @ `3d903e3`);
//! `HandleLimitFS` refuses to open more than `MAX_OPEN_FILES` = 2 048
//! handles with "Too many open files" (`mockfile/HandleLimitFS.java:47,
//! 67`). [`Handles`] does both for one test run: the files and locks of
//! every tracking storage of the run count against one limit, and the end
//! of the test fails if one is open, after the framework has dropped its
//! storages ([`crate::test_support::lifecycle`]).
//!
//! Below the [`crate::storage::fault::FaultStorage`] that tops a framework
//! stack, a handle is the wrapped storage's: `FaultStorage` keeps the
//! wrapped handle of each file it has opened until a crash or its own drop,
//! and every `FaultStorage` handle keeps its state, so a handle of the
//! crate left open keeps them all open at the end of the test.

use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rustix::io::Errno;

use crate::storage::{Storage, StorageFile, StorageLock};

/// The default limit of open handles (Lucene `HandleLimitFS.MAX_OPEN_FILES`).
pub(crate) const HANDLE_LIMIT: usize = 2048;

/// An open handle: its kind (`file` or `lock`), its path and the
/// backtrace of its opening.
type Open = (&'static str, PathBuf, Backtrace);

/// The open handles of one test run.
#[derive(Debug)]
pub(crate) struct Handles {
    limit: usize,
    /// The last key given, and the open handles by key.
    state: Mutex<(u64, BTreeMap<u64, Open>)>,
}

impl Handles {
    /// No open handle; at most `limit` at once.
    #[must_use]
    pub(crate) fn new(limit: usize) -> Handles {
        Handles {
            limit,
            state: Mutex::new((0, BTreeMap::new())),
        }
    }

    /// Records a handle of kind `what` on `path` about to be opened, with
    /// the current backtrace; returns its key.
    ///
    /// # Errors
    ///
    /// `EMFILE` ("Too many open files") when the limit is reached.
    fn open(&self, what: &'static str, path: &Path) -> io::Result<u64> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.1.len() >= self.limit {
            return Err(Errno::MFILE.into());
        }
        st.0 += 1;
        let key = st.0;
        st.1.insert(key, (what, path.to_path_buf(), Backtrace::force_capture()));
        Ok(key)
    }

    fn close(&self, key: u64) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .remove(&key);
    }

    /// How many handles are open.
    #[must_use]
    pub(crate) fn count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .len()
    }

    /// Each open handle: its kind, path and the backtrace of its opening.
    #[must_use]
    pub(crate) fn leaks(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .1
            .values()
            .map(|(what, path, trace)| format!("{what} {} opened at:\n{trace}", path.display()))
            .collect()
    }
}

/// A [`Storage`] that records every open handle in a [`Handles`] (module
/// documentation).
pub(crate) struct HandleTrackingStorage {
    inner: Box<dyn Storage>,
    handles: Arc<Handles>,
}

impl HandleTrackingStorage {
    /// `inner`, tracked in `handles`.
    #[must_use]
    pub(crate) fn new(inner: Box<dyn Storage>, handles: Arc<Handles>) -> HandleTrackingStorage {
        HandleTrackingStorage { inner, handles }
    }

    /// Opens a file with `f` as a tracked handle of kind `what`.
    fn tracked(
        &self,
        what: &'static str,
        path: &Path,
        f: impl FnOnce() -> io::Result<Box<dyn StorageFile>>,
    ) -> io::Result<Box<dyn StorageFile>> {
        // The limit is checked first, so a refused `create` creates nothing.
        let key = self.handles.open(what, path)?;
        match f() {
            Ok(inner) => Ok(Box::new(TrackedFile {
                inner,
                key,
                handles: self.handles.clone(),
            })),
            Err(e) => {
                self.handles.close(key);
                Err(e)
            }
        }
    }
}

impl Storage for HandleTrackingStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        self.tracked("file", path, || self.inner.open(path))
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        self.tracked("file", path, || self.inner.create(path))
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
        let key = self.handles.open("lock", path)?;
        match self.inner.try_lock(path) {
            Ok(guard) => Ok(Box::new(TrackedLock {
                _guard: guard,
                key,
                handles: self.handles.clone(),
            })),
            Err(e) => {
                self.handles.close(key);
                Err(e)
            }
        }
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        self.inner.available_space(dir)
    }
}

/// A tracked file: removed from the registry when dropped.
struct TrackedFile {
    inner: Box<dyn StorageFile>,
    key: u64,
    handles: Arc<Handles>,
}

impl Drop for TrackedFile {
    fn drop(&mut self) {
        self.handles.close(self.key);
    }
}

impl StorageFile for TrackedFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.inner.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.inner.write_at(buf, offset)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.inner.sync_data()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        self.inner.reserve(offset, len)
    }
}

/// A tracked lock: removed from the registry when dropped.
struct TrackedLock {
    _guard: Box<dyn StorageLock>,
    key: u64,
    handles: Arc<Handles>,
}

impl StorageLock for TrackedLock {}

impl Drop for TrackedLock {
    fn drop(&mut self) {
        self.handles.close(self.key);
    }
}
