//! [`AssertingStorage`]: the contracts of [`Storage`] and [`StorageFile`]
//! checked on every call (rmp #101).
//!
//! Lucene wraps its components in asserting versions that check their
//! documented contracts on every call (`codecs/asserting/*`,
//! `index/AssertingLeafReader.java`, `search/AssertingScorer.java` @
//! `3d903e3`); this wrapper does the same for the storage traits
//! (`src/storage/mod.rs`). The rules and their basis there:
//!
//! - `list` returns the names sorted ([`Storage::list`]); names are unique,
//!   so strictly increasing.
//! - `read_at` returns fewer bytes than asked only at the end of the file
//!   ([`StorageFile::read_at`]).
//! - `open` of a missing file fails with `NotFound` ([`Storage::open`]).
//! - `create` of an existing file and `rename_noreplace` of an existing
//!   file onto an existing name fail with `AlreadyExists`
//!   ([`Storage::create`], [`Storage::rename_noreplace`]), so neither ever
//!   replaces a file.
//! - `create_dir` is used only for a database's `tmp/`
//!   ([`Storage::create_dir`]).
//! - A `try_lock` guard releases the lock when dropped
//!   ([`Storage::try_lock`]): the wrapper takes the lock again at once
//!   after the drop, and releases it.
//!
//! A violation panics with the message and the last calls, and is kept in
//! the run's [`Violations`], so that the end of the test fails even when
//! the panic happened on a thread whose panic nobody reads (a background
//! thread of the engine).
//!
//! The existence checks ask the wrapped storage's [`Storage::exists`]
//! (one `lstat` over `FsStorage`, a listing of the parent by default),
//! and the end-of-file check reads the file length after a short
//! read; both are exact when nothing else changes the directory or the
//! file between the call and the check, which holds under the
//! [`crate::storage::fault::FaultStorage`] that tops every framework
//! stack: it makes every call to the storage below it under one lock. The
//! dataset suites' stack has no `FaultStorage` (rmp #109 DECISION 1211);
//! there the checks are exact while no two threads create, rename or
//! remove the same name at once.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::storage::spill::TMP;
use crate::storage::{Storage, StorageFile, StorageLock};

/// How many calls a violation message shows.
const LOG: usize = 64;

/// The contract violations of one test run, for its end-of-test check.
#[derive(Debug, Default)]
pub(crate) struct Violations(Mutex<Vec<String>>);

impl Violations {
    /// The violations so far.
    #[must_use]
    pub(crate) fn all(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// One logged call.
#[derive(Debug)]
struct Entry {
    call: &'static str,
    path: PathBuf,
    args: [u64; 2],
}

/// The state the storage shares with its files and locks.
struct Shared {
    inner: Arc<dyn Storage>,
    log: Mutex<VecDeque<Entry>>,
    violations: Arc<Violations>,
}

impl Shared {
    fn record(&self, call: &'static str, path: &Path, args: [u64; 2]) {
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        if log.len() == LOG {
            log.pop_front();
        }
        log.push_back(Entry {
            call,
            path: path.to_path_buf(),
            args,
        });
    }

    /// Records the violation `what` and panics with it and the call log.
    fn violated(&self, what: &str) -> ! {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let mut text = format!(
            "AssertingStorage: {what}\nlast {} calls, oldest first:",
            log.len()
        );
        for e in log.iter() {
            text.push_str(&format!("\n  {} {} {:?}", e.call, e.path.display(), e.args));
        }
        drop(log);
        self.violations
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(text.clone());
        panic!("{text}");
    }

    /// Whether `path` names an entry of its directory, through the wrapped
    /// storage's [`Storage::exists`]; `false` when that fails. One `lstat`
    /// over [`crate::storage::FsStorage`], not a sorted listing of the
    /// directory: a listing per call made writing n files into one
    /// directory cost O(n² log n) (rmp #183).
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path).unwrap_or(false)
    }
}

/// A [`Storage`] that checks the documented contracts of every call
/// (module documentation).
pub(crate) struct AssertingStorage {
    shared: Arc<Shared>,
}

impl AssertingStorage {
    /// `inner`, checked; violations are also added to `violations`.
    #[must_use]
    pub(crate) fn new(inner: Box<dyn Storage>, violations: Arc<Violations>) -> AssertingStorage {
        AssertingStorage {
            shared: Arc::new(Shared {
                inner: Arc::from(inner),
                log: Mutex::new(VecDeque::with_capacity(LOG)),
                violations,
            }),
        }
    }

    fn file(&self, inner: Box<dyn StorageFile>, path: &Path) -> Box<dyn StorageFile> {
        Box::new(AssertingFile {
            inner,
            path: path.to_path_buf(),
            shared: self.shared.clone(),
        })
    }
}

fn name_of(path: &Path) -> &OsStr {
    path.file_name().unwrap_or_default()
}

