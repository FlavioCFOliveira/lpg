//! Spill files (TS-05 Spill files; design D12 of M-S8D; rmp #74): private,
//! non-durable files in the database's `tmp/` folder, written and read
//! through the storage trait (TS-03, FR-STO-002).
//!
//! - **Folder.** `<location>/tmp/`, created by create and open with
//!   [`Storage::create_dir`] and emptied by them ([`clear_tmp`]), with no
//!   `sync_dir`: nothing in it must survive a crash. PostgreSQL keeps its
//!   temporary files in `pgsql_tmp` (R-PG @ `71e406c`
//!   `src/include/common/file_utils.h:63`), creates the directory and
//!   ignores the error when it exists (`src/backend/storage/file/fd.c:1815-1828`)
//!   and removes its files at start (`RemovePgTempFiles`, `fd.c:3324`).
//! - **Locations** ([`temp`]; rmp #251). With the crate's `FsStorage`,
//!   files are created in the fastest location with room first: the
//!   RAM-backed file systems the process can write, then `tmp/`; or the
//!   directories of the application's list, in its order. A file whose location fills while it is written
//!   continues in a segment on the next one ([`SpillFile`]); only when
//!   every location is full does the write fail with ENOSPC. A storage
//!   the application provides keeps every file in `tmp/`.
//! - **Names.** `<kind>-<n>`, with `n` from one counter per open
//!   ([`SpillDir`]); a file is created with [`Storage::create`]
//!   (create-new), so a name collision is an error, never an overwrite.
//! - **[`SpillFile`].** A stream of payload bytes cut into blocks of
//!   [`BLOCK`] bytes on disk: `[len u32][CRC-32C u32][payload]`, each
//!   block full ([`PAYLOAD`] bytes) except the last. The fixed block size
//!   maps a payload position to its block by a division, as PostgreSQL's
//!   logical tapes address `BLCKSZ` blocks (`src/backend/utils/sort/logtape.c:30-34`)
//!   and LevelDB's log cuts records into 32 KiB blocks (R-LEVELDB
//!   `db/log_format.h:27`). A block whose CRC fails fails the reader with
//!   an `InvalidData` I/O error: the file is private, so the database is
//!   not affected and stays usable. The file is removed when it is
//!   dropped, and at once when a write fails (ENOSPC included); its length
//!   is then added to the metric [`SPILL_BYTES`]. A file can be closed
//!   ([`SpillFile::close`]) and reopened ([`SpillFile::reopen`]): its
//!   handle is dropped, its path and length kept, so a user with many
//!   files (the sorter's runs) holds open only those it reads. A file at
//!   rest ([`SpillFile::rest`]) is opened by each read for that read alone,
//!   for a user that cannot tell how many it will hold (binding tables).
//! - **[`SpillWriter`]** appends through a buffer the caller sizes and
//!   accounts: [`WRITE_BUFFER`] for a run, the sort buffer's share for the
//!   sorter ([`super::sort`]).
//! - **Records.** A key length and a value length (`u32` each,
//!   little-endian), the key and the value ([`put_record`]): the format of
//!   sorter runs, runs and row spools.
//! - **Runs** ([`RunWriter`], [`RunReader`]). Records sorted by key, keys of
//!   at most [`RUN_KEY`] bytes (a 1 024-byte key and its tree), then one
//!   8-byte offset per record, then the block index, then a footer: record
//!   count, offset-array position, index position and entry count, first
//!   and last key, then the footer length and its CRC-32C. A record never
//!   crosses a block boundary unless it starts a block: the writer pads the
//!   rest of a block that cannot hold the next record. The block index has
//!   one entry per block where a record starts: its position, ordinal and
//!   key. The reader keeps the index in memory, with a Bloom filter of the
//!   run's keys built by the writer ([`Bloom`]), so a point lookup reads no
//!   block of a run whose filter excludes the key and one block otherwise
//!   (rmp #131). Without an index (its memory refused) a lookup is a binary
//!   search over the offset array. The layout follows LevelDB's table:
//!   data blocks, then a filter and an index with one entry per data block,
//!   found through a footer at the end of the file (R-LEVELDB @ `2946558`
//!   `doc/table_format.md:12-13, 41-47, 55-83`).
//! - **Budgets** ([`Budget`]; design Q1 of M-S8Q, rmp #86). A user that can
//!   spill asks its budget for memory before it allocates: a refusal
//!   (`Ok(false)`, at the quota, the cap or the transaction's memory limit)
//!   makes it spill and continue in what it holds; only its minimum
//!   workspace is asked for with [`Budget::must_grow`], which fails when it
//!   is refused. DataFusion's operators spill the same way when
//!   `MemoryReservation::try_grow` fails (R-DF @ `7a36ea4`
//!   `datafusion/execution/src/memory_pool/mod.rs:70-72`,
//!   `physical-plan/src/sorts/sort.rs:1220-1250`). A statement's operator
//!   uses its workspace (`crate::query::exec::Workspace`); an index build or
//!   a fast load a [`Fixed`] budget reserved when it starts.
//! - **[`RowSpool`]**: a first-in first-out spool of records, in memory up
//!   to its budget, then in one spill file, as PostgreSQL's `BufFile`
//!   (R-PG `src/backend/storage/file/buffile.c:4-20`).
//! - **[`SpillMap`]**: an ordered byte map, newest value wins, in memory up
//!   to its budget, then frozen as runs, compacted into one above 8 runs
//!   (design D2 of M-S8D).

use std::io;
use std::path::{Path, PathBuf};

use crate::obs::MetricsSink;
use crate::obs::names::store_size::SPILL_BYTES;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};

use super::btree::MAX_KEY;
use super::engine::Engine;
use super::error::{Error, Result, is_no_space};
use super::memory::Reservation;
use super::pool::Pool;
use super::wal::ZEROS;
use super::{Storage, StorageFile};
use temp::Tiers;

/// Name of the spill folder in the database location (TS-05).
pub(crate) const TMP: &str = "tmp";
/// Bytes of one block on disk.
pub(crate) const BLOCK: usize = 4096;
/// Bytes of a block header: payload length and CRC-32C.
const BLOCK_HEAD: usize = 8;
/// Payload bytes of a full block.
pub(crate) const PAYLOAD: usize = BLOCK - BLOCK_HEAD;
/// The write buffer of a run (TS-05: 64 KiB per file being written).
pub(crate) const WRITE_BUFFER: usize = 64 << 10;
/// Bytes of a record header: key length (u32) and value length (u32).
pub(crate) const RECORD_HEAD: usize = 8;
/// The longest key of a run: a B+tree key (TS-05 Key size) behind the
/// 8-byte identifier of its tree, the key of a write-set entry (rmp #87).
pub(crate) const RUN_KEY: usize = MAX_KEY + 8;

/// The error of a spill file whose bytes are not what was written: not
/// [`Error::Corruption`], which is the database's, because no database
/// file is involved.
fn damaged(what: &'static str) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, what))
}

/// The header of the record `(key, value)`.
pub(crate) fn record_head(key: &[u8], value: &[u8]) -> [u8; RECORD_HEAD] {
    let mut h = [0u8; RECORD_HEAD];
    h[..4].copy_from_slice(&(key.len() as u32).to_le_bytes());
    h[4..].copy_from_slice(&(value.len() as u32).to_le_bytes());
    h
}

/// Appends the record `(key, value)` to `out`.
pub(crate) fn put_record(out: &mut Vec<u8>, key: &[u8], value: &[u8]) {
    out.extend_from_slice(&record_head(key, value));
    out.extend_from_slice(key);
    out.extend_from_slice(value);
}

/// The key and value lengths of the record header `h`.
fn head_lens(h: &[u8]) -> (usize, usize) {
    let k = u32::from_le_bytes([h[0], h[1], h[2], h[3]]) as usize;
    let v = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
    (k, v)
}

/// The key and value of the whole record at `at` in `b`, and its length.
pub(crate) fn record(b: &[u8], at: usize) -> (&[u8], &[u8], usize) {
    let (k, v) = head_lens(&b[at..at + RECORD_HEAD]);
    let key = &b[at + RECORD_HEAD..at + RECORD_HEAD + k];
    let value = &b[at + RECORD_HEAD + k..at + RECORD_HEAD + k + v];
    (key, value, RECORD_HEAD + k + v)
}

/// The length of the record whose header starts `b` (at least
/// [`RECORD_HEAD`] bytes).
pub(crate) fn record_len(b: &[u8]) -> usize {
    let (k, v) = head_lens(b);
    RECORD_HEAD + k + v
}

/// Creates `<location>/tmp` if missing and removes every entry in it
/// (TS-05 Leftovers), with no `sync_dir`. Create and open call it.
///
/// # Errors
///
/// [`Error::Io`] from the storage.
pub(crate) fn clear_tmp(storage: &dyn Storage, location: &Path) -> Result<()> {
    let tmp = location.join(TMP);
    match storage.create_dir(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
        _ => {}
    }
    for name in storage.list(&tmp)? {
        storage.remove(&tmp.join(name))?;
    }
    Ok(())
}

/// How a [`SpillDir`] names its files.
enum Names {
    /// `<kind>-<n>` with `n` from the database's per-open counter, in its
    /// temporary locations, which open emptied: a collision is a bug. The
    /// handle owns what it uses, so that a statement's operator can own its
    /// files (TS-20 Memory, Ownership), and not the engine's core: a stream
    /// held past `close` must not keep the database's files and `LOCK`.
    Shared {
        next: Arc<AtomicU64>,
        kind: &'static str,
    },
    /// `<prefix>-<n>` in a directory of the caller (tests and the
    /// laboratory), which no open empties: a file of the same name is a
    /// leftover of a crashed run and is replaced.
    Own { prefix: String, next: u64 },
}

/// Where one user creates its spill files, and how they are named.
pub(crate) struct SpillDir {
    tiers: Arc<Tiers>,
    names: Names,
    sink: Arc<dyn MetricsSink>,
}

