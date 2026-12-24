//! The counting `Storage` wrapper (TS-30 Benchmark framework, Measurement
//! model; rmp #115): reads, writes, bytes and `sync_data` per file kind,
//! and `sync_dir`, over lpg's public `Storage` and `StorageFile` traits
//! (TS-03). Every call is forwarded unchanged; the counters are relaxed
//! atomics, read at task boundaries.
//!
//! File kinds follow TS-05: `data-<g>` (`data`), `wal-<g>-<lsn>` and
//! `wal-temp` (`wal`), `CONTROL` and `CONTROL.tmp` (`control`), files under
//! `tmp/` or in a private spill folder `lpg-<dev>-<ino>.<pid>` of a
//! temporary location (`spill`; TS-05 Locations, rmp #251), anything else
//! (`other`: `LOCK`, `BACKUP_END`). The wrapper forwards
//! `allows_temp_locations` when the lpg tree has it (`build.rs`), so a run
//! measures the default storage's
//! placement of spill files, and their I/O passes through it.
//!
//! **Allocations** (rmp #328). lpg calls the wrapper from its measured
//! code, so the wrapper's own allocations (the box of each wrapped file)
//! are counted in the framework's counting scope
//! ([`super::alloc::framework`]), as `fwkAlloc`; what the wrapped storage
//! allocates stays lpg's. The heap attribution reads the forwarding trait
//! methods the same way ([`crate::attrib::hot`]).

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lpg::storage::{Storage, StorageFile, StorageLock};

/// A file kind of TS-05.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// `data-<g>`.
    Data,
    /// `wal-<g>-<lsn>`, `wal-temp`.
    Wal,
    /// `CONTROL`, `CONTROL.tmp`.
    Control,
    /// Files under `tmp/` or a private spill folder `lpg-*`.
    Spill,
    /// Anything else.
    Other,
}

impl FileKind {
    /// Every kind, in report order.
    pub const ALL: [FileKind; 5] = [
        FileKind::Data,
        FileKind::Wal,
        FileKind::Control,
        FileKind::Spill,
        FileKind::Other,
    ];

    /// Its name in reports.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            FileKind::Data => "data",
            FileKind::Wal => "wal",
            FileKind::Control => "control",
            FileKind::Spill => "spill",
            FileKind::Other => "other",
        }
    }

    /// The kind of the file at `path`.
    #[must_use]
    pub fn of(path: &Path) -> FileKind {
        if path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|d| d == "tmp" || d.to_string_lossy().starts_with("lpg-"))
        {
            return FileKind::Spill;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if name.starts_with("data-") {
            FileKind::Data
        } else if name.starts_with("wal-") {
            FileKind::Wal
        } else if name.starts_with("CONTROL") {
            FileKind::Control
        } else {
            FileKind::Other
        }
    }
}

#[derive(Debug, Default)]
struct KindCounters {
    reads: AtomicU64,
    read_bytes: AtomicU64,
    writes: AtomicU64,
    write_bytes: AtomicU64,
    syncs: AtomicU64,
}

/// The counters of one file kind, at an instant or over an interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindCounts {
    /// `read_at` calls.
    pub reads: u64,
    /// Bytes `read_at` returned.
    pub read_bytes: u64,
    /// `write_at` calls.
    pub writes: u64,
    /// Bytes passed to `write_at`.
    pub write_bytes: u64,
    /// `sync_data` calls.
    pub syncs: u64,
}

/// Every counter at an instant, or their change over an interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageCounts {
    /// By kind, in [`FileKind::ALL`] order.
    pub kinds: [KindCounts; 5],
    /// `sync_dir` calls.
    pub sync_dir: u64,
}

impl StorageCounts {
    /// Reads and writes of every kind.
    #[must_use]
    pub fn operations(&self) -> u64 {
        self.kinds.iter().map(|k| k.reads + k.writes).sum()
    }

    /// Bytes `read_at` returned, every kind (rmp #270).
    #[must_use]
    pub fn read_bytes(&self) -> u64 {
        self.kinds.iter().map(|k| k.read_bytes).sum()
    }

    /// Bytes passed to `write_at`, every kind (rmp #270).
    #[must_use]
    pub fn write_bytes(&self) -> u64 {
        self.kinds.iter().map(|k| k.write_bytes).sum()
    }

    /// `sync_data` of every kind plus `sync_dir`.
    #[must_use]
    pub fn syncs(&self) -> u64 {
        self.kinds.iter().map(|k| k.syncs).sum::<u64>() + self.sync_dir
    }

    /// `self - before`, counter by counter.
    #[must_use]
    pub fn since(&self, before: &StorageCounts) -> StorageCounts {
        let mut out = StorageCounts {
            sync_dir: self.sync_dir.wrapping_sub(before.sync_dir),
            ..StorageCounts::default()
        };
        for (i, k) in out.kinds.iter_mut().enumerate() {
            let (a, b) = (&self.kinds[i], &before.kinds[i]);
            *k = KindCounts {
                reads: a.reads.wrapping_sub(b.reads),
                read_bytes: a.read_bytes.wrapping_sub(b.read_bytes),
                writes: a.writes.wrapping_sub(b.writes),
                write_bytes: a.write_bytes.wrapping_sub(b.write_bytes),
                syncs: a.syncs.wrapping_sub(b.syncs),
            };
        }
        out
    }

