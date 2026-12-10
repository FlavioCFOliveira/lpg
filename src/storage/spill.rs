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
//! - **Runs** ([`RunWriter`], [`RunReader`]). Records sorted by key, each in
//!   the sorter's record format (2-byte key length, 4-byte value length,
//!   key, value, little-endian), then one 8-byte offset per record, then a
//!   footer: record count, offset-array position, first and last key, then
//!   the footer length and its CRC-32C. A point lookup is a binary search
//!   over the offset array; a range cursor starts at a lower bound. Both
//!   read through a cache of one block. The footer at the end of the file
//!   follows LevelDB's table layout (R-LEVELDB `doc/table_format.md:14, 46`).

use std::io;
use std::path::{Path, PathBuf};

use crate::obs::MetricsSink;
use crate::obs::names::store_size::SPILL_BYTES;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};

use super::btree::MAX_KEY;
use super::engine::Engine;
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
/// Bytes of a record header: key length (u16) and value length (u32).
pub(crate) const RECORD_HEAD: usize = 6;

/// The error of a spill file whose bytes are not what was written: not
/// [`Error::Corruption`], which is the database's, because no database
/// file is involved.
fn damaged(what: &'static str) -> Error {
    Error::Io(io::Error::new(io::ErrorKind::InvalidData, what))
}

/// The header of the record `(key, value)`.
pub(crate) fn record_head(key: &[u8], value: &[u8]) -> [u8; RECORD_HEAD] {
    let mut h = [0u8; RECORD_HEAD];
    h[..2].copy_from_slice(&(key.len() as u16).to_le_bytes());
    h[2..].copy_from_slice(&(value.len() as u32).to_le_bytes());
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
    let k = usize::from(u16::from_le_bytes([h[0], h[1]]));
    let v = u32::from_le_bytes([h[2], h[3], h[4], h[5]]) as usize;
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
enum Names<'a> {
    /// `<kind>-<n>` with `n` from the database's per-open counter, in
    /// `tmp/`, which open emptied: a collision is a bug.
    Shared {
        counter: &'a AtomicU64,
        kind: &'static str,
    },
    /// `<prefix>-<n>` in a directory of the caller (tests and the
    /// laboratory), which no open empties: a file of the same name is a
    /// leftover of a crashed run and is replaced.
    Own { prefix: String, next: u64 },
}

/// Where one user creates its spill files, and how they are named.
pub(crate) struct SpillDir<'a> {
    storage: &'a dyn Storage,
    dir: PathBuf,
    names: Names<'a>,
    sink: Arc<dyn MetricsSink>,
}

impl<'a> SpillDir<'a> {
    /// Files `<prefix>-<n>` in the caller's directory `dir`, with `n` from
    /// 0 (tests and the laboratory).
    pub(crate) fn caller(
        storage: &'a dyn Storage,
        dir: &Path,
        prefix: &str,
        sink: Arc<dyn MetricsSink>,
    ) -> SpillDir<'a> {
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
    pub(crate) fn create(&mut self) -> Result<SpillFile<'a>> {
        let (name, replace) = match &mut self.names {
            // Relaxed: the counter only has to hand out each value once,
            // which every atomic read-modify-write guarantees.
            Names::Shared { counter, kind } => (
                format!("{kind}-{}", counter.fetch_add(1, Ordering::Relaxed)),
                false,
            ),
            Names::Own { prefix, next } => {
                *next += 1;
                (format!("{prefix}-{}", *next - 1), true)
            }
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
            storage: self.storage,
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
    pub(crate) fn spill_dir(&self, kind: &'static str) -> SpillDir<'_> {
        let core = self.core();
        SpillDir {
            storage: &*core.storage,
            dir: core.location.join(TMP),
            names: Names::Shared {
                counter: &core.spill_names,
                kind,
            },
            sink: core.sink.clone(),
        }
    }
}

/// One spill file: its blocks and its removal.
pub(crate) struct SpillFile<'a> {
    storage: &'a dyn Storage,
    path: PathBuf,
    /// `None` once removed.
    file: Option<Box<dyn StorageFile>>,
    /// Bytes on disk.
    len: u64,
    sink: Arc<dyn MetricsSink>,
}

impl SpillFile<'_> {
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

impl Drop for SpillFile<'_> {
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
pub(crate) struct SpillWriter<'a> {
    file: SpillFile<'a>,
    buf: Vec<u8>,
    /// Bytes of `buf` used: its capacity rounded down to whole blocks.
    cap: usize,
    /// Offset in `buf` of the header of the block being filled.
    open: Option<usize>,
    /// Payload bytes written.
    payload: u64,
}