impl SpillDir {
    /// Files `<prefix>-<n>` in the caller's directory `dir`, with `n` from
    /// 0 (tests and the laboratory).
    pub(crate) fn caller(
        storage: Arc<dyn Storage>,
        dir: &Path,
        prefix: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> SpillDir {
        SpillDir::caller_in(Tiers::single(storage, dir.to_path_buf()), prefix, sink)
    }

    /// Files `<prefix>-<n>` in the caller's tiers `tiers` (tests).
    pub(crate) fn caller_in(
        tiers: Arc<Tiers>,
        prefix: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> SpillDir {
        SpillDir {
            tiers,
            names: Names::Own {
                prefix: prefix.to_owned(),
                next: 0,
            },
            sink,
        }
    }

    /// Creates the next spill file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`]: `AlreadyExists` for a name collision in `tmp/`,
    /// `StorageFull` when every tier is full, or any other error of the
    /// storage.
    pub(crate) fn create(&mut self) -> Result<SpillFile> {
        self.create_suffixed("")
    }

    /// Creates the next spill file, its name followed by `-<suffix>` when
    /// `suffix` is not empty (`proj-<n>-<array>`, TS-05 Names), in the
    /// first tier with room for a block (TS-05 Locations).
    ///
    /// # Errors
    ///
    /// As [`SpillDir::create`].
    pub(crate) fn create_suffixed(&mut self, suffix: &str) -> Result<SpillFile> {
        let (name, replace) = match &mut self.names {
            // Relaxed: the counter only has to hand out each value once,
            // which every atomic read-modify-write guarantees.
            Names::Shared { next, kind } => (
                format!("{kind}-{}", next.fetch_add(1, Ordering::Relaxed)),
                false,
            ),
            Names::Own { prefix, next } => {
                *next += 1;
                (format!("{prefix}-{}", *next - 1), true)
            }
        };
        let name = if suffix.is_empty() {
            name
        } else {
            format!("{name}-{suffix}")
        };
        let first = Segment::create(&self.tiers, replace, &name, 0, BLOCK as u64, 0)?;
        Ok(SpillFile {
            tiers: self.tiers.clone(),
            replace,
            segs: Segs::One(first),
            removed: false,
            len: 0,
            sink: self.sink.clone(),
        })
    }
}

impl Engine {
    /// The spill files of kind `kind` (TS-05 Names: `ws`, `sort`, `op`,
    /// `proj`) in this database's temporary locations (TS-05 Locations).
    pub(crate) fn spill_dir(&self, kind: &'static str) -> SpillDir {
        let core = self.core();
        SpillDir {
            tiers: core.temp.clone(),
            sink: core.sink.clone(),
            names: Names::Shared {
                next: core.spill_names.clone(),
                kind,
            },
        }
    }
}

/// One segment of a [`SpillFile`]: a file in one tier.
struct Segment {
    path: PathBuf,
    /// The open handle; `None` while closed and once removed.
    file: Option<Box<dyn StorageFile>>,
    /// Position of its first byte in the spill file; it ends where the
    /// next segment starts, or at the file's end.
    start: u64,
    /// The tier that holds it.
    tier: u32,
}

impl Segment {
    /// A new segment `name`, empty, starting at position `start`, in the
    /// first tier from `from` with room for `bytes`; a tier whose create
    /// reports a full device is passed over. A file of the same name is
    /// replaced when `replace` is set.
    ///
    /// # Errors
    ///
    /// `StorageFull` when no tier from `from` has room; any other error
    /// of the storage.
    fn create(
        tiers: &Tiers,
        replace: bool,
        name: &str,
        from: usize,
        bytes: u64,
        start: u64,
    ) -> Result<Segment> {
        for tier in from..tiers.len() {
            if !tiers.room(tier, bytes) {
                continue;
            }
            let path = tiers.dir(tier).join(name);
            let created = match tiers.create(tier, &path) {
                Err(e) if replace && e.kind() == io::ErrorKind::AlreadyExists => {
                    tiers.remove(tier, &path)?;
                    tiers.create(tier, &path)
                }
                r => r,
            };
            match created {
                Ok(f) => {
                    return Ok(Segment {
                        path,
                        file: Some(f),
                        start,
                        tier: tier as u32,
                    });
                }
                Err(e) if is_no_space(&e) => tiers.full(tier),
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::from(io::ErrorKind::StorageFull).into())
    }
}

/// The segments of a [`SpillFile`]: one inline, the usual case, so that a
/// file allocates no more than its path and grows no larger than a
/// segment; more on the heap once it continued on another tier.
enum Segs {
    One(Segment),
    Many(Box<[Segment]>),
}

impl Segs {
    fn as_slice(&self) -> &[Segment] {
        match self {
            Segs::One(s) => std::slice::from_ref(s),
            Segs::Many(v) => v,
        }
    }

    fn as_mut_slice(&mut self) -> &mut [Segment] {
        match self {
            Segs::One(s) => std::slice::from_mut(s),
            Segs::Many(v) => v,
        }
    }

    /// Appends `seg`; a reallocation per continuation, which is rare.
    fn push(&mut self, seg: Segment) {
        let mut v = match std::mem::replace(self, Segs::Many(Box::default())) {
            Segs::One(first) => vec![first],
            Segs::Many(v) => v.into_vec(),
        };
        v.push(seg);
        *self = Segs::Many(v.into_boxed_slice());
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }

    fn get(&self, k: usize) -> &Segment {
        &self.as_slice()[k]
    }

    fn last(&self) -> &Segment {
        self.get(self.len() - 1)
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut Segment> {
        self.as_mut_slice().iter_mut()
    }

    /// The segment that holds position `at`: the last that starts at or
    /// before it.
    fn find(&self, at: u64) -> usize {
        self.as_slice()
            .partition_point(|s| s.start <= at)
            .saturating_sub(1)
    }

    /// The end of segment `k` in a file of `len` bytes.
    fn end(&self, k: usize, len: u64) -> u64 {
        self.as_slice().get(k + 1).map_or(len, |s| s.start)
    }
}

/// One spill file: its blocks and its removal. Its bytes are in one
/// segment, or in more when a tier ran out of room while it was written
/// and it continued on the next (TS-05 Locations).
pub(crate) struct SpillFile {
    tiers: Arc<Tiers>,
    /// Whether a file of the same name is a leftover to replace.
    replace: bool,
    /// Segment `k > 0` is named `<name>.<k>`, `<name>` the first's.
    segs: Segs,
    /// Whether the file was removed.
    removed: bool,
    /// Bytes on disk.
    len: u64,
    sink: Arc<dyn MetricsSink>,
}

impl SpillFile {
    /// The path of the file's first segment.
    pub(crate) fn path(&self) -> &Path {
        &self.segs.get(0).path
    }

    /// The paths of its segments, in order (tests).
    #[cfg(test)]
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        self.segs
            .as_slice()
            .iter()
            .map(|s| s.path.clone())
            .collect()
    }

    /// Bytes on disk.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Blocks on disk.
    pub(crate) fn blocks(&self) -> u64 {
        self.len.div_ceil(BLOCK as u64)
    }

    /// Payload bytes: the length of the stream written.
    pub(crate) fn payload_len(&self) -> u64 {
        let rem = (self.len % BLOCK as u64) as usize;
        self.len / BLOCK as u64 * PAYLOAD as u64 + rem.saturating_sub(BLOCK_HEAD) as u64
    }

    /// Starts the next segment in the first tier from `from` with room
    /// for `bytes` ([`Segment::create`]).
    ///
    /// # Errors
    ///
    /// As [`Segment::create`].
    fn extend(&mut self, from: usize, bytes: u64) -> Result<()> {
        let name = format!(
            "{}.{}",
            self.segs
                .get(0)
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            self.segs.len()
        );
        let seg = Segment::create(&self.tiers, self.replace, &name, from, bytes, self.len)?;
        self.segs.push(seg);
        Ok(())
    }

    /// Appends `buf` after the file's end: in its last segment while its
    /// tier has room and its writes succeed, else in a new segment on the
    /// next tier with room (TS-05 Locations). On an error the file is
    /// removed.
    fn append(&mut self, buf: &[u8]) -> Result<()> {
        let n = buf.len() as u64;
        loop {
            let seg = self.segs.last();
            let tier = seg.tier as usize;
            // The segment's own length: the file's bytes past its start.
            let at = self.len - seg.start;
            let written = if self.tiers.room(tier, n) {
                match self.handle_of(self.segs.len() - 1) {
                    Ok(f) => match f.write_at(buf, at) {
                        Ok(()) => Ok(true),
                        Err(e) if is_no_space(&e) => {
                            // Give back what the failed write took: the
                            // segment ends at its last whole write.
                            let _ = f.set_len(at);
                            self.tiers.full(tier);
                            Ok(false)
                        }
                        Err(e) => Err(e.into()),
                    },
                    Err(e) => Err(e),
                }
            } else {
                Ok(false)
            };
            match written {
                Ok(true) => {
                    self.len += n;
                    return Ok(());
                }
                Ok(false) => {
                    if let Err(e) = self.extend(tier + 1, n) {
                        self.discard();
                        return Err(e);
                    }
                }
                Err(e) => {
                    self.discard();
                    return Err(e);
                }
            }
        }
    }

    fn handle_of(&self, k: usize) -> Result<&dyn StorageFile> {
        match &self.segs.get(k).file {
            Some(f) => Ok(f.as_ref()),
            None if self.removed => Err(damaged("the spill file was removed after an error")),
            None => Err(Error::InvalidArgument("a closed spill file")),
        }
    }

    /// Reads into `buf` from the file's position `at`, across segments.
    /// Returns the bytes read, fewer than `buf.len()` only at the end. A
    /// file at rest is open during the call only.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a file removed after an error;
    /// any I/O error.
    pub(crate) fn read_at(&self, buf: &mut [u8], at: u64) -> Result<usize> {
        if self.removed {
            return Err(damaged("the spill file was removed after an error"));
        }
        let mut done = 0;
        // The segment that holds `at`: the last that starts at or before it.
        let mut k = self.segs.find(at);
        while done < buf.len() && k < self.segs.len() {
            let pos = at + done as u64;
            let seg = self.segs.get(k);
            let end = self.segs.end(k, self.len);
            if pos >= end {
                k += 1;
                continue;
            }
            let n = ((end - pos).min((buf.len() - done) as u64)) as usize;
            let opened;
            let file = match &seg.file {
                Some(f) => f.as_ref(),
                None => {
                    opened = self.tiers.open_resting(seg.tier as usize, &seg.path)?;
                    opened.as_ref()
                }
            };
            let got = file.read_at(&mut buf[done..done + n], pos - seg.start)?;
            done += got;
            if got < n {
                break;
            }
            k += 1;
        }
        Ok(done)
    }

    /// Drops the file's handles and keeps the file, its paths and its
    /// length, until [`SpillFile::reopen`]. A written file is closed only
    /// after its writer finished, so nothing of it is buffered.
    pub(crate) fn close(&mut self) {
        for s in self.segs.iter_mut() {
            s.file = None;
        }
    }

    /// As [`SpillFile::close`], for a file that stays shared: its reads open
    /// it, and go on past the end of the database's open.
    pub(crate) fn rest(&mut self) {
        for s in self.segs.iter_mut() {
            if self.tiers.rest(s.tier as usize, &s.path) {
                s.file = None;
            }
        }
    }

    /// Opens the file again after [`SpillFile::close`]; nothing if it is
    /// open.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a file removed after an error;
    /// [`Error::Io`] from the storage (`EMFILE` among them).
    pub(crate) fn reopen(&mut self) -> Result<()> {
        if self.removed {
            return Err(damaged("the spill file was removed after an error"));
        }
        for s in self.segs.iter_mut() {
            if s.file.is_none() {
                s.file = Some(self.tiers.open(s.tier as usize, &s.path)?);
            }
        }
        Ok(())
    }

    /// Reads blocks `first .. first + n` in one read, checks each block's
    /// length and CRC-32C, and appends their payloads to `out`. `out`
    /// should have room for `n` whole blocks, so that it does not grow
    /// past its accounted capacity.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for blocks past the end; an
    /// `InvalidData` [`Error::Io`] for a short read or a block whose
    /// length or CRC-32C does not match, with `out` unchanged; any other
    /// I/O error.
    pub(crate) fn read_blocks(&self, first: u64, n: u64, out: &mut Vec<u8>) -> Result<()> {
        if n == 0 || first.checked_add(n).is_none_or(|end| end > self.blocks()) {
            return Err(Error::InvalidArgument("a spill read past the last block"));
        }
        let at = first * BLOCK as u64;
        let phys = usize::try_from((n * BLOCK as u64).min(self.len - at))
            .map_err(|_| Error::InvalidArgument("a spill read larger than memory"))?;
        #[cfg(test)]
        spy::BLOCKS_READ.with(|c| c.set(c.get() + n));
        let start = out.len();
        out.resize(start + phys, 0);
        let checked = self.read_at(&mut out[start..], at).and_then(|got| {
            if got < phys {
                return Err(damaged("a spill file is shorter than written"));
            }
            Ok(compact(out, start))
        });
        match checked {
            Ok(Some(end)) => {
                out.truncate(end);
                Ok(())
            }
            Ok(None) => {
                out.truncate(start);
                Err(damaged("a spill file block fails its length or CRC-32C"))
            }
            Err(e) => {
                out.truncate(start);
                Err(e)
            }
        }
    }

    /// Removes the file now, once, and reports its bytes.
    fn discard(&mut self) {
        if !self.removed {
            self.removed = true;
            for s in self.segs.iter_mut() {
                drop(s.file.take());
                // Nothing to report from a failed removal: a file left in
                // a temporary location holds no database state, and the
                // next open removes it.
                let _ = self.tiers.remove(s.tier as usize, &s.path);
            }
            self.sink.counter(SPILL_BYTES, self.len);
        }
    }
}

impl Drop for SpillFile {
    fn drop(&mut self) {
        self.discard();
    }
}

/// Checks the blocks in `b[start..]`, read from a block boundary, and
/// moves their payloads together from `start`. Returns the end of the
/// payloads, or `None` if a block's length or CRC-32C does not match.
fn compact(b: &mut [u8], start: usize) -> Option<usize> {
    let end = b.len();
    let (mut r, mut w) = (start, start);
    while r < end {
        let block_end = (r + BLOCK).min(end);
        if block_end - r <= BLOCK_HEAD {
            return None;
        }
        let len = u32::from_le_bytes(b[r..r + 4].try_into().ok()?) as usize;
        let crc = u32::from_le_bytes(b[r + 4..r + 8].try_into().ok()?);
        let payload = r + BLOCK_HEAD..block_end;
        if len != payload.len() || crc32c::crc32c(&b[payload.clone()]) != crc {
            return None;
        }
        b.copy_within(payload, w);
        w += len;
        r = block_end;
    }
    Some(w)
}

/// Appends a stream of bytes to a [`SpillFile`] in blocks, through a
/// buffer of whole blocks.
pub(crate) struct SpillWriter {
    file: SpillFile,
    buf: Vec<u8>,
    /// Bytes of `buf` used: its capacity rounded down to whole blocks.
    cap: usize,
    /// Offset in `buf` of the header of the block being filled.
    open: Option<usize>,
    /// Payload bytes written.
    payload: u64,
}

impl SpillWriter {
    /// A writer of `file` through `buf`, whose capacity, rounded down to
    /// whole blocks, it uses and never exceeds.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `buf` cannot hold one block.
    pub(crate) fn new(file: SpillFile, mut buf: Vec<u8>) -> Result<SpillWriter> {
        let cap = buf.capacity() / BLOCK * BLOCK;
        if cap == 0 {
            return Err(Error::InvalidArgument(
                "a spill buffer smaller than one block",
            ));
        }
        buf.clear();
        Ok(SpillWriter {
            file,
            buf,
            cap,
            open: None,
            payload: 0,
        })
    }

    /// Payload bytes written so far: the position of the next byte.
    pub(crate) fn payload_len(&self) -> u64 {
        self.payload
    }

    /// Appends `bytes`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] from the storage, ENOSPC included; the file is then
    /// removed.
    pub(crate) fn write(&mut self, mut bytes: &[u8]) -> Result<()> {
        while !bytes.is_empty() {
            let h = match self.open {
                Some(h) => h,
                None => {
                    if self.buf.len() == self.cap {
                        self.flush()?;
                    }
                    let h = self.buf.len();
                    self.buf.extend_from_slice(&[0; BLOCK_HEAD]);
                    self.open = Some(h);
                    h
                }
            };
            let fill = self.buf.len() - h - BLOCK_HEAD;
            let n = (PAYLOAD - fill).min(bytes.len());
            self.buf.extend_from_slice(&bytes[..n]);
            self.payload += n as u64;
            bytes = &bytes[n..];
            if fill + n == PAYLOAD {
                self.seal(h);
            }
        }
        Ok(())
    }

    /// Writes the header of the block at `h`, which ends the buffer.
    fn seal(&mut self, h: usize) {
        let len = self.buf.len() - h - BLOCK_HEAD;
        let crc = crc32c::crc32c(&self.buf[h + BLOCK_HEAD..]);
        self.buf[h..h + 4].copy_from_slice(&(len as u32).to_le_bytes());
        self.buf[h + 4..h + 8].copy_from_slice(&crc.to_le_bytes());
        self.open = None;
    }

    /// Writes the buffer, whose blocks are all sealed, after the file's
    /// end. On an error the file is removed.
    fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        self.file.append(&self.buf)?;
        self.buf.clear();
        Ok(())
    }

    /// Seals the last block, writes what is buffered, and returns the file
    /// and the buffer.
    ///
    /// # Errors
    ///
    /// As [`SpillWriter::write`].
    pub(crate) fn finish(mut self) -> Result<(SpillFile, Vec<u8>)> {
        if let Some(h) = self.open {
            self.seal(h);
        }
        self.flush()?;
        Ok((self.file, self.buf))
    }
}

/// Memory a [`RunWriter`] reserves: its write buffer, the one-block buffers
/// of its offsets and of its block index, and the first and last keys. Its
/// filter, when it builds one, is charged by its caller.
pub(crate) const RUN_WRITER_MEMORY: usize = WRITE_BUFFER + 2 * BLOCK + 2 * RUN_KEY;
/// Memory a [`RunReader`] or a [`RunCursor`] reserves: one block, a key and
/// the footer. A reader's filter and block index are charged apart
/// ([`RunReader::accel_bytes`]).
pub(crate) const RUN_READER_MEMORY: usize = BLOCK + 3 * RUN_KEY + 64;
/// Longest footer: count, offset-array position, index position, index
/// entries, two key lengths and two keys.
const MAX_FOOTER: usize = 4 * 8 + 2 + RUN_KEY + 2 + RUN_KEY;
/// Shortest footer: four counters and two empty keys.
const MIN_FOOTER: usize = 4 * 8 + 2 + 2;
/// Key length of a pad record: the rest of its block holds no record.
const PAD: u32 = u32::MAX;
/// Bytes of a block-index entry on disk before its key: position,
/// ordinal and key length.
const INDEX_HEAD: usize = 8 + 8 + 2;

/// Bits of a run's Bloom filter per key: LevelDB's recommended setting
/// (R-LEVELDB @ `2946558` `include/leveldb/filter_policy.h`,
/// `util/bloom.cc:19-34`), about 0.84 % false positives with 6 probes.
const FILTER_BITS_PER_KEY: u64 = 10;
/// Probes per key: `bits per key × 0.69` (ln 2), rounded down, as LevelDB.
const FILTER_PROBES: u64 = 6;
/// Bytes a [`SpillMap`] charges each entry for its share of the filter of
/// the run it is frozen into: at least [`FILTER_BITS_PER_KEY`] bits.
pub(crate) const FILTER_KEY: u64 = 2;

/// A Bloom filter of a run's keys (rmp #131): a lookup of a key it
/// excludes reads no block of the run. Double hashing of one 64-bit
/// SipHash-1-3 value, `h1 + i × h2` (Kirsch and Mitzenmacher), as LevelDB
/// derives its probes from one hash and a rotated delta
/// (`util/bloom.cc:46-51`). A false positive costs one block read, never a
/// wrong answer.
pub(crate) struct Bloom {
    words: Vec<u64>,
    bits: u64,
}

impl Bloom {
    /// A filter sized for `keys` keys: at least 64 bits.
    fn new(keys: u64) -> Bloom {
        let bits = Bloom::bits_for(keys);
        Bloom {
            words: vec![0; usize::try_from(bits / 64).unwrap_or(usize::MAX)],
            bits,
        }
    }

    fn bits_for(keys: u64) -> u64 {
        keys.saturating_mul(FILTER_BITS_PER_KEY)
            .max(64)
            .div_ceil(64)
            .saturating_mul(64)
    }

    /// Bytes of the filter for `keys` keys.
    pub(crate) fn bytes_for(keys: u64) -> u64 {
        Bloom::bits_for(keys) / 8
    }

    /// The hash of `key` the probes are derived from.
    pub(crate) fn hash(key: &[u8]) -> u64 {
        use std::hash::Hasher;
        let mut h = std::hash::DefaultHasher::new();
        h.write(key);
        h.finish()
    }

    fn probes(&self, h: u64) -> impl Iterator<Item = u64> + '_ {
        let (h1, h2) = (h & 0xFFFF_FFFF, (h >> 32) | 1);
        (0..FILTER_PROBES).map(move |i| h1.wrapping_add(i.wrapping_mul(h2)) % self.bits)
    }

    fn add(&mut self, h: u64) {
        let (h1, h2) = (h & 0xFFFF_FFFF, (h >> 32) | 1);
        for i in 0..FILTER_PROBES {
            let bit = h1.wrapping_add(i.wrapping_mul(h2)) % self.bits;
            self.words[(bit / 64) as usize] |= 1 << (bit % 64);
        }
    }

    /// Whether the key of hash `h` may be in the run: `false` means it is
    /// not.
    pub(crate) fn may_contain(&self, h: u64) -> bool {
        self.probes(h)
            .all(|bit| self.words[(bit / 64) as usize] & (1 << (bit % 64)) != 0)
    }

    /// Bytes the filter holds.
    fn bytes(&self) -> u64 {
        (self.words.capacity() * 8) as u64
    }
}

/// Writes the pad of the `rest` bytes left in the current block of `w`.
fn pad(w: &mut SpillWriter, rest: usize) -> Result<()> {
    if rest < RECORD_HEAD {
        // Fewer bytes than a record header: skipped by rule.
        return w.write(&ZEROS.0[..rest]);
    }
    let mut h = [0u8; RECORD_HEAD];
    h[..4].copy_from_slice(&PAD.to_le_bytes());
    h[4..].copy_from_slice(&((rest - RECORD_HEAD) as u32).to_le_bytes());
    w.write(&h)?;
    w.write(&ZEROS.0[..rest - RECORD_HEAD])
}

/// Writes a run: records in strictly increasing key order.
///
/// The offsets and the block index go to two more spill files while the
/// records are written, and are copied after them by [`RunWriter::finish`],
/// so the writer's memory does not grow with the record count.
pub(crate) struct RunWriter {
    data: SpillWriter,
    offsets: SpillWriter,
    index: SpillWriter,
    /// Entries written to `index`.
    index_entries: u64,
    /// The block of the last index entry.
    indexed: Option<u64>,
    /// The filter of the keys added, when the caller asked for one.
    filter: Option<Bloom>,
    count: u64,
    first: Vec<u8>,
    last: Vec<u8>,
    /// `None` when the caller accounts for the writer's memory
    /// ([`RunWriter::uncharged`]).
    _memory: Option<Reservation>,
}

impl RunWriter {
    /// Starts a run in `dir`, reserving its buffers from `pool`'s
    /// accountant (TS-08). It builds no filter.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the reservation does not fit the cap;
    /// [`Error::Io`] if a file cannot be created.
    pub(crate) fn new(dir: &mut SpillDir, pool: &Pool) -> Result<RunWriter> {
        let memory = pool.reserve(RUN_WRITER_MEMORY as u64)?;
        RunWriter::start(dir, Some(memory), None)
    }

