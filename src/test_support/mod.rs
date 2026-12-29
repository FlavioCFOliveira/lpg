//! Helpers shared by the crate's tests.

use crate::sync::Arc;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::storage::{FsStorage, Storage, StorageFile, StorageLock};

pub(crate) mod algo;
#[cfg(feature = "bolt")]
pub(crate) mod bolt;
pub(crate) mod child;
pub(crate) mod concurrent;
pub(crate) mod conformance;
pub(crate) mod datasets;
pub(crate) mod env;
#[cfg(test)]
mod framework_tests;
pub(crate) mod r#gen;
pub(crate) mod generator;
pub(crate) mod graphs;
pub(crate) mod history;
pub(crate) mod lifecycle;
pub(crate) mod model;
#[cfg(test)]
mod oracle;
pub(crate) mod random;
#[cfg(test)]
pub(crate) mod record;
pub(crate) mod runner;
pub(crate) mod storage;
pub(crate) mod workload;
#[cfg(test)]
mod workload_tests;

pub(crate) use random::TestContext;
pub(crate) use runner::lpg_test;

/// The names of this process's threads, from `/proc/self/task/*/comm`.
pub(crate) fn thread_names() -> Vec<String> {
    lifecycle::threads().into_values().collect()
}

/// The owner principal of the databases the tests create (FR-DB-005).
pub(crate) const OWNER: &str = "owner";

/// The bound of [`wait_until`]: far above the few milliseconds the waited
/// background work takes, so only a regression reaches it.
pub(crate) const WAIT_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// Yields until `done` returns `true`; panics naming `what` once
/// [`WAIT_BOUND`] has passed, so a regression in background work (the
/// garbage collector) fails its test instead of hanging the run.
pub(crate) fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + WAIT_BOUND;
    while !done() {
        assert!(
            std::time::Instant::now() < deadline,
            "not reached within {WAIT_BOUND:?}: {what}"
        );
        std::thread::yield_now();
    }
}

/// Base directory of the tests' graph data files (CLAUDE.md, "Graph data
/// files in `/tmp/lpgram`"). `/tmp` is a RAM-backed `tmpfs` on the
/// development machine: it only accelerates the file I/O of tests and is
/// never a production scenario.
pub(crate) const GRAPH_DIR: &str = "/tmp/lpgram";

/// A new directory for one test's graph data files under [`GRAPH_DIR`],
/// removed with its content when the returned guard is dropped. Every test
/// that creates graph data files gets its directory here, unless it needs
/// persistent storage or a named file system ([`test_dirs`]).
///
/// # Panics
///
/// If the directory cannot be created.
pub(crate) fn graph_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(graph_base()).expect("create a test directory in /tmp/lpgram")
}

/// [`GRAPH_DIR`], created if missing, for a caller that makes its own
/// per-run subdirectory in it and removes it ([`tempfile::tempdir_in`]).
///
/// # Panics
///
/// If [`GRAPH_DIR`] cannot be created.
pub(crate) fn graph_base() -> &'static Path {
    std::fs::create_dir_all(GRAPH_DIR).expect("create /tmp/lpgram");
    Path::new(GRAPH_DIR)
}

/// Directories a test runs in: one under `LPG_LAB_EXT4` and one under
/// `LPG_LAB_XFS` when set, which name persistent ext4 and XFS directories
/// (NFR-PLAT-004); else one under [`GRAPH_DIR`] ([`graph_dir`]).
pub(crate) fn test_dirs() -> Vec<tempfile::TempDir> {
    let dirs: Vec<_> = ["LPG_LAB_EXT4", "LPG_LAB_XFS"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|d| tempfile::tempdir_in(d).expect("create test directory"))
        .collect();
    if dirs.is_empty() {
        vec![graph_dir()]
    } else {
        dirs
    }
}

/// Every file of `dir` with its full content, read through [`FsStorage`],
/// sorted by name. Comparing two snapshots compares every byte, which is
/// stronger than comparing digests. A subdirectory (the database's `tmp/`,
/// TS-05) is one entry named `<name>/` with no bytes, followed by its own
/// entries named `<name>/<entry>`.
pub(crate) fn snapshot(dir: &Path) -> Vec<(OsString, Vec<u8>)> {
    let mut out = Vec::new();
    snapshot_into(dir, &OsString::new(), &mut out);
    out
}