impl<'a> SpillWriter<'a> {
    /// A writer of `file` through `buf`, whose capacity, rounded down to
    /// whole blocks, it uses and never exceeds.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `buf` cannot hold one block.
    pub(crate) fn new(file: SpillFile<'a>, mut buf: Vec<u8>) -> Result<SpillWriter<'a>> {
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
    pub(crate) fn finish(mut self) -> Result<(SpillFile<'a>, Vec<u8>)> {
        if let Some(h) = self.open {
            self.seal(h);
        }
        self.flush()?;
        Ok((self.file, self.buf))
    }
}

/// Memory a [`RunWriter`] reserves: its write buffer, the one-block buffer
/// of its offsets, and the first and last keys.
const RUN_WRITER_MEMORY: usize = WRITE_BUFFER + BLOCK + 2 * MAX_KEY;
/// Memory a [`RunReader`] or a [`RunCursor`] reserves: one block, a key and
/// the footer.
const RUN_READER_MEMORY: usize = BLOCK + 3 * MAX_KEY + 64;
/// Longest footer: count, offset-array position, two key lengths and two
/// keys.
const MAX_FOOTER: usize = 8 + 8 + 2 + MAX_KEY + 2 + MAX_KEY;

/// Writes a run: records in strictly increasing key order.
///
/// The offsets go to a second spill file while the records are written,
/// and are copied after them by [`RunWriter::finish`], so the writer's
/// memory does not grow with the record count.
pub(crate) struct RunWriter<'a> {
    data: SpillWriter<'a>,
    offsets: SpillWriter<'a>,
    count: u64,
    first: Vec<u8>,
    last: Vec<u8>,
    _memory: Reservation,
}

impl<'a> RunWriter<'a> {
    /// Starts a run in `dir`, reserving its buffers from `pool`'s
    /// accountant (TS-08).
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the reservation does not fit the cap;
    /// [`Error::Io`] if a file cannot be created.
    pub(crate) fn new(dir: &mut SpillDir<'a>, pool: &Pool) -> Result<RunWriter<'a>> {
        let memory = pool.reserve(RUN_WRITER_MEMORY as u64)?;
        let data = SpillWriter::new(dir.create()?, Vec::with_capacity(WRITE_BUFFER))?;
        let offsets = SpillWriter::new(dir.create()?, Vec::with_capacity(BLOCK))?;
        Ok(RunWriter {
            data,
            offsets,
            count: 0,
            first: Vec::with_capacity(MAX_KEY),
            last: Vec::with_capacity(MAX_KEY),
            _memory: memory,
        })
    }

    /// Appends one record.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key longer than 1 024 bytes, a
    /// value of 4 GiB or more, or a key not above the previous one;
    /// [`Error::Io`] if a file cannot be written.
    pub(crate) fn add(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY || u32::try_from(value.len()).is_err() {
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
    pub(crate) fn finish(mut self) -> Result<SpillFile<'a>> {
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
    fn read(&mut self, file: &SpillFile<'_>, pos: u64, out: &mut [u8]) -> Result<()> {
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
        file: &SpillFile<'_>,
        pos: u64,
        len: usize,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        out.clear();
        out.resize(len, 0);
        self.read(file, pos, out)
    }

    fn u64_at(&mut self, file: &SpillFile<'_>, pos: u64) -> Result<u64> {
        let mut b = [0u8; 8];
        self.read(file, pos, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    /// The key and value lengths of the record at `pos`.
    fn head(&mut self, file: &SpillFile<'_>, pos: u64) -> Result<(usize, usize)> {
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
    fn offset(&self, cache: &mut Block, file: &SpillFile<'_>, i: u64) -> Result<u64> {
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
        file: &SpillFile<'_>,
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
pub(crate) struct RunReader<'a> {
    file: SpillFile<'a>,
    index: RunIndex,
    first: Vec<u8>,
    last: Vec<u8>,
    cache: Block,
    scratch: Vec<u8>,
    _memory: Reservation,
}

impl<'a> RunReader<'a> {
    /// Opens the run in `file`, reading and checking its footer, and
    /// reserves its block cache from `pool`'s accountant.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; an `InvalidData` [`Error::Io`] if the file
    /// is not a whole run; any other I/O error.
    pub(crate) fn open(file: SpillFile<'a>, pool: &Pool) -> Result<RunReader<'a>> {
        let memory = pool.reserve(RUN_READER_MEMORY as u64)?;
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
            scratch: Vec::with_capacity(MAX_KEY),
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

    /// A cursor over the records whose key is at least `lower`, in key
    /// order, with its own block cache reserved from `pool`.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`]; as [`RunReader::get`].
    pub(crate) fn range(&self, lower: &[u8], pool: &Pool) -> Result<RunCursor<'_, 'a>> {
        let memory = pool.reserve(RUN_READER_MEMORY as u64)?;
        let mut cache = Block::new();
        let mut scratch = Vec::with_capacity(MAX_KEY);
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
pub(crate) struct RunCursor<'r, 'a> {
    run: &'r RunReader<'a>,
    cache: Block,
    /// Index of the next record.
    next: u64,
    /// Payload position of the next record.
    pos: u64,
    _memory: Reservation,
}

impl RunCursor<'_, '_> {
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

#[cfg(test)]
mod tests;