    /// Starts a run in `dir` whose memory, [`RUN_WRITER_MEMORY`] bytes and
    /// [`Bloom::bytes_for`] `filter_keys` when it is given, the caller has
    /// reserved from its workspace (a [`SpillMap`]). With `filter_keys`,
    /// the writer builds a filter sized for that many keys.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file cannot be created.
    pub(crate) fn uncharged(dir: &mut SpillDir, filter_keys: Option<u64>) -> Result<RunWriter> {
        RunWriter::start(dir, None, filter_keys.map(Bloom::new))
    }

    fn start(
        dir: &mut SpillDir,
        memory: Option<Reservation>,
        filter: Option<Bloom>,
    ) -> Result<RunWriter> {
        let data = SpillWriter::new(dir.create()?, Vec::with_capacity(WRITE_BUFFER))?;
        let offsets = SpillWriter::new(dir.create()?, Vec::with_capacity(BLOCK))?;
        let index = SpillWriter::new(dir.create()?, Vec::with_capacity(BLOCK))?;
        Ok(RunWriter {
            data,
            offsets,
            index,
            index_entries: 0,
            indexed: None,
            filter,
            count: 0,
            first: Vec::with_capacity(RUN_KEY),
            last: Vec::with_capacity(RUN_KEY),
            _memory: memory,
        })
    }

