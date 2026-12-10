//! External merge sort (TS-26 fast-load step 2, TS-18 step 4; task #17).
//!
//! A [`Sorter`] takes `(key, value)` records in any order and returns them
//! in byte-wise key order. Its memory is one reservation from the memory
//! accountant, made when it starts, as a sort buffer (TS-08); every buffer
//! it allocates is sized from that reservation, so the sort never goes over
//! the cap.
//!
//! - **Runs.** Records are copied into an arena with an index of their
//!   offsets. When either is full, the index is sorted (keys compared in
//!   place, no allocation) and the records are written in that order to a
//!   spill file ([`super::spill`]), the run.
//! - **Merge.** If everything fit in memory, the arena is returned in index
//!   order and no file is written. Otherwise runs are combined by a k-way
//!   merge on a binary heap. Each open run needs one read buffer; if the
//!   reservation cannot hold a buffer for every run, groups of runs are
//!   first merged into longer runs, as PostgreSQL's polyphase merge does
//!   when its tape count is limited (R-PG `src/backend/utils/sort/tuplesort.c:11-15,
//!   "Knuth's Algorithm D"`; `tuplesort_merge_order`, `tuplesort.c`). SQLite's
//!   `vdbesort.c` likewise writes sorted "packed memory arrays" to a
//!   temporary file and merges them with a fixed fan-in
//!   (`SORTER_MAX_MERGE_COUNT` = 16, R-SQLITE `src/vdbesort.c:310`) in
//!   several passes when needed.
//! - **Files.** Runs are spill files: blocks with a CRC-32C each, never
//!   synced, removed when the sort ends, whether it succeeds or fails (the
//!   [`Drop`] of each [`SpillFile`]), and at once when a write fails. Like
//!   PostgreSQL's logical tapes (`logtape.c`), they hold no state a crash
//!   must keep. The sort of a database ([`Engine::sorter`]) keeps them in
//!   the database's `tmp/` as `sort-<n>` (TS-05 Spill files), which open
//!   empties. A sort in a caller's directory ([`Sorter::new`]) names them
//!   `<prefix>-<n>` and replaces a file of the same name, left by a sort a
//!   crash interrupted.
//! - **Reads.** A run is read whole blocks at a time into its read buffer,
//!   each block checked against its CRC-32C before its records are used; a
//!   failed check fails the sort, not the database.
//!
//! A run record is a 2-byte key length, a 4-byte value length, the key and
//! the value, integers little-endian ([`super::spill::put_record`]).
//! Records of equal keys are all kept, in no particular order; the bulk
//! build rejects them.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::path::Path;

use super::Storage;
use super::btree::MAX_KEY;
use super::engine::Engine;
use super::error::{Error, Result};
use super::memory::Reservation;
use super::pool::Pool;
use super::spill::{
    BLOCK, RECORD_HEAD, SpillDir, SpillFile, SpillWriter, put_record, record, record_head,
    record_len,
};

/// The kind of the spill files of a database's sorts (TS-05 Names).
const SORT_KIND: &str = "sort";

/// Prefix of the spill files of a database's sorts: `sort-<n>` in its
/// `tmp/`.
pub(crate) const SORT_TEMP: &str = "sort-";

/// Whether `name` is a spill file of a database's sort.
pub(crate) fn is_sort_temp(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with(SORT_TEMP))
}

/// Bytes of a record header.
const HEAD: usize = RECORD_HEAD;
/// Smallest reservation a sort accepts.
pub(crate) const MIN_MEMORY: u64 = 64 << 10;
/// Smallest read buffer of one run during a merge: one block.
const MIN_READ: usize = BLOCK;
/// Bytes per index entry.
const INDEX_ENTRY: usize = std::mem::size_of::<usize>();
/// Memory one heap entry may hold besides its read buffer: the key copy
/// (at most 1 024 bytes, TS-05) and the entry itself.
const HEAP_ENTRY: usize = 1024 + 64;

/// Writes the record `(key, value)` to `w`.
fn write_record(w: &mut SpillWriter<'_>, key: &[u8], value: &[u8]) -> Result<()> {
    w.write(&record_head(key, value))?;
    w.write(key)?;
    w.write(value)
}

/// An external merge sort in progress.
pub(crate) struct Sorter<'a> {
    dir: SpillDir<'a>,
    /// The accountant's bytes for every buffer below.
    budget: Reservation,
    arena: Vec<u8>,
    index: Vec<usize>,
    out: Vec<u8>,
    runs: Vec<SpillFile<'a>>,
    /// Longest record seen.
    longest: usize,
    records: u64,
}

