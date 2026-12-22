//! Storage abstraction (TS-03).
//!
//! Every file the crate touches goes through [`Storage`] and [`StorageFile`]
//! (FR-STO-002). The application may supply its own implementation; the crate
//! provides [`FsStorage`], which uses the local filesystem.
//!
//! Both traits are synchronous and dyn-compatible: the engine holds them as
//! `Box<dyn Storage>` and `Box<dyn StorageFile>`. Errors are [`std::io::Error`];
//! an implementation reports a full device with
//! [`std::io::ErrorKind::StorageFull`] (`ENOSPC`) and a held lock with
//! [`std::io::ErrorKind::WouldBlock`].

use std::ffi::OsString;
use std::io;
use std::path::Path;

mod fs;

// The kernel modules below have no caller outside tests until the B+tree,
// WAL and API tasks build on them. `allow` rather than `expect`: Rust 1.89
// and 1.99 report dead code in these modules differently.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #15-#16")
)]
pub(crate) mod btree;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #15-#16")
)]
pub(crate) mod check;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with the API tasks")
)]
pub(crate) mod checkpoint;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod control;
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "read by PROFILE, whose first non-test callers come with rmp #47"
    )
)]
pub(crate) mod counters;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod datafile;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod engine;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod error;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #15-#16")
)]
pub(crate) mod freelist;
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "the graph API's first non-test callers come with Sprint 3"
    )
)]
pub(crate) mod graph;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod memory;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod page;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with #14-#16")
)]
pub(crate) mod pool;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with the API tasks")
)]
pub(crate) mod recovery;
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with the API tasks")
)]
pub(crate) mod wal;

#[cfg_attr(
    not(test),
    allow(dead_code, reason = "first non-test callers come with Sprints 2 and 4")
)]
pub(crate) mod sort;

#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "runs get their first non-test callers with rmp #86 and #87"
    )
)]
pub(crate) mod spill;

#[cfg(test)]
pub(crate) mod fault;

pub use fs::FsStorage;