    /// Appends one record.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key longer than [`RUN_KEY`] bytes, a
    /// value of 4 GiB or more, or a key not above the previous one;
    /// [`Error::Io`] if a file cannot be written.
    pub(crate) fn add(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > RUN_KEY || u32::try_from(value.len()).is_err() {
            return Err(Error::InvalidArgument("run record too long"));
        }
        if self.count > 0 && key <= self.last.as_slice() {
            return Err(Error::InvalidArgument(
                "run keys are not strictly increasing",
            ));
        }
        // A record that does not fit in the rest of its block starts the
        // next one, so that a lookup reads one block (rmp #131).
        let len = RECORD_HEAD + key.len() + value.len();
        let off = (self.data.payload_len() % PAYLOAD as u64) as usize;
        if off != 0 && len > PAYLOAD - off {
            pad(&mut self.data, PAYLOAD - off)?;
        }
        let pos = self.data.payload_len();
        let block = pos / PAYLOAD as u64;
        if self.indexed != Some(block) {
            self.index.write(&pos.to_le_bytes())?;
            self.index.write(&self.count.to_le_bytes())?;
            self.index.write(&(key.len() as u16).to_le_bytes())?;
            self.index.write(key)?;
            self.index_entries += 1;
            self.indexed = Some(block);
        }
        if let Some(f) = self.filter.as_mut() {
            f.add(Bloom::hash(key));
        }
        self.offsets.write(&pos.to_le_bytes())?;
        self.data.write(&record_head(key, value))?;
        self.data.write(key)?;
        self.data.write(value)?;
        if self.count == 0 {
            self.first.extend_from_slice(key);
        }
        self.last.clear();
        self.last.extend_from_slice(key);
        self.count += 1;
        Ok(())
    }

    /// Writes the offset array, the block index and the footer, and
    /// returns the run's file; a filter is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file cannot be written or read back.
    pub(crate) fn finish(self) -> Result<SpillFile> {
        Ok(self.finish_run()?.0)
    }

    /// As [`RunWriter::finish`], and returns the filter built, which the
    /// caller hands to the run's reader ([`RunReader::set_filter`]).
    ///
    /// # Errors
    ///
    /// As [`RunWriter::finish`].
    pub(crate) fn finish_run(mut self) -> Result<(SpillFile, Option<Bloom>)> {
        let offsets_at = self.data.payload_len();
        let (offsets, buf) = self.offsets.finish()?;
        let buf = copy_blocks(&offsets, buf, &mut self.data)?;
        drop((offsets, buf));
        let index_at = self.data.payload_len();
        let (index, buf) = self.index.finish()?;
        let buf = copy_blocks(&index, buf, &mut self.data)?;
        drop((index, buf));
        let mut footer = Vec::with_capacity(MAX_FOOTER + 8);
        footer.extend_from_slice(&self.count.to_le_bytes());
        footer.extend_from_slice(&offsets_at.to_le_bytes());
        footer.extend_from_slice(&index_at.to_le_bytes());
        footer.extend_from_slice(&self.index_entries.to_le_bytes());
        for k in [&self.first, &self.last] {
            footer.extend_from_slice(&(k.len() as u16).to_le_bytes());
            footer.extend_from_slice(k);
        }
        footer.extend_from_slice(&(footer.len() as u32).to_le_bytes());
        let crc = crc32c::crc32c(&footer);
        footer.extend_from_slice(&crc.to_le_bytes());
        self.data.write(&footer)?;
        let (file, _) = self.data.finish()?;
        Ok((file, self.filter))
    }
}

/// Appends the payload of every block of `from` to `to`, through `buf`
/// (one block), and returns `buf`.
fn copy_blocks(from: &SpillFile, mut buf: Vec<u8>, to: &mut SpillWriter) -> Result<Vec<u8>> {
    for b in 0..from.blocks() {
        buf.clear();
        from.read_blocks(b, 1, &mut buf)?;
        to.write(&buf)?;
    }
    Ok(buf)
}

/// A cache of one block of a spill file.
struct Block {
    /// The cached block, `None` when empty.
    index: Option<u64>,
    data: Vec<u8>,
}

impl Block {
    fn new() -> Block {
        Block {
            index: None,
            data: Vec::with_capacity(BLOCK),
        }
    }

    /// Fills `out` from payload position `pos` of `file`.
    fn read(&mut self, file: &SpillFile, pos: u64, out: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < out.len() {
            let p = pos + done as u64;
            let (b, off) = (p / PAYLOAD as u64, (p % PAYLOAD as u64) as usize);
            if self.index != Some(b) {
                self.index = None;
                self.data.clear();
                if b >= file.blocks() {
                    return Err(damaged("a run position past its end"));
                }
                file.read_blocks(b, 1, &mut self.data)?;
                self.index = Some(b);
            }
            if off >= self.data.len() {
                return Err(damaged("a run position past its end"));
            }
            let n = (self.data.len() - off).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.data[off..off + n]);
            done += n;
        }
        Ok(())
    }

    /// `len` bytes from payload position `pos` of `file` into `out`.
    fn read_vec(
        &mut self,
        file: &SpillFile,
        pos: u64,
        len: usize,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.clear();
        out.resize(len, 0);
        self.read(file, pos, out)
    }

    fn u64_at(&mut self, file: &SpillFile, pos: u64) -> Result<u64> {
        let mut b = [0u8; 8];
        self.read(file, pos, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    /// The key and value lengths of the record at `pos`.
    fn head(&mut self, file: &SpillFile, pos: u64) -> Result<(usize, usize)> {
        let mut h = [0u8; RECORD_HEAD];
        self.read(file, pos, &mut h)?;
        Ok(head_lens(&h))
    }

    /// The position of the record at or after `pos`, past a pad: the
    /// caller knows that a record follows.
    fn skip_pad(&mut self, file: &SpillFile, mut pos: u64) -> Result<u64> {
        loop {
            let rest = PAYLOAD - (pos % PAYLOAD as u64) as usize;
            if rest < RECORD_HEAD {
                pos += rest as u64;
                continue;
            }
            let (k, v) = self.head(file, pos)?;
            if k == PAD as usize {
                if v != rest - RECORD_HEAD {
                    return Err(damaged("a run pad of a wrong length"));
                }
                pos += rest as u64;
                continue;
            }
            return Ok(pos);
        }
    }
}

/// The parts of a run that its lookups read.
struct RunIndex {
    count: u64,
    offsets_at: u64,
    index_at: u64,
    index_entries: u64,
    /// Bytes of the block index on disk.
    index_len: u64,
}

impl RunIndex {
    /// The payload position of record `i`.
    fn offset(&self, cache: &mut Block, file: &SpillFile, i: u64) -> Result<u64> {
        let pos = cache.u64_at(file, self.offsets_at + 8 * i)?;
        if pos >= self.offsets_at {
            return Err(damaged("a run offset past its records"));
        }
        Ok(pos)
    }

    /// The index of the first record whose key is at least `key`, or the
    /// count if there is none; `scratch` holds the keys compared.
    fn lower_bound(
        &self,
        cache: &mut Block,
        file: &SpillFile,
        key: &[u8],
        scratch: &mut Vec<u8>,
    ) -> Result<u64> {
        let (mut lo, mut hi) = (0, self.count);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let pos = self.offset(cache, file, mid)?;
            let (k, _) = cache.head(file, pos)?;
            cache.read_vec(file, pos + RECORD_HEAD as u64, k, scratch)?;
            if scratch.as_slice() < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Ok(lo)
    }
}

/// A run's block index in memory: per block where a record starts, the
/// position and ordinal of that record and the end of its key in `keys`.
struct BlockIndex {
    entries: Vec<(u64, u64, u32)>,
    keys: Vec<u8>,
}

impl BlockIndex {
    fn key(&self, i: usize) -> &[u8] {
        let start = if i == 0 {
            0
        } else {
            self.entries[i - 1].2 as usize
        };
        &self.keys[start..self.entries[i].2 as usize]
    }

    fn bytes(&self) -> u64 {
        (self.entries.capacity() * size_of::<(u64, u64, u32)>() + self.keys.capacity()) as u64
    }
}

/// The block cache and key buffer of a reader's point lookups.
struct Probe {
    cache: Block,
    key: Vec<u8>,
}

impl Probe {
    fn new() -> Probe {
        Probe {
            cache: Block::new(),
            key: Vec::with_capacity(RUN_KEY),
        }
    }
}

/// Reads a run written by [`RunWriter`].
pub(crate) struct RunReader {
    file: SpillFile,
    index: RunIndex,
    first: Vec<u8>,
    last: Vec<u8>,
    /// The block cache of point lookups and seeks, kept between calls; a
    /// call that finds it borrowed uses a cache of its own.
    probe: std::cell::RefCell<Probe>,
    /// The block index, once loaded ([`RunReader::load_index`]).
    blocks: Option<BlockIndex>,
    /// The filter of the run's keys, if its writer built one.
    filter: Option<Bloom>,
    /// `None` when the caller accounts for the reader's memory.
    _memory: Option<Reservation>,
    /// The block index's memory, when [`RunReader::open`] reserved it.
    _index_memory: Option<Reservation>,
}

impl RunReader {
    /// Opens the run in `file`, reading and checking its footer, and
    /// reserves its block cache and its block index from `pool`'s
    /// accountant.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; an `InvalidData` [`Error::Io`] if the file
    /// is not a whole run; any other I/O error.
    pub(crate) fn open(file: SpillFile, pool: &Pool) -> Result<RunReader> {
        let memory = pool.reserve(RUN_READER_MEMORY as u64)?;
        let mut r = RunReader::read(file, Some(memory))?;
        r._index_memory = Some(pool.reserve(r.index_bytes())?);
        r.load_index()?;
        Ok(r)
    }

    /// Opens the run in `file`, without its block index, whose memory,
    /// [`RUN_READER_MEMORY`] bytes, the caller has reserved from its
    /// workspace (a [`SpillMap`]).
    ///
    /// # Errors
    ///
    /// As [`RunReader::open`], [`Error::MemoryLimit`] excepted.
    pub(crate) fn uncharged(file: SpillFile) -> Result<RunReader> {
        RunReader::read(file, None)
    }

    fn read(file: SpillFile, memory: Option<Reservation>) -> Result<RunReader> {
        let mut cache = Block::new();
        let len = file.payload_len();
        if len < 8 {
            return Err(damaged("a run without a footer"));
        }
        let mut trailer = [0u8; 8];
        cache.read(&file, len - 8, &mut trailer)?;
        let flen = u32::from_le_bytes(trailer[..4].try_into().expect("4 bytes")) as usize;
        let crc = u32::from_le_bytes(trailer[4..].try_into().expect("4 bytes"));
        if !(MIN_FOOTER..=MAX_FOOTER).contains(&flen) || flen as u64 + 8 > len {
            return Err(damaged("a run footer of a wrong length"));
        }
        let mut footer = Vec::with_capacity(MAX_FOOTER + 4);
        cache.read_vec(&file, len - 8 - flen as u64, flen, &mut footer)?;
        footer.extend_from_slice(&trailer[..4]);
        if crc32c::crc32c(&footer) != crc {
            return Err(damaged("a run footer fails its CRC-32C"));
        }
        let word =
            |i: usize| u64::from_le_bytes(footer[8 * i..8 * i + 8].try_into().expect("8 bytes"));
        let (count, offsets_at, index_at, index_entries) = (word(0), word(1), word(2), word(3));
        let mut at = 32;
        let mut key = || -> Result<Vec<u8>> {
            let n = footer
                .get(at..at + 2)
                .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
                .ok_or_else(|| damaged("a malformed run footer"))?;
            let k = footer
                .get(at + 2..at + 2 + n)
                .ok_or_else(|| damaged("a malformed run footer"))?
                .to_vec();
            at += 2 + n;
            Ok(k)
        };
        let (first, last) = (key()?, key()?);
        let offsets_end = count.checked_mul(8).and_then(|o| o.checked_add(offsets_at));
        let index_len = (len - 8 - flen as u64).checked_sub(index_at);
        let index_min = index_entries.checked_mul(INDEX_HEAD as u64);
        let whole = offsets_end == Some(index_at)
            && index_len
                .zip(index_min)
                .is_some_and(|(l, m)| l >= m && l - m <= index_entries * RUN_KEY as u64)
            && index_entries <= count
            && (count == 0) == (index_entries == 0);
        if at != flen || !whole {
            return Err(damaged("a malformed run footer"));
        }
        Ok(RunReader {
            file,
            index: RunIndex {
                count,
                offsets_at,
                index_at,
                index_entries,
                index_len: index_len.unwrap_or(0),
            },
            first,
            last,
            probe: std::cell::RefCell::new(Probe {
                cache,
                key: Vec::with_capacity(RUN_KEY),
            }),
            blocks: None,
            filter: None,
            _memory: memory,
            _index_memory: None,
        })
    }

    /// Records in the run.
    pub(crate) fn len(&self) -> u64 {
        self.index.count
    }

    /// The smallest and the largest key; empty for an empty run.
    pub(crate) fn bounds(&self) -> (&[u8], &[u8]) {
        (&self.first, &self.last)
    }

    /// Bytes [`RunReader::load_index`] allocates: the index entries and
    /// their keys.
    pub(crate) fn index_bytes(&self) -> u64 {
        let n = self.index.index_entries;
        let keys = self.index.index_len - n * INDEX_HEAD as u64;
        n * size_of::<(u64, u64, u32)>() as u64 + keys
    }

    /// Reads the block index into memory: point lookups then read one
    /// block of the run.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a malformed index or a block that
    /// fails its CRC-32C; any other I/O error.
    pub(crate) fn load_index(&mut self) -> Result<()> {
        let bytes = self.index_bytes();
        let n = self.index.index_entries;
        let mut entries = Vec::with_capacity(n as usize);
        let keys_cap = bytes - n * size_of::<(u64, u64, u32)>() as u64;
        let mut keys = Vec::with_capacity(keys_cap as usize);
        let cache = &mut self.probe.get_mut().cache;
        let mut pos = self.index.index_at;
        let mut head = [0u8; INDEX_HEAD];
        let mut prev: Option<(u64, u64)> = None;
        for _ in 0..n {
            cache.read(&self.file, pos, &mut head)?;
            let at = u64::from_le_bytes(head[..8].try_into().expect("8 bytes"));
            let ord = u64::from_le_bytes(head[8..16].try_into().expect("8 bytes"));
            let k = usize::from(u16::from_le_bytes([head[16], head[17]]));
            let ordered = prev.is_none_or(|(p, o)| at > p && ord > o);
            if !ordered || at >= self.index.offsets_at || ord >= self.index.count || k > RUN_KEY {
                return Err(damaged("a malformed run index"));
            }
            if keys.len() + k > keys.capacity() {
                return Err(damaged("a malformed run index"));
            }
            let start = keys.len();
            keys.resize(start + k, 0);
            cache.read(&self.file, pos + INDEX_HEAD as u64, &mut keys[start..])?;
            entries.push((at, ord, keys.len() as u32));
            prev = Some((at, ord));
            pos += (INDEX_HEAD + k) as u64;
        }
        if keys.len() as u64 != keys_cap || (n > 0 && entries[0].0 != 0) {
            return Err(damaged("a malformed run index"));
        }
        self.blocks = Some(BlockIndex { entries, keys });
        Ok(())
    }

    /// Gives the reader the filter its writer built.
    pub(crate) fn set_filter(&mut self, filter: Option<Bloom>) {
        self.filter = filter;
    }

    /// Bytes of the filter and of the block index held.
    pub(crate) fn accel_bytes(&self) -> u64 {
        self.filter.as_ref().map_or(0, Bloom::bytes)
            + self.blocks.as_ref().map_or(0, BlockIndex::bytes)
    }

    /// Whether the filter, if any, admits the key of hash `h` (tests).
    #[cfg(test)]
    pub(crate) fn filter_admits(&self, h: u64) -> bool {
        self.filter.as_ref().is_none_or(|f| f.may_contain(h))
    }

    /// Whether the reader holds a filter and a block index (tests).
    #[cfg(test)]
    pub(crate) fn accelerated(&self) -> bool {
        self.filter.is_some() && self.blocks.is_some()
    }

    /// The ordinal and position of the first record whose key is at least
    /// `key`, or the count and the offset array's position if none.
    fn locate(&self, cache: &mut Block, key: &[u8], scratch: &mut Vec<u8>) -> Result<(u64, u64)> {
        let Some(bi) = &self.blocks else {
            let i = self.index.lower_bound(cache, &self.file, key, scratch)?;
            let pos = if i < self.index.count {
                self.index.offset(cache, &self.file, i)?
            } else {
                self.index.offsets_at
            };
            return Ok((i, pos));
        };
        let n = bi.entries.len();
        // The last block whose first key is at most `key`.
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if bi.key(mid) <= key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return Ok(match bi.entries.first() {
                Some(&(pos, ord, _)) => (ord, pos),
                None => (self.index.count, self.index.offsets_at),
            });
        }
        let (mut pos, mut ord, _) = bi.entries[lo - 1];
        let (end_ord, end_pos) = match bi.entries.get(lo) {
            Some(&(p, o, _)) => (o, p),
            None => (self.index.count, self.index.offsets_at),
        };
        // The records starting in that block: one block read.
        while ord < end_ord {
            pos = cache.skip_pad(&self.file, pos)?;
            let (k, v) = cache.head(&self.file, pos)?;
            cache.read_vec(&self.file, pos + RECORD_HEAD as u64, k, scratch)?;
            if scratch.as_slice() >= key {
                return Ok((ord, pos));
            }
            pos += (RECORD_HEAD + k + v) as u64;
            ord += 1;
        }
        Ok((end_ord, end_pos))
    }

    /// Point lookup: puts the value of `key` in `value` and returns `true`,
    /// or returns `false` if the run does not hold `key`.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] if a block fails its CRC-32C or the
    /// run is malformed; any other I/O error.
    pub(crate) fn get(&mut self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        self.lookup(key, value)
    }

    /// [`RunReader::get`] through `&self`.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn lookup(&self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        self.lookup_hashed(key, Bloom::hash(key), value)
    }