impl Engine {
    /// Starts a sort of this database, reserving `memory` bytes as a sort
    /// buffer (TS-08). Its runs are spill files `sort-<n>` in the database's
    /// `tmp/` (TS-05 Spill files), which open empties.
    ///
    /// # Errors
    ///
    /// As [`Sorter::new`].
    pub(crate) fn sorter(&self, memory: u64) -> Result<Sorter<'_>> {
        Sorter::with_dir(self.spill_dir(SORT_KIND), &self.core().pool, memory)
    }
}

impl<'a> Sorter<'a> {
    /// Starts a sort whose runs are `<prefix>-<n>` in `dir`, reserving
    /// `memory` bytes from `pool`'s accountant as a sort buffer (TS-08). No
    /// other sort may use `prefix` in `dir` at the same time: a file of the
    /// same name is taken to be a leftover of a crash and replaced.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `memory` is below [`MIN_MEMORY`];
    /// [`Error::MemoryLimit`] if the reservation does not fit the cap.
    pub(crate) fn new(
        storage: &'a dyn Storage,
        dir: &Path,
        prefix: &str,
        pool: &Pool,
        memory: u64,
    ) -> Result<Sorter<'a>> {
        let dir = SpillDir::caller(storage, dir, prefix, pool.sink().clone());
        Sorter::with_dir(dir, pool, memory)
    }

    /// [`Sorter::new`] with its runs created in `dir`.
    ///
    /// # Errors
    ///
    /// As [`Sorter::new`].
    fn with_dir(dir: SpillDir<'a>, pool: &Pool, memory: u64) -> Result<Sorter<'a>> {
        if memory < MIN_MEMORY {
            return Err(Error::InvalidArgument("sort memory below 64 KiB"));
        }
        let budget = pool.reserve(memory)?;
        let m = usize::try_from(memory).map_err(|_| Error::InvalidArgument("sort memory"))?;
        // An eighth for the run writer's buffer, in whole blocks, the rest
        // for the arena and its index, sized for records of 32 bytes on
        // average; smaller records end a run when the index is full.
        let out = (m / 8).min(1 << 20) / BLOCK * BLOCK;
        let rest = m - out;
        let index = rest / 4 / INDEX_ENTRY;
        let arena = rest - index * INDEX_ENTRY;
        Ok(Sorter {
            dir,
            budget,
            arena: Vec::with_capacity(arena),
            index: Vec::with_capacity(index),
            out: Vec::with_capacity(out),
            runs: Vec::new(),
            longest: 0,
            records: 0,
        })
    }

    /// Bytes reserved for the sort.
    pub(crate) fn memory(&self) -> u64 {
        self.budget.bytes()
    }

    /// Bytes the sort's buffers hold now: never above [`Sorter::memory`].
    pub(crate) fn allocated(&self) -> usize {
        self.arena.capacity() + self.index.capacity() * INDEX_ENTRY + self.out.capacity()
    }

    /// Runs written so far.
    pub(crate) fn runs(&self) -> usize {
        self.runs.len()
    }

    /// Adds one record.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key longer than 1 024 bytes (TS-05)
    /// or a value longer than 4 GiB; [`Error::MemoryLimit`] for a record
    /// that does not fit the arena; [`Error::Io`] if a run cannot be
    /// written.
    pub(crate) fn push(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        if key.len() > MAX_KEY || u32::try_from(value.len()).is_err() {
            return Err(Error::InvalidArgument("sort record too long"));
        }
        let len = HEAD + key.len() + value.len();
        if len > self.arena.capacity() {
            return Err(Error::MemoryLimit {
                requested: len as u64,
            });
        }
        if self.arena.len() + len > self.arena.capacity()
            || self.index.len() == self.index.capacity()
        {
            self.spill()?;
        }
        self.index.push(self.arena.len());
        put_record(&mut self.arena, key, value);
        self.longest = self.longest.max(len);
        self.records += 1;
        Ok(())
    }

    /// Sorts the index of the arena by key.
    fn sort_index(&mut self) {
        let arena = &self.arena;
        self.index
            .sort_unstable_by(|&a, &b| record(arena, a).0.cmp(record(arena, b).0));
    }

    /// Writes the arena, sorted, as a new run.
    fn spill(&mut self) -> Result<()> {
        if self.index.is_empty() {
            return Ok(());
        }
        self.sort_index();
        let mut w = SpillWriter::new(self.dir.create()?, std::mem::take(&mut self.out))?;
        for &at in &self.index {
            let (k, v, _) = record(&self.arena, at);
            write_record(&mut w, k, v)?;
        }
        let (run, out) = w.finish()?;
        self.out = out;
        self.runs.push(run);
        self.arena.clear();
        self.index.clear();
        Ok(())
    }

    /// Ends the input and returns the records in key order.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a run cannot be written or read, including an
    /// `InvalidData` error for a block that fails its CRC-32C;
    /// [`Error::MemoryLimit`] if the reservation cannot hold two read
    /// buffers for the longest record.
    pub(crate) fn finish(mut self) -> Result<Sorted<'a>> {
        if self.runs.is_empty() {
            self.sort_index();
            return Ok(Sorted {
                inner: Inner::Memory { at: 0 },
                arena: self.arena,
                index: self.index,
                _budget: self.budget,
                records: self.records,
            });
        }
        self.spill()?;
        // The arena and index are no longer needed: their bytes become read
        // buffers.
        let memory = self.allocated();
        self.arena = Vec::new();
        self.index = Vec::new();
        // A refill keeps the part of a record already read and adds at
        // least one whole block.
        let read = (self.longest + BLOCK).max(MIN_READ);
        let fan_in = memory / (read + HEAP_ENTRY);
        if fan_in < 2 {
            return Err(Error::MemoryLimit {
                requested: (2 * (read + HEAP_ENTRY)) as u64,
            });
        }
        // Earlier passes keep the output buffer, so they open fewer runs.
        while self.runs.len() > fan_in {
            let left = memory - self.out.capacity();
            let group = (left / (read + HEAP_ENTRY)).min(self.runs.len());
            if group < 2 {
                return Err(Error::MemoryLimit {
                    requested: (2 * (read + HEAP_ENTRY)) as u64,
                });
            }
            let inputs: Vec<SpillFile<'a>> = self.runs.drain(..group).collect();
            let buf = left / group - HEAP_ENTRY;
            let mut m = Merge::open(inputs, buf)?;
            let mut w = SpillWriter::new(self.dir.create()?, std::mem::take(&mut self.out))?;
            while let Some((k, v)) = m.next()? {
                write_record(&mut w, k, v)?;
            }
            let (run, out) = w.finish()?;
            self.out = out;
            // Removes the merged runs.
            drop(m);
            self.runs.push(run);
        }
        self.out = Vec::new();
        let buf = memory / self.runs.len() - HEAP_ENTRY;
        let merge = Merge::open(std::mem::take(&mut self.runs), buf)?;
        Ok(Sorted {
            inner: Inner::Merge(merge),
            arena: Vec::new(),
            index: Vec::new(),
            _budget: self.budget,
            records: self.records,
        })
    }
}