/// Store-level operations: naming, directories, locking and space.
///
/// Paths are passed as given by the caller; an implementation may interpret
/// them relative to its own root.
pub trait Storage: Send + Sync {
    /// Opens an existing file for reading and writing.
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::NotFound`] if the file does not exist, or
    /// with any other I/O error of the implementation.
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>>;

    /// Creates a new, empty file for reading and writing.
    ///
    /// The file may hold any data of the database, so an implementation
    /// should let only the owner of the process read it: [`FsStorage`]
    /// creates it with mode `0600` whatever the umask.
    ///
    /// The new name is durable only after [`Storage::sync_dir`] on its
    /// directory.
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::AlreadyExists`] if the file exists, with
    /// [`io::ErrorKind::StorageFull`] or [`io::ErrorKind::QuotaExceeded`] if
    /// no space is left, or with any other I/O error.
    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>>;

    /// Removes a file. The removal is durable only after
    /// [`Storage::sync_dir`] on its directory.
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::NotFound`] if the file does not exist, or
    /// with any other I/O error.
    fn remove(&self, path: &Path) -> io::Result<()>;

    /// Renames `from` to `to`, replacing `to` if it exists. The rename is
    /// durable only after [`Storage::sync_dir`] on the directory of `to`.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Renames `from` to `to` only if `to` does not exist, atomically: an
    /// export commits its files with it, so a file created at `to` in the
    /// meantime is never replaced (TS-26 Export files). Durable as
    /// [`Storage::rename`]. The default fails with
    /// [`io::ErrorKind::Unsupported`]: an implementation that cannot do it
    /// atomically must not pretend to.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::AlreadyExists`] if `to` exists; any other I/O error
    /// of the implementation.
    fn rename_noreplace(&self, from: &Path, to: &Path) -> io::Result<()> {
        let _ = (from, to);
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Returns the names of the entries of a directory, sorted.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>>;

    /// Tests only: whether `path` names an entry of its directory, as
    /// [`Storage::list`] of the parent would show it. The test framework's
    /// `AssertingStorage` checks every `create`, failed `open`,
    /// `rename_noreplace` and `create_dir` against it; the default lists
    /// the parent, so a call costs a whole listing, and [`FsStorage`] and
    /// the framework's forwarding wrappers answer with one `lstat` instead
    /// (rmp #183). Compiled only under `cfg(test)`: the public trait is
    /// unchanged.
    ///
    /// # Errors
    ///
    /// Any I/O error other than a missing entry or a missing parent.
    #[cfg(test)]
    fn exists(&self, path: &Path) -> io::Result<bool> {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(false);
        };
        match self.list(dir) {
            Ok(names) => Ok(names.iter().any(|n| n == name)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Creates the directory `path`. Its only use is the database's `tmp/`
    /// folder of spill files (TS-05), which is never synced, so the new
    /// name needs no [`Storage::sync_dir`]. [`FsStorage`] creates it with
    /// mode `0700`, for the reason given at [`Storage::create`].
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::AlreadyExists`] if `path` exists, which
    /// the crate accepts, or with any other I/O error.
    fn create_dir(&self, path: &Path) -> io::Result<()>;

    /// Makes the creations, removals and renames in a directory durable.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;

    /// Takes an exclusive lock on an existing file (TS-27). The lock is held
    /// until the returned guard is dropped.
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::WouldBlock`] if the lock is held, by this
    /// or another process, or with any other I/O error.
    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>>;

    /// Returns the bytes available to an unprivileged writer on the
    /// filesystem that holds `dir`.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn available_space(&self, dir: &Path) -> io::Result<u64>;

    /// Whether the crate may keep this storage's spill files in the
    /// fastest temporary locations (TS-05 Locations, FR-LIM-008): the
    /// RAM-backed file systems the process can write (bounded by their
    /// free space and the process's memory cgroup, less a reserve), then
    /// a temporary directory on a solid-state device when the database is
    /// on a rotational one, then the database's `tmp` folder; or the
    /// directories of [`crate::Options::temp_dirs`] in their order. The
    /// default, `false`, keeps every spill file in the database's `tmp`
    /// folder. Any storage that returns `true` uses these locations:
    /// [`FsStorage`] does, and so does a storage that wraps it (to count,
    /// trace or measure its calls) and forwards the call.
    ///
    /// A storage that returns `true` must accept absolute paths outside
    /// the database's location: the crate creates each spill file there,
    /// mode `0600`, in a folder private to the process and the database
    /// (mode `0700`), then opens, writes, reads and removes it through
    /// [`Storage::open`] and [`Storage::remove`] of this storage. The
    /// folders themselves are made, measured (`statvfs`) and cleared of an
    /// earlier process's leftovers by the crate directly.
    fn allows_temp_locations(&self) -> bool {
        false
    }
}

/// File-level operations. Offsets and lengths are in bytes.
#[expect(
    clippy::len_without_is_empty,
    reason = "TS-03 defines `len`; no caller needs `is_empty` on a file"
)]
pub trait StorageFile: Send + Sync {
    /// Reads into `buf` from `offset`. Returns the number of bytes read,
    /// which is less than `buf.len()` only when the end of the file is
    /// reached.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;

    /// Writes all of `buf` at `offset`. The data is durable only after
    /// [`StorageFile::sync_data`].
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::StorageFull`] if no space is left, or with
    /// any other I/O error. After an error, any part of `buf` may have been
    /// written.
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()>;

    /// Makes the data written so far, and the file length, durable
    /// (`fdatasync`).
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation. After an error, the
    /// durability of earlier writes is unknown.
    fn sync_data(&self) -> io::Result<()>;

    /// Sets the file length, truncating or extending it with zeros.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn set_len(&self, len: u64) -> io::Result<()>;

    /// Returns the file length.
    ///
    /// # Errors
    ///
    /// Fails with any I/O error of the implementation.
    fn len(&self) -> io::Result<u64>;

    /// Allocates the byte range `offset..offset + len`, extending the file if
    /// needed, so that later writes in that range cannot fail for lack of
    /// space (`fallocate`, TS-05).
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::StorageFull`] or
    /// [`io::ErrorKind::QuotaExceeded`] if no space is left: the operation
    /// that needed the space fails and the database stays usable. The crate
    /// repeats a call that fails with [`io::ErrorKind::Interrupted`]. Any
    /// other I/O error makes the database unusable until it is reopened.
    fn reserve(&self, offset: u64, len: u64) -> io::Result<()>;
}

/// [`StorageFile::reserve`], repeated while a signal interrupts it, as
/// `fallocate(2)` may be (`EINTR`); the call allocates the same range again,
/// which the file system skips where it is allocated already.
///
/// # Errors
///
/// As [`StorageFile::reserve`], but for [`io::ErrorKind::Interrupted`].
pub(crate) fn reserve(file: &dyn StorageFile, offset: u64, len: u64) -> io::Result<()> {
    loop {
        match file.reserve(offset, len) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            r => return r,
        }
    }
}

/// A lock taken by [`Storage::try_lock`]; dropping it releases the lock.
pub trait StorageLock: Send + Sync {}