    /// [`RunReader::lookup`] of `key`, whose [`Bloom::hash`] is `h`: no
    /// block is read when the filter excludes the key, one block (more for
    /// a record longer than a block) when the reader holds its index.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn lookup_hashed(&self, key: &[u8], h: u64, value: &mut Vec<u8>) -> Result<bool> {
        if self.index.count == 0 || key < self.first.as_slice() || key > self.last.as_slice() {
            return Ok(false);
        }
        if self.filter.as_ref().is_some_and(|f| !f.may_contain(h)) {
            return Ok(false);
        }
        self.with_probe(|p| {
            let (i, pos) = self.locate(&mut p.cache, key, &mut p.key)?;
            if i == self.index.count {
                return Ok(false);
            }
            let (k, v) = p.cache.head(&self.file, pos)?;
            p.cache
                .read_vec(&self.file, pos + RECORD_HEAD as u64, k, &mut p.key)?;
            if p.key.as_slice() != key {
                return Ok(false);
            }
            p.cache
                .read_vec(&self.file, pos + (RECORD_HEAD + k) as u64, v, value)?;
            Ok(true)
        })
    }

    /// Runs `f` with the reader's probe, or a probe of this call when it
    /// is borrowed.
    fn with_probe<T>(&self, f: impl FnOnce(&mut Probe) -> Result<T>) -> Result<T> {
        match self.probe.try_borrow_mut() {
            Ok(mut p) => f(&mut p),
            Err(_) => f(&mut Probe::new()),
        }
    }

    /// The first record whose key is at least `key` (above it, unless
    /// `inclusive`) into `k` and `v`; `false` if there is none.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn seek(
        &self,
        key: &[u8],
        inclusive: bool,
        k: &mut Vec<u8>,
        v: &mut Vec<u8>,
    ) -> Result<bool> {
        if self.index.count == 0 || key > self.last.as_slice() {
            return Ok(false);
        }
        self.with_probe(|p| {
            let cache = &mut p.cache;
            let (mut i, mut pos) = if key <= self.first.as_slice() {
                (0, 0)
            } else {
                self.locate(cache, key, k)?
            };
            loop {
                if i == self.index.count {
                    return Ok(false);
                }
                pos = cache.skip_pad(&self.file, pos)?;
                let (kl, vl) = cache.head(&self.file, pos)?;
                cache.read_vec(&self.file, pos + RECORD_HEAD as u64, kl, k)?;
                if !inclusive && k.as_slice() == key {
                    pos += (RECORD_HEAD + kl + vl) as u64;
                    i += 1;
                    continue;
                }
                cache.read_vec(&self.file, pos + (RECORD_HEAD + kl) as u64, vl, v)?;
                return Ok(true);
            }
        })
    }

    /// A cursor over the records whose key is at least `lower`, in key
    /// order, with its own block cache reserved from `pool`.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; as [`RunReader::get`].
    pub(crate) fn range(&self, lower: &[u8], pool: &Pool) -> Result<RunCursor<'_>> {
        let memory = pool.reserve(RUN_READER_MEMORY as u64)?;
        self.cursor(lower, Some(memory))
    }

    /// [`RunReader::range`] with its memory, [`RUN_READER_MEMORY`] bytes,
    /// reserved by the caller.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn range_uncharged(&self, lower: &[u8]) -> Result<RunCursor<'_>> {
        self.cursor(lower, None)
    }

    fn cursor(&self, lower: &[u8], memory: Option<Reservation>) -> Result<RunCursor<'_>> {
        let mut cache = Block::new();
        let mut scratch = Vec::with_capacity(RUN_KEY);
        let (next, pos) = self.locate(&mut cache, lower, &mut scratch)?;
        Ok(RunCursor {
            run: self,
            cache,
            next,
            pos,
            _memory: memory,
        })
    }
}

/// A cursor of [`RunReader::range`].
pub(crate) struct RunCursor<'r> {
    run: &'r RunReader,
    cache: Block,
    /// Index of the next record.
    next: u64,
    /// Payload position of the next record, or of a pad before it.
    pos: u64,
    _memory: Option<Reservation>,
}

impl RunCursor<'_> {
    /// Puts the next record in `key` and `value` and returns `true`, or
    /// returns `false` after the last.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn next_into(&mut self, key: &mut Vec<u8>, value: &mut Vec<u8>) -> Result<bool> {
        if self.next == self.run.index.count {
            return Ok(false);
        }
        let file = &self.run.file;
        self.pos = self.cache.skip_pad(file, self.pos)?;
        let (k, v) = self.cache.head(file, self.pos)?;
        let at = self.pos + RECORD_HEAD as u64;
        if at + (k + v) as u64 > self.run.index.offsets_at {
            return Err(damaged("a run record past its records"));
        }
        self.cache.read_vec(file, at, k, key)?;
        self.cache.read_vec(file, at + k as u64, v, value)?;
        self.pos = at + (k + v) as u64;
        self.next += 1;
        Ok(true)
    }
}

/// The kind of the spill files of a statement's operators: sorter runs,
/// row spools and maps (TS-05 Names).
pub(crate) const OP_KIND: &str = "op";

/// The memory of a user that can spill (module documentation).
pub(crate) trait Budget {
    /// The error the user returns: the storage's, or a statement's.
    type Error: From<Error>;