/// A run being read through a buffer of whole blocks.
struct Reader<'a> {
    run: SpillFile<'a>,
    /// The next block to read.
    next: u64,
    buf: Vec<u8>,
    /// Offset in `buf` of the current record.
    at: usize,
}

impl Reader<'_> {
    /// Makes the record at the current position whole in the buffer.
    /// Returns `false` at the end of the run.
    fn fill(&mut self) -> Result<bool> {
        loop {
            let have = self.buf.len() - self.at;
            if have >= HEAD && have >= record_len(&self.buf[self.at..]) {
                return Ok(true);
            }
            let left = self.run.blocks() - self.next;
            if left == 0 {
                if have == 0 {
                    return Ok(false);
                }
                return Err(Error::Io(std::io::Error::other(
                    "sort run file ends inside a record",
                )));
            }
            // Move the partial record to the front and read whole blocks
            // after it.
            self.buf.copy_within(self.at.., 0);
            self.buf.truncate(have);
            self.at = 0;
            let n = (((self.buf.capacity() - have) / BLOCK) as u64).min(left);
            if n == 0 {
                return Err(Error::Io(std::io::Error::other(
                    "sort read buffer smaller than a record and a block",
                )));
            }
            self.run.read_blocks(self.next, n, &mut self.buf)?;
            self.next += n;
        }
    }

    fn current(&self) -> (&[u8], &[u8]) {
        let (k, v, _) = record(&self.buf, self.at);
        (k, v)
    }

    fn advance(&mut self) {
        let (_, _, n) = record(&self.buf, self.at);
        self.at += n;
    }
}

/// A heap entry: a copy of a run's current key, smallest first.
struct Head {
    key: Vec<u8>,
    run: usize,
}

