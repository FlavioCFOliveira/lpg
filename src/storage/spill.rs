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
//!   is then added to the metric [`SPILL_BYTES`].
//! - **[`SpillWriter`]** appends through a buffer the caller sizes and
//!   accounts: [`WRITE_BUFFER`] for a run, the sort buffer's share for the
//!   sorter ([`super::sort`]).
//! - **Records.** A key length and a value length (`u32` each,
//!   little-endian), the key and the value ([`put_record`]): the format of
//!   sorter runs, runs and row spools.
//! - **Runs** ([`RunWriter`], [`RunReader`]). Records sorted by key, keys of
//!   at most [`RUN_KEY`] bytes (a 1 024-byte key and its tree), then one 8-byte offset per record, then a footer:
//!   record count, offset-array position, first and last key, then the
//!   footer length and its CRC-32C. A point lookup is a binary search over
//!   the offset array; a range cursor starts at a lower bound. Both read
//!   through a cache of one block. The footer at the end of the file
//!   follows LevelDB's table layout (R-LEVELDB `doc/table_format.md:14, 46`).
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
use crate::sync::atomic::Ordering;

use super::btree::MAX_KEY;
use super::engine::{Core, Engine};
use super::error::{Error, Result};
use super::memory::Reservation;
use super::pool::Pool;
use super::{Storage, StorageFile};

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
    /// `<kind>-<n>` with `n` from the database's per-open counter, in
    /// `tmp/`, which open emptied: a collision is a bug. The handle keeps
    /// the core, so that a statement's operator can own its files (TS-20
    /// Memory, Ownership).
    Shared { core: Arc<Core>, kind: &'static str },
    /// `<prefix>-<n>` in a directory of the caller (tests and the
    /// laboratory), which no open empties: a file of the same name is a
    /// leftover of a crashed run and is replaced.
    Own { prefix: String, next: u64 },
}