    /// Asks for `bytes` more. `Ok(false)` refuses them: the user spills and
    /// continues within what it holds.
    ///
    /// # Errors
    ///
    /// A failure other than a refusal: the database became unusable, or an
    /// I/O error while the pool freed a slot.
    fn try_grow(&mut self, bytes: u64) -> std::result::Result<bool, Self::Error>;

    /// Asks for `bytes` more that the user cannot work without: its
    /// minimum workspace, or the buffers of its longest record. Granted
    /// past the quota.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] (51N72) or [`Error::TransactionMemoryLimit`]
    /// (51N73) when they are refused; as [`Budget::try_grow`].
    fn must_grow(&mut self, bytes: u64) -> std::result::Result<(), Self::Error>;

    /// Called once per record by a loop that does not return to its caller
    /// (a merge pass, a freeze): a statement's status check.
    ///
    /// # Errors
    ///
    /// The check's error (25N14 when the statement is cancelled).
    fn tick(&mut self) -> std::result::Result<(), Self::Error> {
        Ok(())
    }

    /// Called with the bytes of a record by a loop over records of any size
    /// (a merge pass, the comparisons of a sort's long keys): a status check
    /// by bytes, where [`Budget::tick`] checks by records.
    ///
    /// # Errors
    ///
    /// As [`Budget::tick`].
    fn walked(&mut self, bytes: u64) -> std::result::Result<(), Self::Error> {
        let _ = bytes;
        Ok(())
    }
}

/// Asks `b` for `bytes`, past its quota if it refuses them.
///
/// # Errors
///
/// As [`Budget::must_grow`].
pub(crate) fn grow<B: Budget>(b: &mut B, bytes: u64) -> std::result::Result<(), B::Error> {
    if !b.try_grow(bytes)? {
        b.must_grow(bytes)?;
    }
    Ok(())
}

/// A budget reserved whole when its user starts: the sorter of an index
/// build or a fast load (TS-08). [`Budget::must_grow`] past it, for a
/// record longer than it allows, charges the accountant directly.
#[derive(Debug)]
pub(crate) struct Fixed {
    res: Reservation,
    used: u64,
    /// The status whose stop ends the work ([`Budget::tick`]).
    status: Option<crate::sync::Arc<crate::tx::status::Status>>,
}

impl Fixed {
    /// Reserves `bytes` from `pool`'s accountant.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if they do not fit the cap.
    pub(crate) fn reserve(pool: &Pool, bytes: u64) -> Result<Fixed> {
        Ok(Fixed {
            res: pool.reserve(bytes)?,
            used: 0,
            status: None,
        })
    }

    /// This budget for the work of the request of `engine`'s handle.
    pub(crate) fn of(mut self, engine: &crate::storage::engine::Engine) -> Fixed {
        self.status = engine.status().cloned();
        self
    }

    /// Bytes reserved.
    pub(crate) fn bytes(&self) -> u64 {
        self.res.bytes()
    }
}

impl Budget for Fixed {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        match self.used.checked_add(bytes) {
            Some(t) if t <= self.res.bytes() => {
                self.used = t;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        let t = self
            .used
            .checked_add(bytes)
            .ok_or(Error::MemoryLimit { requested: bytes })?;
        let more = t.saturating_sub(self.res.bytes());
        if more > 0 && !self.res.try_extend(more) {
            return Err(Error::MemoryLimit { requested: more });
        }
        self.used = t;
        Ok(())
    }

    fn tick(&mut self) -> Result<()> {
        match self.status.as_ref().and_then(|s| s.reason()) {
            Some(r) => Err(Error::Stopped(r)),
            None => Ok(()),
        }
    }
}

/// A budget that grants bytes from the pool up to a quota, for a user
/// with no budget of its own: a large commit's derived writes and an index
/// scan's own keys (rmp #87). [`Budget::try_grow`] refuses above the quota
/// or when the cap does; [`Budget::must_grow`] reserves past the quota.
pub(crate) struct Quota<'p> {
    pool: &'p Pool,
    res: Option<Reservation>,
    quota: u64,
}

impl<'p> Quota<'p> {
    /// A budget of at most `quota` bytes from `pool`.
    pub(crate) fn new(pool: &'p Pool, quota: u64) -> Quota<'p> {
        Quota {
            pool,
            res: None,
            quota,
        }
    }

    fn held(&self) -> u64 {
        self.res.as_ref().map_or(0, Reservation::bytes)
    }

    /// The bytes granted, for a user that keeps them after it stops
    /// asking.
    pub(crate) fn into_reservation(self) -> Option<Reservation> {
        self.res
    }

    fn take(&mut self, r: Reservation) {
        match self.res.as_mut() {
            Some(c) => c.absorb(r),
            None => self.res = Some(r),
        }
    }
}

impl Budget for Quota<'_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        if self.held().saturating_add(bytes) > self.quota {
            return Ok(false);
        }
        match self.pool.reserve(bytes) {
            Ok(r) => {
                self.take(r);
                Ok(true)
            }
            Err(Error::MemoryLimit { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        let r = self.pool.reserve(bytes)?;
        self.take(r);
        Ok(())
    }
}

/// A spill file of records read in order through a buffer of whole
/// blocks, each block checked against its CRC-32C before its records are
/// used. The buffer must hold the longest record and one block.
pub(crate) struct RecordReader {
    file: SpillFile,
    /// The next block to read.
    next: u64,
    buf: Vec<u8>,
    /// Offset in `buf` of the current record.
    at: usize,
}

impl RecordReader {
    /// A reader of `file` from its start, through `buf`, whose capacity it
    /// keeps.
    pub(crate) fn new(file: SpillFile, mut buf: Vec<u8>) -> RecordReader {
        buf.clear();
        RecordReader {
            file,
            next: 0,
            buf,
            at: 0,
        }
    }

    /// The file read.
    pub(crate) fn file(&self) -> &SpillFile {
        &self.file
    }

    /// Makes the record at the current position whole in the buffer.
    /// Returns `false` at the end of the file.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a block that fails its CRC-32C, a
    /// file that ends inside a record or a buffer too small for a record;
    /// any other I/O error.
    pub(crate) fn fill(&mut self) -> Result<bool> {
        loop {
            let have = self.buf.len() - self.at;
            if have >= RECORD_HEAD && have >= record_len(&self.buf[self.at..]) {
                return Ok(true);
            }
            let left = self.file.blocks() - self.next;
            if left == 0 {
                if have == 0 {
                    return Ok(false);
                }
                return Err(damaged("a spill file ends inside a record"));
            }
            // Move the partial record to the front and read whole blocks
            // after it.
            self.buf.copy_within(self.at.., 0);
            self.buf.truncate(have);
            self.at = 0;
            let n = (((self.buf.capacity() - have) / BLOCK) as u64).min(left);
            if n == 0 {
                return Err(damaged(
                    "a spill read buffer smaller than a record and a block",
                ));
            }
            self.file.read_blocks(self.next, n, &mut self.buf)?;
            self.next += n;
        }
    }

    /// The key and value of the current record, made whole by
    /// [`RecordReader::fill`].
    pub(crate) fn current(&self) -> (&[u8], &[u8]) {
        let (k, v, _) = record(&self.buf, self.at);
        (k, v)
    }

    /// A reader of the same file from its start, through the same buffer.
    fn restart(self) -> RecordReader {
        RecordReader::new(self.file, self.buf)
    }

    /// The read buffer, emptied, for a reader of another file.
    pub(crate) fn take_buf(&mut self) -> Vec<u8> {
        let mut b = std::mem::take(&mut self.buf);
        b.clear();
        self.at = 0;
        b
    }

    /// Moves past the current record.
    pub(crate) fn advance(&mut self) {
        let (_, _, n) = record(&self.buf, self.at);
        self.at += n;
    }
}

/// The states of a [`RowSpool`].
enum Spool {
    /// Records in memory, in the record format.
    Memory(Vec<u8>),
    /// Records written to a file.
    Writing(SpillWriter),
    /// The records in memory, read from offset `at`.
    ReadMemory { buf: Vec<u8>, at: usize },
    /// The records read back from their file; `started` once one was
    /// returned, so that the next call moves past it.
    ReadFile { reader: RecordReader, started: bool },
    /// Between two states, and after a failure.
    Failed,
}

/// A first-in first-out spool of records (design Q4 of M-S8Q, rmp #86):
/// [`RowSpool::push`] appends records in memory while its budget grants
/// them; at the first refusal it writes them, and every later record, to
/// one spill file. [`RowSpool::next`] then returns them in the order they
/// were pushed, from memory or from the file through one buffer; a record
/// cannot be pushed once reading has started. Its file is removed when it
/// is dropped. A statement's operators encode rows into records with the
/// row codec ([`crate::types::record::encode_row`]).
pub(crate) struct RowSpool {
    dir: SpillDir,
    /// Bytes the budget granted: the buffers below never hold more.
    granted: u64,
    state: Spool,
    records: u64,
    /// The longest record, header included.
    longest: usize,
}

impl RowSpool {
    /// An empty spool whose file, if it needs one, is created in `dir`.
    pub(crate) fn new(dir: SpillDir) -> RowSpool {
        RowSpool {
            dir,
            granted: 0,
            state: Spool::Memory(Vec::new()),
            records: 0,
            longest: 0,
        }
    }

    /// Records pushed.
    pub(crate) fn len(&self) -> u64 {
        self.records
    }

    /// Whether the records are in a spill file.
    pub(crate) fn spilled(&self) -> bool {
        matches!(self.state, Spool::Writing(_) | Spool::ReadFile { .. })
    }

    /// Appends `rec`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a record of 4 GiB or more or once
    /// reading has started; [`Error::Io`] if the file cannot be created or
    /// written (ENOSPC included, which removes the file); the budget's
    /// errors.
    pub(crate) fn push<B: Budget>(
        &mut self,
        rec: &[u8],
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        if u32::try_from(rec.len()).is_err() {
            return Err(Error::InvalidArgument("a spool record of 4 GiB or more").into());
        }
        let need = RECORD_HEAD + rec.len();
        if let Spool::Memory(buf) = &mut self.state {
            if buf.len() + need <= buf.capacity() {
                put_record(buf, rec, &[]);
                self.count(need);
                return Ok(());
            }
            // The buffer doubles. A buffer of the write size stays granted
            // beside it, so that the switch to a file needs no more memory.
            // While it moves, the old buffer and the new one are both held
            // (rmp #95: the allocation counter measures the copy).
            let target = (buf.len() + need).max(2 * buf.capacity()).max(BLOCK);
            let more =
                ((target + buf.capacity() + WRITE_BUFFER) as u64).saturating_sub(self.granted);
            if more == 0 || b.try_grow(more)? {
                self.granted += more;
                buf.reserve_exact(target - buf.len());
                put_record(buf, rec, &[]);
                self.count(need);
                return Ok(());
            }
            self.spill_to_file(b)?;
        }
        match &mut self.state {
            Spool::Writing(w) => {
                w.write(&record_head(rec, &[]))?;
                w.write(rec)?;
                self.count(need);
                Ok(())
            }
            _ => Err(Error::InvalidArgument("a spool record pushed after reading began").into()),
        }
    }

    fn count(&mut self, need: usize) {
        self.records += 1;
        self.longest = self.longest.max(need);
    }

    /// Writes the records in memory to a new file, which takes every later
    /// record.
    fn spill_to_file<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        let Spool::Memory(buf) = &self.state else {
            return Err(Error::InvalidArgument("a spool switched to a file twice").into());
        };
        // Before the state changes: a user whose memory is refused may make
        // room and push again.
        let need = (buf.capacity() + WRITE_BUFFER) as u64;
        if self.granted < need {
            b.must_grow(need - self.granted)?;
            self.granted = need;
        }
        let Spool::Memory(buf) = std::mem::replace(&mut self.state, Spool::Failed) else {
            return Err(Error::InvalidArgument("a spool switched to a file twice").into());
        };
        let mut w = SpillWriter::new(self.dir.create()?, Vec::with_capacity(WRITE_BUFFER))?;
        w.write(&buf)?;
        drop(buf);
        self.state = Spool::Writing(w);
        Ok(())
    }

    /// The next record in push order, or `None` after the last. The first
    /// call ends the pushes.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a block that fails its CRC-32C;
    /// any other I/O error; the budget's errors, for the buffer of a record
    /// longer than the write buffer.
    pub(crate) fn next<B: Budget>(
        &mut self,
        b: &mut B,
    ) -> std::result::Result<Option<&[u8]>, B::Error> {
        self.start(b)?;
        match &mut self.state {
            Spool::ReadMemory { buf, at } => {
                if *at == buf.len() {
                    return Ok(None);
                }
                let (k, _, n) = record(buf, *at);
                *at += n;
                Ok(Some(k))
            }
            Spool::ReadFile { reader, started } => {
                if *started {
                    reader.advance();
                }
                if !reader.fill()? {
                    *started = false;
                    return Ok(None);
                }
                *started = true;
                Ok(Some(reader.current().0))
            }
            _ => Err(Error::InvalidArgument("a spool read after a failure").into()),
        }
    }

    /// Ends the pushes: [`RowSpool::next`] asks for no memory afterwards.
    ///
    /// # Errors
    ///
    /// An I/O error of the last writes; the budget's errors, for the buffer
    /// of a record longer than the write buffer. After a refusal of the
    /// budget the spool is as it was.
    pub(crate) fn start<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        let need = (self.longest + BLOCK).max(WRITE_BUFFER);
        if matches!(self.state, Spool::Writing(_)) && need as u64 > self.granted {
            grow(b, need as u64 - self.granted)?;
            self.granted = need as u64;
        }
        match std::mem::replace(&mut self.state, Spool::Failed) {
            Spool::Memory(buf) => self.state = Spool::ReadMemory { buf, at: 0 },
            Spool::Writing(w) => {
                let (file, mut buf) = w.finish()?;
                if need > buf.capacity() {
                    drop(buf);
                    buf = Vec::with_capacity(need);
                }
                self.state = Spool::ReadFile {
                    reader: RecordReader::new(file, buf),
                    started: false,
                };
            }
            other => self.state = other,
        }
        Ok(())
    }

    /// Writes the records in memory to the spool's file, whether they are
    /// being pushed or read, and returns the bytes of the grant that the
    /// spool no longer uses: for a user that needs the memory elsewhere. The
    /// next record stays the same.
    ///
    /// # Errors
    ///
    /// As [`RowSpool::push`] and [`RowSpool::next`].
    pub(crate) fn write_out<B: Budget>(&mut self, b: &mut B) -> std::result::Result<u64, B::Error> {
        match std::mem::replace(&mut self.state, Spool::Failed) {
            Spool::Memory(buf) if !buf.is_empty() => {
                self.state = Spool::Memory(buf);
                self.spill_to_file(b)?;
            }
            Spool::ReadMemory { buf, at } if at < buf.len() => {
                self.state = Spool::Memory(buf);
                self.spill_to_file(b)?;
                self.start(b)?;
                let mut read = at;
                while let Spool::ReadFile { reader, .. } = &mut self.state
                    && read > 0
                    && reader.fill()?
                {
                    read -= record_len(&reader.buf[reader.at..]);
                    reader.advance();
                }
            }
            other => {
                self.state = other;
                return Ok(0);
            }
        }
        let keep = ((self.longest + BLOCK).max(WRITE_BUFFER) as u64).min(self.granted);
        let freed = self.granted - keep;
        self.granted = keep;
        Ok(freed)
    }

    /// Reads the records again from the first one.
    pub(crate) fn rewind(&mut self) {
        match std::mem::replace(&mut self.state, Spool::Failed) {
            Spool::ReadMemory { buf, .. } => self.state = Spool::ReadMemory { buf, at: 0 },
            Spool::ReadFile { reader, .. } => {
                self.state = Spool::ReadFile {
                    reader: reader.restart(),
                    started: false,
                };
            }
            other => self.state = other,
        }
    }

    /// The path of the spool's file, if it has one (tests).
    #[cfg(test)]
    pub(crate) fn file_path(&self) -> Option<PathBuf> {
        match &self.state {
            Spool::Writing(w) => Some(w.file.path().to_path_buf()),
            Spool::ReadFile { reader, .. } => Some(reader.file().path().to_path_buf()),
            _ => None,
        }
    }
}