impl PartialEq for Head {
    fn eq(&self, o: &Head) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}

impl Eq for Head {}

impl PartialOrd for Head {
    fn partial_cmp(&self, o: &Head) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Head {
    /// Reversed, so that `BinaryHeap`, a max-heap, pops the smallest key;
    /// ties go to the lower run.
    fn cmp(&self, o: &Head) -> Ordering {
        o.key.cmp(&self.key).then(o.run.cmp(&self.run))
    }
}

/// A k-way merge of runs. Dropping it removes them.
struct Merge<'a> {
    readers: Vec<Reader<'a>>,
    heap: BinaryHeap<Head>,
    /// The run whose record was returned last; it advances on the next call.
    last: Option<usize>,
    spare: Vec<Vec<u8>>,
}

impl<'a> Merge<'a> {
    fn open(runs: Vec<SpillFile<'a>>, buf: usize) -> Result<Merge<'a>> {
        let mut m = Merge {
            readers: Vec::with_capacity(runs.len()),
            heap: BinaryHeap::with_capacity(runs.len()),
            last: None,
            spare: Vec::new(),
        };
        for (i, run) in runs.into_iter().enumerate() {
            let mut reader = Reader {
                run,
                next: 0,
                buf: Vec::with_capacity(buf),
                at: 0,
            };
            if reader.fill()? {
                let mut key = Vec::with_capacity(1024);
                key.extend_from_slice(reader.current().0);
                m.heap.push(Head { key, run: i });
            }
            m.readers.push(reader);
        }
        Ok(m)
    }

    fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        if let Some(run) = self.last.take() {
            let r = &mut self.readers[run];
            r.advance();
            if r.fill()? {
                let mut key = self.spare.pop().unwrap_or_default();
                key.clear();
                key.extend_from_slice(r.current().0);
                self.heap.push(Head { key, run });
            }
        }
        let Some(head) = self.heap.pop() else {
            return Ok(None);
        };
        let run = head.run;
        self.spare.push(head.key);
        self.last = Some(run);
        Ok(Some(self.readers[run].current()))
    }
}

enum Inner<'a> {
    Memory { at: usize },
    Merge(Merge<'a>),
}

/// The records of a finished sort, in key order. Its runs are removed when
/// it is dropped.
pub(crate) struct Sorted<'a> {
    inner: Inner<'a>,
    arena: Vec<u8>,
    index: Vec<usize>,
    _budget: Reservation,
    records: u64,
}

impl Sorted<'_> {
    /// Records sorted.
    pub(crate) fn len(&self) -> u64 {
        self.records
    }

    /// The next record, or `None` after the last.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a run cannot be read, including an `InvalidData`
    /// error for a block that fails its CRC-32C.
    pub(crate) fn next_record(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        match &mut self.inner {
            Inner::Memory { at } => {
                let Some(&off) = self.index.get(*at) else {
                    return Ok(None);
                };
                *at += 1;
                let (k, v, _) = record(&self.arena, off);
                Ok(Some((k, v)))
            }
            Inner::Merge(m) => m.next(),
        }
    }

    /// The record [`Sorted::next_record`] returned last, again; `None`
    /// before the first and after the last. A source that inspects a
    /// record before handing it on returns it with this (the fast initial
    /// load, [`crate::ops::bulk::fast`]).
    ///
    /// # Errors
    ///
    /// None; the signature matches [`Sorted::next_record`].
    pub(crate) fn current(&self) -> Result<Option<(&[u8], &[u8])>> {
        Ok(match &self.inner {
            Inner::Memory { at } => match at.checked_sub(1).and_then(|i| self.index.get(i)) {
                Some(&off) => {
                    let (k, v, _) = record(&self.arena, off);
                    Some((k, v))
                }
                None => None,
            },
            Inner::Merge(m) => m.last.map(|run| m.readers[run].current()),
        })
    }

    /// Run files still present.
    pub(crate) fn files(&self) -> usize {
        match &self.inner {
            Inner::Memory { .. } => 0,
            Inner::Merge(m) => m.readers.len(),
        }
    }

    /// The paths of the run files still present (tests: the CRC check).
    #[cfg(test)]
    pub(crate) fn file_paths(&self) -> Vec<std::path::PathBuf> {
        match &self.inner {
            Inner::Memory { .. } => Vec::new(),
            Inner::Merge(m) => m
                .readers
                .iter()
                .map(|r| r.run.path().to_path_buf())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