/// Where one user creates its spill files, and how they are named.
pub(crate) struct SpillDir {
    storage: Arc<dyn Storage>,
    dir: PathBuf,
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
        SpillDir {
            storage,
            dir: dir.to_path_buf(),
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
    /// ENOSPC, or any other error of the storage.
    pub(crate) fn create(&mut self) -> Result<SpillFile> {
        self.create_suffixed("")
    }

    /// Creates the next spill file, its name followed by `-<suffix>` when
    /// `suffix` is not empty (`proj-<n>-<array>`, TS-05 Names).
    ///
    /// # Errors
    ///
    /// As [`SpillDir::create`].
    pub(crate) fn create_suffixed(&mut self, suffix: &str) -> Result<SpillFile> {
        let (name, replace) = match &mut self.names {
            // Relaxed: the counter only has to hand out each value once,
            // which every atomic read-modify-write guarantees.
            Names::Shared { core, kind } => (
                format!(
                    "{kind}-{}",
                    core.spill_names.fetch_add(1, Ordering::Relaxed)
                ),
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
        let path = self.dir.join(name);
        let file = match self.storage.create(&path) {
            Err(e) if replace && e.kind() == io::ErrorKind::AlreadyExists => {
                self.storage.remove(&path)?;
                self.storage.create(&path)?
            }
            r => r?,
        };
        Ok(SpillFile {
            storage: self.storage.clone(),
            path,
            file: Some(file),
            len: 0,
            sink: self.sink.clone(),
        })
    }
}

impl Engine {
    /// The spill files of kind `kind` (TS-05 Names: `ws`, `sort`, `op`,
    /// `proj`) in this database's `tmp/`.
    pub(crate) fn spill_dir(&self, kind: &'static str) -> SpillDir {
        let core = self.core_arc();
        SpillDir {
            storage: core.storage.clone(),
            dir: core.location.join(TMP),
            sink: core.sink.clone(),
            names: Names::Shared { core, kind },
        }
    }
}

/// One spill file: its blocks and its removal.
pub(crate) struct SpillFile {
    storage: Arc<dyn Storage>,
    path: PathBuf,
    /// `None` once removed.
    file: Option<Box<dyn StorageFile>>,
    /// Bytes on disk.
    len: u64,
    sink: Arc<dyn MetricsSink>,
}

impl SpillFile {
    /// The file's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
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

    fn handle(&self) -> Result<&dyn StorageFile> {
        self.file
            .as_deref()
            .ok_or_else(|| damaged("the spill file was removed after an error"))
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
        let start = out.len();
        out.resize(start + phys, 0);
        let checked = self
            .handle()
            .and_then(|f| Ok(f.read_at(&mut out[start..], at)?))
            .and_then(|got| {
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
        if let Some(f) = self.file.take() {
            drop(f);
            // Nothing to report from a failed removal: a file left in
            // `tmp/` holds no database state, and the next open removes
            // it.
            let _ = self.storage.remove(&self.path);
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
        let at = self.file.len;
        if let Err(e) = self
            .file
            .handle()
            .and_then(|f| Ok(f.write_at(&self.buf, at)?))
        {
            self.file.discard();
            return Err(e);
        }
        self.file.len += self.buf.len() as u64;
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

/// Memory a [`RunWriter`] reserves: its write buffer, the one-block buffer
/// of its offsets, and the first and last keys.
pub(crate) const RUN_WRITER_MEMORY: usize = WRITE_BUFFER + BLOCK + 2 * RUN_KEY;
/// Memory a [`RunReader`] or a [`RunCursor`] reserves: one block, a key and
/// the footer.
pub(crate) const RUN_READER_MEMORY: usize = BLOCK + 3 * RUN_KEY + 64;
/// Longest footer: count, offset-array position, two key lengths and two
/// keys.
const MAX_FOOTER: usize = 8 + 8 + 2 + RUN_KEY + 2 + RUN_KEY;

/// Writes a run: records in strictly increasing key order.
///
/// The offsets go to a second spill file while the records are written,
/// and are copied after them by [`RunWriter::finish`], so the writer's
/// memory does not grow with the record count.
pub(crate) struct RunWriter {
    data: SpillWriter,
    offsets: SpillWriter,
    count: u64,
    first: Vec<u8>,
    last: Vec<u8>,
    /// `None` when the caller accounts for the writer's memory
    /// ([`RunWriter::uncharged`]).
    _memory: Option<Reservation>,
}

impl RunWriter {
    /// Starts a run in `dir`, reserving its buffers from `pool`'s
    /// accountant (TS-08).
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the reservation does not fit the cap;
    /// [`Error::Io`] if a file cannot be created.
    pub(crate) fn new(dir: &mut SpillDir, pool: &Pool) -> Result<RunWriter> {
        let memory = pool.reserve(RUN_WRITER_MEMORY as u64)?;
        RunWriter::start(dir, Some(memory))
    }

    /// Starts a run in `dir` whose memory, [`RUN_WRITER_MEMORY`] bytes, the
    /// caller has reserved from its workspace (a [`SpillMap`]).
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file cannot be created.
    pub(crate) fn uncharged(dir: &mut SpillDir) -> Result<RunWriter> {
        RunWriter::start(dir, None)
    }

    fn start(dir: &mut SpillDir, memory: Option<Reservation>) -> Result<RunWriter> {
        let data = SpillWriter::new(dir.create()?, Vec::with_capacity(WRITE_BUFFER))?;
        let offsets = SpillWriter::new(dir.create()?, Vec::with_capacity(BLOCK))?;
        Ok(RunWriter {
            data,
            offsets,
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
        self.offsets.write(&self.data.payload_len().to_le_bytes())?;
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

    /// Writes the offset array and the footer, and returns the run's file.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a file cannot be written or read back.
    pub(crate) fn finish(mut self) -> Result<SpillFile> {
        let offsets_at = self.data.payload_len();
        let (offsets, mut buf) = self.offsets.finish()?;
        for b in 0..offsets.blocks() {
            buf.clear();
            offsets.read_blocks(b, 1, &mut buf)?;
            self.data.write(&buf)?;
        }
        drop(offsets);
        let mut footer = Vec::with_capacity(MAX_FOOTER + 8);
        footer.extend_from_slice(&self.count.to_le_bytes());
        footer.extend_from_slice(&offsets_at.to_le_bytes());
        for k in [&self.first, &self.last] {
            footer.extend_from_slice(&(k.len() as u16).to_le_bytes());
            footer.extend_from_slice(k);
        }
        footer.extend_from_slice(&(footer.len() as u32).to_le_bytes());
        let crc = crc32c::crc32c(&footer);
        footer.extend_from_slice(&crc.to_le_bytes());
        self.data.write(&footer)?;
        let (file, _) = self.data.finish()?;
        Ok(file)
    }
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
}

/// The parts of a run that its lookups read.
struct RunIndex {
    count: u64,
    offsets_at: u64,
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

/// Reads a run written by [`RunWriter`].
pub(crate) struct RunReader {
    file: SpillFile,
    index: RunIndex,
    first: Vec<u8>,
    last: Vec<u8>,
    cache: Block,
    scratch: Vec<u8>,
    /// `None` when the caller accounts for the reader's memory.
    _memory: Option<Reservation>,
}

impl RunReader {
    /// Opens the run in `file`, reading and checking its footer, and
    /// reserves its block cache from `pool`'s accountant.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; an `InvalidData` [`Error::Io`] if the file
    /// is not a whole run; any other I/O error.
    pub(crate) fn open(file: SpillFile, pool: &Pool) -> Result<RunReader> {
        let memory = pool.reserve(RUN_READER_MEMORY as u64)?;
        RunReader::read(file, Some(memory))
    }

    /// Opens the run in `file`, whose memory, [`RUN_READER_MEMORY`] bytes,
    /// the caller has reserved from its workspace (a [`SpillMap`]).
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
        if !(20..=MAX_FOOTER).contains(&flen) || flen as u64 + 8 > len {
            return Err(damaged("a run footer of a wrong length"));
        }
        let mut footer = Vec::with_capacity(MAX_FOOTER + 4);
        cache.read_vec(&file, len - 8 - flen as u64, flen, &mut footer)?;
        footer.extend_from_slice(&trailer[..4]);
        if crc32c::crc32c(&footer) != crc {
            return Err(damaged("a run footer fails its CRC-32C"));
        }
        let count = u64::from_le_bytes(footer[..8].try_into().expect("8 bytes"));
        let offsets_at = u64::from_le_bytes(footer[8..16].try_into().expect("8 bytes"));
        let mut at = 16;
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
        let whole = count
            .checked_mul(8)
            .and_then(|o| o.checked_add(offsets_at))
            .and_then(|e| e.checked_add(flen as u64 + 8));
        if at != flen || whole != Some(len) {
            return Err(damaged("a malformed run footer"));
        }
        Ok(RunReader {
            file,
            index: RunIndex { count, offsets_at },
            first,
            last,
            cache,
            scratch: Vec::with_capacity(RUN_KEY),
            _memory: memory,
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

    /// Point lookup: puts the value of `key` in `value` and returns `true`,
    /// or returns `false` if the run does not hold `key`.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] if a block fails its CRC-32C or the
    /// run is malformed; any other I/O error.
    pub(crate) fn get(&mut self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        let RunReader {
            file,
            index,
            first,
            last,
            cache,
            scratch,
            ..
        } = self;
        if index.count == 0 || key < first.as_slice() || key > last.as_slice() {
            return Ok(false);
        }
        let i = index.lower_bound(cache, file, key, scratch)?;
        if i == index.count {
            return Ok(false);
        }
        let pos = index.offset(cache, file, i)?;
        let (k, v) = cache.head(file, pos)?;
        cache.read_vec(file, pos + RECORD_HEAD as u64, k, scratch)?;
        if scratch.as_slice() != key {
            return Ok(false);
        }
        cache.read_vec(file, pos + (RECORD_HEAD + k) as u64, v, value)?;
        Ok(true)
    }

    /// [`RunReader::get`] through `&self`, with a block cache of this call.
    ///
    /// # Errors
    ///
    /// As [`RunReader::get`].
    pub(crate) fn lookup(&self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        let mut k = Vec::new();
        Ok(self.seek(key, true, &mut k, value)? && k == key)
    }

    /// The first record whose key is at least `key` (above it, unless
    /// `inclusive`) into `k` and `v`; `false` if there is none. Reads
    /// through a block cache of this call.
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
        let mut cache = Block::new();
        let mut i = if key <= self.first.as_slice() {
            0
        } else {
            self.index.lower_bound(&mut cache, &self.file, key, k)?
        };
        loop {
            if i == self.index.count {
                return Ok(false);
            }
            let pos = self.index.offset(&mut cache, &self.file, i)?;
            let (kl, vl) = cache.head(&self.file, pos)?;
            cache.read_vec(&self.file, pos + RECORD_HEAD as u64, kl, k)?;
            if !inclusive && k.as_slice() == key {
                i += 1;
                continue;
            }
            cache.read_vec(&self.file, pos + (RECORD_HEAD + kl) as u64, vl, v)?;
            return Ok(true);
        }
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
        let next = self
            .index
            .lower_bound(&mut cache, &self.file, lower, &mut scratch)?;
        let pos = if next < self.index.count {
            self.index.offset(&mut cache, &self.file, next)?
        } else {
            self.index.offsets_at
        };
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
    /// Payload position of the next record.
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
        })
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
        let Spool::Memory(buf) = std::mem::replace(&mut self.state, Spool::Failed) else {
            return Err(Error::InvalidArgument("a spool switched to a file twice").into());
        };
        let need = (buf.capacity() + WRITE_BUFFER) as u64;
        if self.granted < need {
            b.must_grow(need - self.granted)?;
            self.granted = need;
        }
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
        match std::mem::replace(&mut self.state, Spool::Failed) {
            Spool::Memory(buf) => self.state = Spool::ReadMemory { buf, at: 0 },
            Spool::Writing(w) => {
                let (file, mut buf) = w.finish()?;
                let need = (self.longest + BLOCK).max(WRITE_BUFFER);
                if need > buf.capacity() {
                    drop(buf);
                    if need as u64 > self.granted {
                        grow(b, need as u64 - self.granted)?;
                        self.granted = need as u64;
                    }
                    buf = Vec::with_capacity(need);
                }
                self.state = Spool::ReadFile {
                    reader: RecordReader::new(file, buf),
                    started: false,
                };
            }
            other => self.state = other,
        }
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

/// Memory a [`SpillMap`] keeps free to freeze its entries: a run writer and
/// the new run's reader.
const FREEZE: u64 = (RUN_WRITER_MEMORY + RUN_READER_MEMORY) as u64;

/// An ordered byte map, the newest value of a key winning (design Q4 of
/// M-S8Q, rmp #86): entries stay in a `BTreeMap` while the budget grants
/// them; at a refusal the map is frozen as a run ([`RunWriter`]) and
/// emptied. A lookup reads the map, then the runs from the newest to the
/// oldest. When more than [`MAX_RUNS`] runs exist they are merged into one,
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

    /// Bytes the map holds: its entries and its run readers.
    fn used(&self) -> u64 {
        self.mem_bytes + (self.runs.len() * RUN_READER_MEMORY) as u64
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
            None => (key.len() + value.len()) as u64 + MAP_ENTRY,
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
                let short = self.deficit((key.len() + value.len()) as u64 + MAP_ENTRY);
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
                self.mem_bytes += (key.len() + value.len()) as u64 + MAP_ENTRY;
                self.mem.insert(key.to_vec(), value.to_vec());
            }
        }
        Ok(())
    }

    /// Writes the entries as the newest run and empties the map; compacts
    /// the runs when more than [`MAX_RUNS`] exist.
    fn freeze<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        // The free space of a freeze is part of the grant (`deficit`).
        let mut w = RunWriter::uncharged(&mut self.dir)?;
        for (k, v) in &self.mem {
            w.add(k, v)?;
            b.tick()?;
        }
        let run = RunReader::uncharged(w.finish()?)?;
        self.runs.push(run);
        self.mem.clear();
        self.mem_bytes = 0;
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
        if !self.mem.is_empty() {
            self.freeze(b)?;
        }
        let keep = self.used();
        let freed = self.granted.saturating_sub(keep);
        self.granted = keep;
        Ok(freed)
    }

    /// Merges every run into one, keeping the newest value of each key.
    fn compact<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        let n = self.runs.len();
        // Each run's reader and cursor, the record each cursor holds, a
        // writer and the new run's reader.
        let need = (2 * n * RUN_READER_MEMORY + n * (RUN_KEY + self.longest)) as u64 + FREEZE;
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
        let mut w = RunWriter::uncharged(&mut self.dir)?;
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
        let run = RunReader::uncharged(w.finish()?)?;
        drop(cursors);
        drop(old);
        self.runs.push(run);
        Ok(())
    }

    /// Puts the newest value of `key` in `value` and returns `true`, or
    /// returns `false` if the map does not hold `key`.
    ///
    /// # Errors
    ///
    /// An `InvalidData` [`Error::Io`] for a block that fails its CRC-32C;
    /// any other I/O error.
    pub(crate) fn get(&mut self, key: &[u8], value: &mut Vec<u8>) -> Result<bool> {
        if let Some(v) = self.mem.get(key) {
            value.clear();
            value.extend_from_slice(v);
            return Ok(true);
        }
        for r in self.runs.iter_mut().rev() {
            if r.get(key, value)? {
                return Ok(true);
            }
        }
        Ok(false)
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
                self.mem_bytes -= (key.len() + v.len()) as u64 + MAP_ENTRY;
                true
            }
            None => false,
        }
    }

    /// [`SpillMap::get`] through `&self`, each run read through a block
    /// cache of its own call: lookups while a [`MapCursor`] borrows the map.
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
        for r in self.runs.iter().rev() {
            if r.lookup(key, value)? {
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
        let n = self.runs.len();
        let memory = if n > 0 {
            Some(pool.reserve((n * (RUN_READER_MEMORY + RUN_KEY + self.longest)) as u64)?)
        } else {
            None
        };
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

pub(crate) mod array;
#[cfg(test)]
pub(crate) mod tests;