/// Runs a [`SpillMap`] keeps before it compacts them into one (design D2
/// of M-S8D: more than 8 runs are compacted).
pub(crate) const MAX_RUNS: usize = 8;

/// Bytes a [`SpillMap`] charges for an entry besides its key and value
/// bytes: the two `Vec` headers (48 bytes) and the B-tree node space
/// around them. A test measures the heap and inline bytes per entry and
/// checks that this covers them (`spill/tests.rs`).
pub(crate) const MAP_ENTRY: u64 = 96;

/// Memory a [`SpillMap`] keeps free to freeze its entries: a run writer,
/// the new run's reader and the smallest filter (its entries pay the rest,
/// [`FILTER_KEY`]).
const FREEZE: u64 = (RUN_WRITER_MEMORY + RUN_READER_MEMORY) as u64 + 8;

/// The divisor of a [`SpillMap`]'s grant that bounds the filters and block
/// indexes of its runs together: a run whose filter and index would pass
/// it keeps neither, so they never take the room of the in-memory entries
/// (rmp #131).
const ACCEL_SHARE: u64 = 4;

/// The charge of a new [`SpillMap`] entry of key `key` and value `value`.
fn entry_cost(key: &[u8], value: &[u8]) -> u64 {
    (key.len() + value.len()) as u64 + MAP_ENTRY + FILTER_KEY
}

/// An ordered byte map, the newest value of a key winning (design Q4 of
/// M-S8Q, rmp #86): entries stay in a `BTreeMap` while the budget grants
/// them; at a refusal the map is frozen as a run ([`RunWriter`]) and
/// emptied. A lookup reads the map, then the runs from the newest to the
/// oldest, skipping a run whose filter excludes the key and reading one
/// block of the others (rmp #131). When more than [`MAX_RUNS`] runs exist
/// they are merged into one,
/// the newest value of each key kept. Keys are at most [`RUN_KEY`] bytes, the
/// run format's limit. Its files are removed when it is
/// dropped.
pub(crate) struct SpillMap {
    dir: SpillDir,
    /// Bytes the budget granted: the entries, the run readers and the free
    /// space of a freeze never hold more.
    granted: u64,
    mem: std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    /// The charge of the entries in `mem`.
    mem_bytes: u64,
    /// The runs, oldest first.
    runs: Vec<RunReader>,
    /// The longest value inserted.
    longest: usize,
    /// Runs frozen, compactions excluded (tests).
    #[cfg(test)]
    written: usize,
}

impl SpillMap {
    /// An empty map whose runs, if it needs them, are created in `dir`.
    pub(crate) fn new(dir: SpillDir) -> SpillMap {
        SpillMap {
            dir,
            granted: 0,
            mem: std::collections::BTreeMap::new(),
            mem_bytes: 0,
            runs: Vec::new(),
            longest: 0,
            #[cfg(test)]
            written: 0,
        }
    }

    /// Runs written and not yet compacted.
    pub(crate) fn runs(&self) -> usize {
        self.runs.len()
    }

    /// The longest value inserted, in bytes.
    pub(crate) fn longest(&self) -> usize {
        self.longest
    }

    /// Bytes the map holds: its entries and its run readers, with their
    /// filters and block indexes.
    fn used(&self) -> u64 {
        self.mem_bytes + (self.runs.len() * RUN_READER_MEMORY) as u64 + self.accel()
    }

    /// Bytes of the runs' filters and block indexes.
    fn accel(&self) -> u64 {
        self.runs.iter().map(RunReader::accel_bytes).sum()
    }

    /// Bytes missing to hold `cost` more and still freeze.
    fn deficit(&self, cost: u64) -> u64 {
        (self.used() + cost + FREEZE).saturating_sub(self.granted)
    }

    /// Sets `key` to `value`, replacing an earlier value.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key longer than [`RUN_KEY`] bytes or a
    /// value of 4 GiB or more; [`Error::Io`] if a run cannot be written or
    /// read (ENOSPC included); the budget's errors.
    pub(crate) fn insert<B: Budget>(
        &mut self,
        key: &[u8],
        value: &[u8],
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        if key.len() > RUN_KEY || u32::try_from(value.len()).is_err() {
            return Err(Error::InvalidArgument("a spill map entry too long").into());
        }
        let cost = match self.mem.get(key) {
            Some(old) => (value.len() as u64).saturating_sub(old.len() as u64),
            None => entry_cost(key, value),
        };
        let short = self.deficit(cost);
        if short > 0 {
            if b.try_grow(short)? {
                self.granted += short;
            } else {
                if !self.mem.is_empty() {
                    self.freeze(b)?;
                }
                // The map is empty now: the entry is new.
                let short = self.deficit(entry_cost(key, value));
                if short > 0 {
                    grow(b, short)?;
                    self.granted += short;
                }
            }
        }
        self.longest = self.longest.max(value.len());
        match self.mem.get_mut(key) {
            Some(old) => {
                self.mem_bytes = self.mem_bytes + value.len() as u64 - old.len() as u64;
                *old = value.to_vec();
            }
            None => {
                self.mem_bytes += entry_cost(key, value);
                self.mem.insert(key.to_vec(), value.to_vec());
            }
        }
        Ok(())
    }