impl Storage for AssertingStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let s = &self.shared;
        s.record("open", path, [0; 2]);
        match s.inner.open(path) {
            Ok(f) => Ok(self.file(f, path)),
            Err(e) => {
                let exists = s.exists(path);
                if e.kind() == io::ErrorKind::NotFound && exists {
                    s.violated(&format!(
                        "open of the existing {} failed with NotFound",
                        path.display()
                    ));
                }
                if e.kind() != io::ErrorKind::NotFound && !exists {
                    s.violated(&format!(
                        "open of the missing {} failed with {:?}, not NotFound",
                        path.display(),
                        e.kind()
                    ));
                }
                Err(e)
            }
        }
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let s = &self.shared;
        s.record("create", path, [0; 2]);
        let existed = s.exists(path);
        match s.inner.create(path) {
            Ok(f) => {
                if existed {
                    s.violated(&format!(
                        "create of the existing {} succeeded",
                        path.display()
                    ));
                }
                Ok(self.file(f, path))
            }
            Err(e) => {
                if existed && e.kind() != io::ErrorKind::AlreadyExists {
                    s.violated(&format!(
                        "create of the existing {} failed with {:?}, not AlreadyExists",
                        path.display(),
                        e.kind()
                    ));
                }
                if !existed && e.kind() == io::ErrorKind::AlreadyExists {
                    s.violated(&format!(
                        "create of the missing {} failed with AlreadyExists",
                        path.display()
                    ));
                }
                Err(e)
            }
        }
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.shared.record("remove", path, [0; 2]);
        self.shared.inner.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.shared.record("rename", from, [0; 2]);
        self.shared.record("rename to", to, [0; 2]);
        self.shared.inner.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let s = &self.shared;
        s.record("rename_noreplace", from, [0; 2]);
        s.record("rename_noreplace to", to, [0; 2]);
        let existed = s.exists(to);
        // With the source missing as well, the contract does not say which
        // error comes first; `FsStorage` reports `NotFound` (the kernel
        // looks the source up first), so only a present source must give
        // `AlreadyExists` (found by `storage_conformance!`, rmp #104).
        let source = s.exists(from);
        let r = s.inner.rename_noreplace(from, to);
        match &r {
            Ok(()) if existed => {
                s.violated(&format!(
                    "rename_noreplace onto the existing {} succeeded",
                    to.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !existed => {
                s.violated(&format!(
                    "rename_noreplace onto the missing {} failed with AlreadyExists",
                    to.display()
                ));
            }
            Err(e)
                if existed
                    && source
                    && !matches!(
                        e.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::Unsupported
                    ) =>
            {
                s.violated(&format!(
                    "rename_noreplace onto the existing {} failed with {:?}, not AlreadyExists",
                    to.display(),
                    e.kind()
                ));
            }
            _ => {}
        }
        r
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        let s = &self.shared;
        s.record("list", dir, [0; 2]);
        let names = s.inner.list(dir)?;
        if let Some(w) = names.windows(2).find(|w| w[0] >= w[1]) {
            s.violated(&format!(
                "list of {} is not strictly sorted: {:?} before {:?}",
                dir.display(),
                w[0],
                w[1]
            ));
        }
        Ok(names)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        let s = &self.shared;
        s.record("create_dir", path, [0; 2]);
        if name_of(path) != TMP {
            s.violated(&format!(
                "create_dir of {}: the crate creates only a database's {TMP}/",
                path.display()
            ));
        }
        let existed = s.exists(path);
        let r = s.inner.create_dir(path);
        match &r {
            Ok(()) if existed => {
                s.violated(&format!(
                    "create_dir of the existing {} succeeded",
                    path.display()
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !existed => {
                s.violated(&format!(
                    "create_dir of the missing {} failed with AlreadyExists",
                    path.display()
                ));
            }
            _ => {}
        }
        r
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        self.shared.record("sync_dir", dir, [0; 2]);
        self.shared.inner.sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        self.shared.record("try_lock", path, [0; 2]);
        let guard = self.shared.inner.try_lock(path)?;
        Ok(Box::new(AssertingLock {
            guard: Some(guard),
            path: path.to_path_buf(),
            shared: self.shared.clone(),
        }))
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        self.shared.record("available_space", dir, [0; 2]);
        self.shared.inner.available_space(dir)
    }
}

/// A file of [`AssertingStorage`].
struct AssertingFile {
    inner: Box<dyn StorageFile>,
    path: PathBuf,
    shared: Arc<Shared>,
}

impl StorageFile for AssertingFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let s = &self.shared;
        s.record("read_at", &self.path, [offset, buf.len() as u64]);
        let n = self.inner.read_at(buf, offset)?;
        if n > buf.len() {
            s.violated(&format!(
                "read_at of {} returned {n} bytes for a {}-byte buffer",
                self.path.display(),
                buf.len()
            ));
        }
        if n < buf.len() {
            let len = self.inner.len()?;
            if offset + (n as u64) < len {
                s.violated(&format!(
                    "read_at of {} at {offset} returned {n} of {} bytes before the end of the file ({len} bytes)",
                    self.path.display(),
                    buf.len()
                ));
            }
        }
        Ok(n)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.shared
            .record("write_at", &self.path, [offset, buf.len() as u64]);
        self.inner.write_at(buf, offset)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.shared.record("sync_data", &self.path, [0; 2]);
        self.inner.sync_data()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.shared.record("set_len", &self.path, [len, 0]);
        self.inner.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.shared.record("len", &self.path, [0; 2]);
        self.inner.len()
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        self.shared.record("reserve", &self.path, [offset, len]);
        self.inner.reserve(offset, len)
    }
}

/// A lock of [`AssertingStorage`]: on drop, checks that the lock was
/// released by taking it again.
struct AssertingLock {
    guard: Option<Box<dyn StorageLock>>,
    path: PathBuf,
    shared: Arc<Shared>,
}

impl StorageLock for AssertingLock {}

impl Drop for AssertingLock {
    fn drop(&mut self) {
        drop(self.guard.take());
        // A panic while the thread unwinds would abort the process.
        if std::thread::panicking() {
            return;
        }
        let s = &self.shared;
        s.record("lock released", &self.path, [0; 2]);
        match s.inner.try_lock(&self.path) {
            Ok(_again) => {}
            // The lock file is gone: nothing is left to check.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => s.violated(&format!(
                "the lock on {} is still held after its guard was dropped: {e}",
                self.path.display()
            )),
        }
    }
}