fn snapshot_into(dir: &Path, prefix: &OsString, out: &mut Vec<(OsString, Vec<u8>)>) {
    for name in FsStorage.list(dir).expect("list directory") {
        let path = dir.join(&name);
        let mut shown = prefix.clone();
        shown.push(&name);
        if std::fs::metadata(&path).expect("file metadata").is_dir() {
            shown.push("/");
            out.push((shown.clone(), Vec::new()));
            snapshot_into(&path, &shown, out);
            continue;
        }
        let file = FsStorage.open(&path).expect("open file");
        let mut bytes = vec![0; file.len().expect("file length") as usize];
        let n = file.read_at(&mut bytes, 0).expect("read file");
        assert_eq!(n, bytes.len());
        out.push((shown, bytes));
    }
}

/// Copies the files of directory `from`, subdirectories included, into the
/// existing directory `to`, as they are in the file system: each keeps its
/// length and bytes, but blocks of zeros become holes, so that a copy of a
/// database takes the space of its data and not of its reserved pages.
pub(crate) fn copy_dir(from: &Path, to: &Path) {
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    let mut buf = vec![0u8; 64 << 10];
    for entry in std::fs::read_dir(from).expect("list directory") {
        let entry = entry.expect("directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            std::fs::create_dir(&target).expect("create directory");
            copy_dir(&entry.path(), &target);
            continue;
        }
        let mut src = std::fs::File::open(entry.path()).expect("open file");
        let mut dst = std::fs::File::create(&target).expect("create file");
        let mut len = 0;
        loop {
            let n = src.read(&mut buf).expect("read file");
            if n == 0 {
                break;
            }
            if buf[..n].iter().any(|&b| b != 0) {
                dst.seek(SeekFrom::Start(len)).expect("seek");
                dst.write_all(&buf[..n]).expect("write file");
            }
            len += n as u64;
        }
        dst.set_len(len).expect("set the length");
    }
}

/// [`FsStorage`] without the device flush: `sync_data` and `sync_dir` do
/// nothing; every other call, writes included, goes to the file system
/// unchanged. For tests that never crash the operating system: what they
/// read back comes from the OS page cache whether or not it was flushed, so
/// the flush proves nothing there and only adds device latency (measured
/// 2026-10-03: 40 % iowait during the full suite). Tests of real-device
/// behaviour use [`FsStorage`]; crash tests use
/// [`crate::storage::fault::FaultStorage`], which models durability itself.
pub(crate) struct NoFlush;

/// The storage of tests that need no device flush: [`NoFlush`].
pub(crate) fn no_flush() -> Arc<dyn Storage> {
    Arc::new(NoFlush)
}

struct NoFlushFile(Box<dyn StorageFile>, PathBuf);

/// [`StorageFile::reserve`] as the test storages ([`NoFlush`] and
/// [`crate::storage::fault::FaultStorage`]) pass it to the file system.
/// Under [`GRAPH_DIR`] it only extends the file length, as `set_len` does,
/// which reads back the same zeros: a `tmpfs` `fallocate` takes real memory
/// (the 64 MiB first extent of every test database, TS-05), and a `tmpfs`
/// says nothing about the space guarantees of a real disk anyway
/// (CLAUDE.md). Those guarantees are tested on the model of `FaultStorage`
/// (its space budget) and on [`FsStorage`] itself, which always calls
/// `fallocate`. Elsewhere (`LPG_LAB_EXT4`, `LPG_LAB_XFS`) the call is
/// passed unchanged.
pub(crate) fn reserve(
    file: &dyn StorageFile,
    path: &Path,
    offset: u64,
    len: u64,
) -> io::Result<()> {
    if !path.starts_with(GRAPH_DIR) {
        return file.reserve(offset, len);
    }
    let end = offset
        .checked_add(len)
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if file.len()? < end {
        file.set_len(end)?;
    }
    Ok(())
}

impl Storage for NoFlush {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(Box::new(NoFlushFile(
            FsStorage.open(path)?,
            path.to_path_buf(),
        )))
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(Box::new(NoFlushFile(
            FsStorage.create(path)?,
            path.to_path_buf(),
        )))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        FsStorage.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename(from, to)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        FsStorage.rename_noreplace(from, to)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        FsStorage.list(dir)
    }

    fn exists(&self, path: &Path) -> io::Result<bool> {
        FsStorage.exists(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        FsStorage.create_dir(path)
    }

    fn sync_dir(&self, _dir: &Path) -> io::Result<()> {
        Ok(())
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        FsStorage.try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        FsStorage.available_space(dir)
    }
}

impl StorageFile for NoFlushFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.0.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        self.0.write_at(buf, offset)
    }

    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.0.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.0.len()
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        reserve(&*self.0, &self.1, offset, len)
    }
}