    /// Writes the entries as the newest run and empties the map; compacts
    /// the runs when more than [`MAX_RUNS`] exist.
    fn freeze<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        // The free space of a freeze is part of the grant (`deficit`); the
        // filter is paid by the entries' `FILTER_KEY` bytes.
        let mut w = RunWriter::uncharged(&mut self.dir, Some(self.mem.len() as u64))?;
        for (k, v) in &self.mem {
            w.add(k, v)?;
            b.tick()?;
        }
        let (file, filter) = w.finish_run()?;
        let run = RunReader::uncharged(file)?;
        self.mem.clear();
        self.mem_bytes = 0;
        self.attach(run, filter, b)?;
        #[cfg(test)]
        {
            self.written += 1;
        }
        if self.runs.len() > MAX_RUNS {
            self.compact(b)?;
        }
        Ok(())
    }

    /// Freezes the in-memory entries, if any, and returns the bytes of the
    /// grant the map no longer uses; its runs' readers stay granted. For a
    /// user that stops inserting: a write set at its large commit (rmp
    /// #87), whose workspace then finds the memory the entries held.
    ///
    /// # Errors
    ///
    /// As [`SpillMap::insert`].
    pub(crate) fn release<B: Budget>(&mut self, b: &mut B) -> std::result::Result<u64, B::Error> {
        self.release_to(b, 0)
    }

    /// [`SpillMap::release`] for a user that goes on inserting: the grant
    /// keeps what the map needs to take one more entry and to compact its
    /// runs, so that memory given to others cannot leave it without that.
    ///
    /// # Errors
    ///
    /// As [`SpillMap::insert`].
    pub(crate) fn release_spare<B: Budget>(
        &mut self,
        b: &mut B,
    ) -> std::result::Result<u64, B::Error> {
        let runs = (MAX_RUNS + 1) * (2 * RUN_READER_MEMORY + RUN_KEY + self.longest);
        let entry = (RUN_KEY + self.longest) as u64 + MAP_ENTRY + FILTER_KEY;
        let keep = runs as u64 + entry + FREEZE;
        // Another run would give nothing back.
        if self.spilled() && self.granted <= self.accel() + keep {
            return Ok(0);
        }
        self.release_to(b, keep)
    }

    /// Freezes the in-memory entries, and gives back the grant past what
    /// the map holds then and past `keep` bytes.
    fn release_to<B: Budget>(
        &mut self,
        b: &mut B,
        keep: u64,
    ) -> std::result::Result<u64, B::Error> {
        if !self.mem.is_empty() {
            self.freeze(b)?;
        }
        let keep = self.used().max(self.accel() + keep).min(self.granted);
        let freed = self.granted - keep;
        self.granted = keep;
        Ok(freed)
    }

    /// Adds `run` as the newest run, with `filter` and its block index
    /// when they fit: within [`ACCEL_SHARE`] of the grant, and within the
    /// grant less the free space of a freeze, which the budget may extend.
    fn attach<B: Budget>(
        &mut self,
        run: RunReader,
        filter: Option<Bloom>,
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        let want = filter.as_ref().map_or(0, Bloom::bytes) + run.index_bytes();
        self.runs.push(run);
        let mut fits = filter.is_some() && self.accel() + want <= self.granted / ACCEL_SHARE;
        if fits {
            let short = (self.used() + want + FREEZE).saturating_sub(self.granted);
            if short > 0 {
                fits = b.try_grow(short)?;
                if fits {
                    self.granted += short;
                }
            }
        }
        if fits {
            let run = self.runs.last_mut().expect("just pushed");
            run.set_filter(filter);
            run.load_index()?;
        }
        Ok(())
    }

    /// Merges every run into one, keeping the newest value of each key.
    fn compact<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        let n = self.runs.len();
        // The new run's filter, sized for every key of the runs, if it can
        // keep one.
        let keys: u64 = self.runs.iter().map(RunReader::len).sum();
        let filter = Bloom::bytes_for(keys);
        let filter_keys = (filter <= self.granted / ACCEL_SHARE).then_some(keys);
        // Each run's reader, filter, index and cursor, the record each
        // cursor holds, a writer, the new filter and the new run's reader.
        let need = self.used()
            + (n * (RUN_READER_MEMORY + RUN_KEY + self.longest)) as u64
            + FREEZE
            + filter_keys.map_or(0, |_| filter);
        if need > self.granted {
            grow(b, need - self.granted)?;
            self.granted = need;
        }
        let old = std::mem::take(&mut self.runs);
        let mut cursors = old
            .iter()
            .map(|r| r.range_uncharged(&[]))
            .collect::<Result<Vec<_>>>()?;
        let mut heads: Vec<Option<(Vec<u8>, Vec<u8>)>> = Vec::with_capacity(n);
        for c in &mut cursors {
            let (mut k, mut v) = (Vec::new(), Vec::new());
            heads.push(c.next_into(&mut k, &mut v)?.then_some((k, v)));
        }
        let mut w = RunWriter::uncharged(&mut self.dir, filter_keys)?;
        let mut key = Vec::with_capacity(RUN_KEY);
        loop {
            // The smallest key; among equal keys, the newest run's value.
            let mut pick: Option<usize> = None;
            for (i, h) in heads.iter().enumerate() {
                let Some((k, _)) = h else { continue };
                let newer_or_smaller = match pick.and_then(|p| heads[p].as_ref()) {
                    Some((pk, _)) => k <= pk,
                    None => true,
                };
                if newer_or_smaller {
                    pick = Some(i);
                }
            }
            let Some((k, v)) = pick.and_then(|p| heads[p].as_ref()) else {
                break;
            };
            w.add(k, v)?;
            key.clear();
            key.extend_from_slice(k);
            for (c, h) in cursors.iter_mut().zip(heads.iter_mut()) {
                if h.as_ref().is_some_and(|(k, _)| *k == key) {
                    let (mut k, mut v) = h.take().unwrap_or_default();
                    *h = c.next_into(&mut k, &mut v)?.then_some((k, v));
                }
            }
            b.tick()?;
        }
        let (file, filter) = w.finish_run()?;
        let run = RunReader::uncharged(file)?;
        drop(cursors);
        drop(old);
        self.attach(run, filter, b)
    }

    /// Puts the newest value of `key` in `value` and returns `true`, or
    /// returns `false` if the map does not hold `key`.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a block that fails its CRC-32C;
    /// any other I/O error.
    pub(crate) fn get(&mut self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        self.lookup(key, value)
    }

    /// Whether the map has frozen a run.
    pub(crate) fn spilled(&self) -> bool {
        !self.runs.is_empty()
    }

    /// The entries still in memory, in key order: every entry when the map
    /// has not spilled ([`SpillMap::spilled`]).
    pub(crate) fn mem(&self) -> &std::collections::BTreeMap<Vec<u8>, Vec<u8>> {
        &self.mem
    }

    /// Removes `key` from the in-memory entries; returns whether it was
    /// there. A map that has spilled keeps older values in its runs: its
    /// user writes a marker value instead (`tx::writeset`).
    pub(crate) fn remove_mem(&mut self, key: &[u8]) -> bool {
        match self.mem.remove(key) {
            Some(v) => {
                self.mem_bytes -= entry_cost(key, &v);
                true
            }
            None => false,
        }
    }

    /// [`SpillMap::get`] through `&self`: lookups while a [`MapCursor`]
    /// borrows the map. The key is hashed once for every run's filter.
    ///
    /// # Errors
    ///
    /// As [`SpillMap::get`].
    pub(crate) fn lookup(&self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        if let Some(v) = self.mem.get(key) {
            value.clear();
            value.extend_from_slice(v);
            return Ok(true);
        }
        if self.runs.is_empty() {
            return Ok(false);
        }
        let h = Bloom::hash(key);
        for r in self.runs.iter().rev() {
            if r.lookup_hashed(key, h, value)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The smallest key at or above `key` (above it, unless `inclusive`),
    /// with its newest value, into `k` and `v`; `false` if there is none.
    ///
    /// # Errors
    ///
    /// As [`SpillMap::get`].
    pub(crate) fn seek(
        &self,
        key: &[u8],
        inclusive: bool,
        k: &mut Vec<u8>,
        v: &mut Vec<u8>,
    ) -> Result<bool> {
        use std::ops::Bound;
        let lower = if inclusive {
            Bound::Included(key)
        } else {
            Bound::Excluded(key)
        };
        let mut found = false;
        if let Some((mk, mv)) = self.mem.range::<[u8], _>((lower, Bound::Unbounded)).next() {
            k.clear();
            k.extend_from_slice(mk);
            v.clear();
            v.extend_from_slice(mv);
            found = true;
        }
        // Newest run first: an older run wins only with a smaller key.
        let (mut rk, mut rv) = (Vec::new(), Vec::new());
        for r in self.runs.iter().rev() {
            if r.seek(key, inclusive, &mut rk, &mut rv)? && (!found || rk < *k) {
                std::mem::swap(k, &mut rk);
                std::mem::swap(v, &mut rv);
                found = true;
            }
        }
        Ok(found)
    }

    /// A cursor over the entries whose key is at least `lower`, in key
    /// order, the newest value of each key, its run cursors' memory
    /// reserved from `pool` (TS-08).
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; as [`SpillMap::get`].
    pub(crate) fn cursor(&self, lower: &[u8], pool: &Pool) -> Result<MapCursor<'_>> {
        let bytes = self.cursor_bytes();
        let memory = if bytes > 0 {
            Some(pool.reserve(bytes)?)
        } else {
            None
        };
        self.cursor_with(lower, memory)
    }

    /// Bytes a [`MapCursor`] reserves: per run, a reader's block and a key
    /// and value of the longest lengths.
    pub(crate) fn cursor_bytes(&self) -> u64 {
        (self.runs.len() * (RUN_READER_MEMORY + RUN_KEY + self.longest)) as u64
    }

    /// [`SpillMap::cursor`] whose memory, [`SpillMap::cursor_bytes`], the
    /// caller has reserved: a large commit reserves it before its commit
    /// point, so that its apply needs no reservation after it (rmp #130).
    ///
    /// # Errors
    ///
    /// As [`SpillMap::get`].
    pub(crate) fn cursor_uncharged(&self, lower: &[u8]) -> Result<MapCursor<'_>> {
        self.cursor_with(lower, None)
    }

    fn cursor_with(&self, lower: &[u8], memory: Option<Reservation>) -> Result<MapCursor<'_>> {
        let n = self.runs.len();
        let mut runs = Vec::with_capacity(n);
        // Newest first, so that the first of equal keys is the newest.
        for r in self.runs.iter().rev() {
            let mut c = r.range_uncharged(lower)?;
            let (mut k, mut v) = (Vec::new(), Vec::new());
            let head = c.next_into(&mut k, &mut v)?;
            runs.push((c, head.then_some((k, v))));
        }
        Ok(MapCursor {
            mem: self
                .mem
                .range::<[u8], _>((std::ops::Bound::Included(lower), std::ops::Bound::Unbounded))
                .peekable(),
            runs,
            key: Vec::new(),
            value: Vec::new(),
            _memory: memory,
        })
    }

    /// The paths of the map's run files (tests).
    #[cfg(test)]
    pub(crate) fn file_paths(&self) -> Vec<PathBuf> {
        self.runs
            .iter()
            .map(|r| r.file.path().to_path_buf())
            .collect()
    }
}

/// A run's cursor and the record it holds.
type RunHead<'m> = (RunCursor<'m>, Option<(Vec<u8>, Vec<u8>)>);

/// A cursor of [`SpillMap::cursor`]: a k-way merge of the in-memory
/// entries and of one cursor per run, the in-memory value winning, then
/// the newest run's.
pub(crate) struct MapCursor<'m> {
    mem: std::iter::Peekable<std::collections::btree_map::Range<'m, Vec<u8>, Vec<u8>>>,
    /// Each run's cursor and the record it holds, newest run first.
    runs: Vec<RunHead<'m>>,
    key: Vec<u8>,
    value: Vec<u8>,
    _memory: Option<Reservation>,
}

impl MapCursor<'_> {
    /// The next entry, or `None` after the last.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        // The smallest key: the in-memory head first, then runs newest
        // first, so the first holder of the smallest key is the newest.
        let mut best: Option<&[u8]> = self.mem.peek().map(|(k, _)| k.as_slice());
        let mut from_run = None;
        for (i, (_, head)) in self.runs.iter().enumerate() {
            if let Some((k, _)) = head
                && best.is_none_or(|b| k.as_slice() < b)
            {
                best = Some(k);
                from_run = Some(i);
            }
        }
        let Some(best) = best else {
            return Ok(None);
        };
        let best = best.to_vec();
        match from_run {
            None => {
                let (k, v) = self.mem.next().expect("peeked");
                self.key.clone_from(k);
                self.value.clone_from(v);
            }
            Some(i) => {
                let (c, head) = &mut self.runs[i];
                let (k, v) = head.take().expect("a head");
                self.key = k;
                self.value = v;
                // The run moves to its next record.
                let (mut k, mut v) = (Vec::new(), Vec::new());
                *head = c.next_into(&mut k, &mut v)?.then_some((k, v));
            }
        }
        // Older copies of the key go.
        for (c, head) in &mut self.runs {
            if head.as_ref().is_some_and(|(k, _)| *k == best) {
                let (mut k, mut v) = head.take().unwrap_or_default();
                *head = c.next_into(&mut k, &mut v)?.then_some((k, v));
            }
        }
        Ok(Some((&self.key, &self.value)))
    }

    /// The entry the last [`MapCursor::next`] returned.
    pub(crate) fn current(&self) -> (&[u8], &[u8]) {
        (&self.key, &self.value)
    }
}

/// Test hooks of spill files.
#[cfg(test)]
pub(crate) mod spy {
    use std::cell::Cell;

    thread_local! {
        /// Blocks read from spill files by this thread
        /// ([`super::SpillFile::read_blocks`]).
        pub(crate) static BLOCKS_READ: Cell<u64> = const { Cell::new(0) };
    }
}

pub(crate) mod array;
pub(crate) mod temp;
#[cfg(test)]
pub(crate) mod tests;