    /// Adds `other`, counter by counter.
    pub fn add(&mut self, other: &StorageCounts) {
        self.sync_dir += other.sync_dir;
        for (k, o) in self.kinds.iter_mut().zip(other.kinds.iter()) {
            k.reads += o.reads;
            k.read_bytes += o.read_bytes;
            k.writes += o.writes;
            k.write_bytes += o.write_bytes;
            k.syncs += o.syncs;
        }
    }
}

/// The counters of a run, shared by every wrapped storage and file.
#[derive(Debug, Default)]
pub struct StorageCounters {
    kinds: [KindCounters; 5],
    sync_dir: AtomicU64,
}

impl StorageCounters {
    fn kind(&self, k: FileKind) -> &KindCounters {
        &self.kinds[k as usize]
    }

    /// The counters now.
    #[must_use]
    pub fn snapshot(&self) -> StorageCounts {
        let mut out = StorageCounts {
            sync_dir: self.sync_dir.load(Ordering::Relaxed),
            ..StorageCounts::default()
        };
        for (o, k) in out.kinds.iter_mut().zip(self.kinds.iter()) {
            *o = KindCounts {
                reads: k.reads.load(Ordering::Relaxed),
                read_bytes: k.read_bytes.load(Ordering::Relaxed),
                writes: k.writes.load(Ordering::Relaxed),
                write_bytes: k.write_bytes.load(Ordering::Relaxed),
                syncs: k.syncs.load(Ordering::Relaxed),
            };
        }
        out
    }
}

/// A [`Storage`] that counts the calls of the storage it wraps.
pub struct CountingStorage {
    inner: Arc<dyn Storage>,
    counters: Arc<StorageCounters>,
}

impl CountingStorage {
    /// Wraps `inner`, counting into `counters`.
    #[must_use]
    pub fn new(inner: Arc<dyn Storage>, counters: Arc<StorageCounters>) -> CountingStorage {
        CountingStorage { inner, counters }
    }

    /// Boxes the file the wrapped storage opened, in the framework's
    /// counting scope (rmp #328): the box is the wrapper's, not lpg's.
    fn wrap(&self, path: &Path, f: Box<dyn StorageFile>) -> Box<dyn StorageFile> {
        let _fw = super::alloc::framework();
        Box::new(CountingFile {
            inner: f,
            kind: FileKind::of(path),
            counters: Arc::clone(&self.counters),
        })
    }
}

impl Storage for CountingStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let f = self.inner.open(path)?;
        Ok(self.wrap(path, f))
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        let f = self.inner.create(path)?;
        Ok(self.wrap(path, f))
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

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.inner.create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let r = self.inner.sync_dir(dir);
        self.counters.sync_dir.fetch_add(1, Ordering::Relaxed);
        r
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        self.inner.try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        self.inner.available_space(dir)
    }

    /// Forwarded (rmp #251), where the lpg tree has it (`build.rs`).
    #[cfg(lpg_temp_locations)]
    fn allows_temp_locations(&self) -> bool {
        self.inner.allows_temp_locations()
    }
}

struct CountingFile {
    inner: Box<dyn StorageFile>,
    kind: FileKind,
    counters: Arc<StorageCounters>,
}

impl StorageFile for CountingFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let r = self.inner.read_at(buf, offset);
        let k = self.counters.kind(self.kind);
        k.reads.fetch_add(1, Ordering::Relaxed);
        if let Ok(n) = r {
            k.read_bytes.fetch_add(n as u64, Ordering::Relaxed);
        }
        r
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        let r = self.inner.write_at(buf, offset);
        let k = self.counters.kind(self.kind);
        k.writes.fetch_add(1, Ordering::Relaxed);
        k.write_bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
        r
    }

    fn sync_data(&self) -> io::Result<()> {
        let r = self.inner.sync_data();
        self.counters
            .kind(self.kind)
            .syncs
            .fetch_add(1, Ordering::Relaxed);
        r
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

/// The bytes of every file under `dir`, recursively (database space on
/// disk after a task).
///
/// # Errors
///
/// The first directory or file that cannot be read.
pub fn space(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let m = e.metadata()?;
        if m.is_dir() {
            total += space(&e.path())?;
        } else {
            total += m.len();
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// rmp #251: a file in `tmp/` or in a private spill folder `lpg-*` of
    /// a temporary location is a spill file; the database's own files keep
    /// their kinds.
    #[test]
    fn spill_files_in_tmp_and_in_private_folders_are_spill() {
        for p in [
            "/db/tmp/op-3",
            "/dev/shm/lpg-803-1a2b.4242/op-3",
            "/tmp/lpg-1-2.3-1/ws-0.1",
        ] {
            assert_eq!(FileKind::of(Path::new(p)), FileKind::Spill, "{p}");
        }
        assert_eq!(FileKind::of(Path::new("/db/data-1")), FileKind::Data);
        assert_eq!(FileKind::of(Path::new("/db/wal-1-0")), FileKind::Wal);
        assert_eq!(FileKind::of(Path::new("/db/LOCK")), FileKind::Other);
    }

    /// rmp #251: the wrapper forwards `allows_temp_locations`.
    #[test]
    #[cfg(lpg_temp_locations)]
    fn the_wrapper_forwards_allows_temp_locations() {
        let c = Arc::new(StorageCounters::default());
        let fs = CountingStorage::new(Arc::new(lpg::storage::FsStorage), c.clone());
        assert!(fs.allows_temp_locations());
    }
}