/// A pause inside the next logged write batch of `e`
/// ([`crate::storage::wal::TestPoints`] `batch_body`): with its pages
/// changed and the commit latch held, the batch signals `reached` and
/// waits on `fail`; `true` fails it with ENOSPC, so it is undone (TS-16
/// step 6). A dropped `fail` lets it go on, so a failing test does not
/// hang.
pub(crate) struct MidBatch {
    pub(crate) reached: std::sync::mpsc::Receiver<()>,
    pub(crate) fail: std::sync::mpsc::Sender<bool>,
}

/// Arms [`MidBatch`] on the next logged write batch of `e`.
pub(crate) fn mid_batch(e: &crate::storage::engine::Engine) -> MidBatch {
    let (rt, rr) = std::sync::mpsc::channel();
    let (ft, fr) = std::sync::mpsc::channel::<bool>();
    let fr = std::sync::Mutex::new(fr);
    let armed = std::sync::atomic::AtomicBool::new(true);
    *e.core()
        .wal
        .points
        .batch_body
        .lock()
        .unwrap_or_else(crate::sync::PoisonError::into_inner) = Some(Box::new(move |_| {
        if !armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        let _ = rt.send(());
        if fr
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner)
            .recv()
            .unwrap_or(false)
        {
            return Err(crate::storage::error::Error::Io(io::Error::from(
                io::ErrorKind::StorageFull,
            )));
        }
        Ok(())
    }));
    MidBatch {
        reached: rr,
        fail: ft,
    }
}

impl MidBatch {
    /// Waits until the batch is paused.
    pub(crate) fn wait(&self) {
        self.reached
            .recv_timeout(WAIT_BOUND)
            .expect("the commit reaches its batch");
    }
}

/// Drops the default graph's two default lookup indexes (TS-18 Default
/// lookup indexes, rmp #82), for a test whose byte or count measurements
/// are about other indexes only.
///
/// # Panics
///
/// If the drop fails.
pub(crate) fn drop_default_lookups(e: &crate::storage::engine::Engine) {
    let mut tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
    for id in crate::catalog::DEFAULT_LOOKUP_IDS {
        assert!(
            tx.drop_schema(crate::catalog::DEFAULT_GRAPH_ID, id)
                .unwrap()
        );
    }
    tx.commit().unwrap();
}

/// Sorted entries made from their ordinals by a function, the source of a
/// bulk build that fills a graph's trees quickly in tests
/// ([`install_generated`]).
pub(crate) struct Generated<F> {
    n: u64,
    i: u64,
    f: F,
    key: Vec<u8>,
    value: Vec<u8>,
}

impl<F: FnMut(u64, &mut Vec<u8>, &mut Vec<u8>)> Generated<F> {
    /// `n` entries; `f(i, key, value)` writes entry `i` into the cleared
    /// buffers, in strictly increasing key order.
    pub(crate) fn new(n: u64, f: F) -> Generated<F> {
        Generated {
            n,
            i: 0,
            f,
            key: Vec::new(),
            value: Vec::new(),
        }
    }
}

impl<F: FnMut(u64, &mut Vec<u8>, &mut Vec<u8>)> crate::storage::btree::bulk::SortedEntries
    for Generated<F>
{
    fn next_entry(&mut self) -> crate::storage::error::Result<Option<(&[u8], &[u8])>> {
        if self.i == self.n {
            return Ok(None);
        }
        self.key.clear();
        self.value.clear();
        (self.f)(self.i, &mut self.key, &mut self.value);
        self.i += 1;
        Ok(Some((&self.key, &self.value)))
    }
}

/// Fills each empty tree of `targets` from its source, its leaves storing
/// keys as given, and installs them all with one commit, as a fast initial
/// load does (TS-26 steps 3 and 6). The entries are frozen: every snapshot
/// sees them. No statistics and no index entry are written.
///
/// # Panics
///
/// If a build or the install fails.
pub(crate) fn install_generated(
    e: &crate::storage::engine::Engine,
    targets: Vec<(
        crate::storage::btree::Tree,
        crate::storage::btree::Keys,
        &mut dyn crate::storage::btree::bulk::SortedEntries,
    )>,
) {
    let _latch = e.backup_or_load().unwrap();
    let mut built = Vec::new();
    for (tree, keys, src) in targets {
        built.push((e.bulk_build_pages_into(src, tree.id(), keys).unwrap(), tree));
    }
    let tx = e.begin(crate::tx::Isolation::Serializable).unwrap();
    tx.commit_installing_all(built).unwrap();
}
