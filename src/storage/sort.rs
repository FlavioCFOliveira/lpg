//! External merge sort (TS-26 fast-load step 2, TS-18 step 4, TS-20 Sort;
//! tasks #17 and #86).
//!
//! A [`Sorter`] takes `(key, value)` records in any order and returns them
//! in byte-wise key order. It asks a [`Budget`] for memory before it
//! allocates (TS-08): a sort of an index build or a fast load reserves its
//! whole budget when it starts ([`Engine::sorter`], [`Fixed`]); a
//! statement's sort ([`Engine::op_sorter`]) asks the operator's workspace
//! as it grows, and spills when the workspace refuses (TS-20 Memory).
//! Every buffer it allocates is sized from what the budget granted, so the
//! sort never holds more.
//!
//! - **Runs.** Records are copied into an arena with an index of their
//!   offsets. A sort that owns its budget sizes them from its whole
//!   reservation at the first record (rmp #184). Otherwise they double,
//!   from the 64 KiB minimum, while the budget grants it, as PostgreSQL's
//!   `grow_memtuples` doubles its tuple array until memory runs out (R-PG
//!   `src/backend/utils/sort/tuplesort.c:951-1000`); a refused doubling is
//!   halved down to 128 KiB before the sort gives up growing. While a
//!   buffer moves to its larger allocation, the old one is still held, so
//!   each growth is charged for the new size plus the capacity of the
//!   buffers that move, before they move (rmp #133, the rule of
//!   [`super::spill::RowSpool`] since #95); what is granted stays granted,
//!   and the merge later uses all of it. When the
//!   arena or the index is full and cannot grow, the index is sorted (keys
//!   compared in place, no allocation) and the records are written in that
//!   order to a spill file ([`super::spill`]), the run. A record larger
//!   than the arena is written as a run of its own.
//! - **Merge.** If everything fit in memory, the arena is returned in index
//!   order and no file is written. Otherwise runs are combined by a k-way
//!   merge on a binary heap. Each open run needs one read buffer, which
//!   holds the longest record and one block, and a heap entry, which holds
//!   a copy of a key of at most the longest key's length. If the budget
//!   cannot hold a buffer for every run, groups of runs are first merged
//!   into longer runs, as PostgreSQL's polyphase merge does when its tape
//!   count is limited (R-PG `src/backend/utils/sort/tuplesort.c:11-15,
//!   "Knuth's Algorithm D"`; `tuplesort_merge_order`, `tuplesort.c`).
//!   SQLite's `vdbesort.c` likewise writes sorted "packed memory arrays" to
//!   a temporary file and merges them with a fixed fan-in
//!   (`SORTER_MAX_MERGE_COUNT` = 16, R-SQLITE @ `1e167bc`
//!   `src/vdbesort.c:466`) in several passes when needed. A merge opens at
//!   most [`MAX_FAN_IN`] runs whatever the budget, as SQLite's fan-in and
//!   PostgreSQL's `MAXORDER` (500, `tuplesort.c:177`) bound theirs; an
//!   intermediate pass opens at most `MAX_FAN_IN - 1` runs and its output.
//!   Two read buffers of the longest record are the least a merge needs:
//!   they are asked for past the quota
//!   ([`Budget::must_grow`]), as PostgreSQL's tuplesort holds a tuple
//!   larger than `work_mem` (`LACKMEM`, `tuplesort.c:396`). A merge pass
//!   calls [`Budget::tick`] once per record.
//! - **Keys.** A key length is a `u32`. Index builds and fast loads accept
//!   keys of at most 1 024 bytes (TS-05 Key size); a statement's sort
//!   accepts any length.
//! - **Files.** Runs are spill files: blocks with a CRC-32C each, never
//!   synced, removed when the sort ends, whether it succeeds or fails (the
//!   [`Drop`] of each [`SpillFile`]), and at once when a write fails. A run
//!   is closed once written and reopened only by the merge that reads it
//!   ([`SpillFile::close`]), as Lucene's `OfflineSorter` writes and closes
//!   each partition and opens it again by name to merge it (R-LUCENE @
//!   `3d903e3` `util/OfflineSorter.java:629-640, 700-712`): a sort holds
//!   at most one file open while it takes input and [`MAX_FAN_IN`] while
//!   it merges, whatever the number of runs (rmp #142). Like
//!   PostgreSQL's logical tapes (`logtape.c`), they hold no state a crash
//!   must keep. The sorts of a database keep them in its `tmp/`, as
//!   `sort-<n>` for an index build or a fast load and `op-<n>` for a
//!   statement (TS-05 Spill files), which open empties. A sort in a
//!   caller's directory ([`Sorter::new`]) names them `<prefix>-<n>` and
//!   replaces a file of the same name, left by a sort a crash interrupted.
//! - **Reads.** A run is read whole blocks at a time into its read buffer,
//!   each block checked against its CRC-32C before its records are used; a
//!   failed check fails the sort, not the database.
//!
//! A run record is a 4-byte key length, a 4-byte value length, the key and
//! the value, integers little-endian ([`super::spill::put_record`]).
//! Records of equal keys are all kept, in no particular order; the bulk
//! build rejects them, and a statement's sort keys end with a unique
//! sequence number.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::path::Path;

use crate::sync::Arc;

use super::Storage;
use super::btree::MAX_KEY;
use super::engine::Engine;
use super::error::{Error, Result};
use super::pool::Pool;
use super::spill::{
    BLOCK, Budget, Fixed, OP_KIND, RECORD_HEAD, RecordReader, SpillDir, SpillFile, SpillWriter,
    grow, put_record, record, record_head,
};

/// The kind of the spill files of a database's index builds and fast loads
/// (TS-05 Names).
const SORT_KIND: &str = "sort";

/// Prefix of the spill files of a database's index builds and fast loads:
/// `sort-<n>` in its `tmp/`.
pub(crate) const SORT_TEMP: &str = "sort-";

/// Whether `name` is a spill file of a database's sort.
pub(crate) fn is_sort_temp(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with(SORT_TEMP))
}

/// Bytes of a record header.
const HEAD: usize = RECORD_HEAD;
/// Smallest memory a sort works in.
pub(crate) const MIN_MEMORY: u64 = 64 << 10;
/// Smallest growth a sort asks for after a refused doubling (the
/// workspace chunk, TS-20 Memory).
const MIN_STEP: usize = 128 << 10;
/// Smallest read buffer of one run during a merge: one block.
const MIN_READ: usize = BLOCK;
/// Bytes per index entry.
const INDEX_ENTRY: usize = std::mem::size_of::<usize>();
/// Memory one heap entry holds besides its key copy.
const HEAP_EXTRA: usize = 64;
/// Largest write buffer of a run.
const MAX_OUT: usize = 1 << 20;
/// Most runs one merge opens, and so most files a sort holds open (rmp
/// #142): SQLite merges at most 16 (`SORTER_MAX_MERGE_COUNT`), Lucene 10
/// (`OfflineSorter.MAX_TEMPFILES`), PostgreSQL 500 (`MAXORDER`) through
/// virtual descriptors; a fast load reads two sorts at once while a third
/// may merge, well within a soft limit of 1 024 descriptors.
pub(crate) const MAX_FAN_IN: usize = 64;

/// The buffers of a sort holding `m` bytes: the run writer's buffer, an
/// eighth in whole blocks of at most 1 MiB; the index, a quarter of the
/// rest, sized for records of 32 bytes on average (smaller records end a
/// run when the index is full); the arena, what remains. Returns the
/// writer's bytes, the index entries and the arena's bytes.
fn split(m: usize) -> (usize, usize, usize) {
    let out = (m / 8).min(MAX_OUT) / BLOCK * BLOCK;
    let rest = m - out;
    let index = rest / 4 / INDEX_ENTRY;
    (out, index, rest - index * INDEX_ENTRY)
}

/// Writes the record `(key, value)` to `w`.
fn write_record(w: &mut SpillWriter, key: &[u8], value: &[u8]) -> Result<()> {
    w.write(&record_head(key, value))?;
    w.write(key)?;
    w.write(value)
}

/// An external merge sort in progress.
pub(crate) struct Sorter {
    dir: SpillDir,
    /// The longest key accepted.
    max_key: usize,
    /// The budget of a sort that owns one (index builds, fast loads).
    own: Option<Fixed>,
    /// Bytes the budget granted: the buffers below never hold more, not
    /// even while one of them moves to a larger allocation.
    granted: u64,
    /// Bytes the arena, the index and the writer's buffer are sized from
    /// ([`split`]); below `granted` by the moves' share once they grew.
    memory: u64,
    /// Bytes the buffers are first sized from: the whole reservation of a
    /// sort that owns one, else [`MIN_MEMORY`] (rmp #184).
    first: u64,
    arena: Vec<u8>,
    index: Vec<usize>,
    out: Vec<u8>,
    runs: Vec<SpillFile>,
    /// Longest record seen, header included.
    longest: usize,
    /// Longest key seen.
    longest_key: usize,
    records: u64,
}

impl Engine {
    /// Starts a sort of an index build or a fast load of this database,
    /// reserving `memory` bytes as its budget (TS-08). Its runs are spill
    /// files `sort-<n>` in the database's `tmp/` (TS-05 Spill files), which
    /// open empties; its keys are at most 1 024 bytes.
    ///
    /// # Errors
    ///
    /// As [`Sorter::new`].
    pub(crate) fn sorter(&self, memory: u64) -> Result<Sorter> {
        Sorter::fixed(self.spill_dir(SORT_KIND), &self.core().pool, memory)
    }

    /// Starts a sort of a statement's operator (TS-20 Sort): runs `op-<n>`
    /// in the database's `tmp/`, keys of any length up to 4 GiB, memory
    /// asked of the budget given to [`Sorter::push_in`] and
    /// [`Sorter::finish_in`].
    pub(crate) fn op_sorter(&self) -> Sorter {
        Sorter::with_dir(self.spill_dir(OP_KIND), u32::MAX as usize, None)
    }
}

impl Sorter {
    /// Starts a sort whose runs are `<prefix>-<n>` in `dir`, reserving
    /// `memory` bytes from `pool`'s accountant as its budget (TS-08). No
    /// other sort may use `prefix` in `dir` at the same time: a file of the
    /// same name is taken to be a leftover of a crash and replaced.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `memory` is below [`MIN_MEMORY`];
    /// [`Error::MemoryLimit`] if the reservation does not fit the cap.
    pub(crate) fn new(
        storage: Arc<dyn Storage>,
        dir: &Path,
        prefix: &str,
        pool: &Pool,
        memory: u64,
    ) -> Result<Sorter> {
        let dir = SpillDir::caller(storage, dir, prefix, pool.sink().clone());
        Sorter::fixed(dir, pool, memory)
    }

    /// A sort in `dir` with a budget of `memory` bytes reserved now and
    /// keys of at most 1 024 bytes.
    ///
    /// # Errors
    ///
    /// As [`Sorter::new`].
    fn fixed(dir: SpillDir, pool: &Pool, memory: u64) -> Result<Sorter> {
        if memory < MIN_MEMORY {
            return Err(Error::InvalidArgument("sort memory below 64 KiB"));
        }
        usize::try_from(memory).map_err(|_| Error::InvalidArgument("sort memory"))?;
        let own = Fixed::reserve(pool, memory)?;
        let mut s = Sorter::with_dir(dir, MAX_KEY, Some(own));
        s.first = memory;
        Ok(s)
    }

    fn with_dir(dir: SpillDir, max_key: usize, own: Option<Fixed>) -> Sorter {
        Sorter {
            dir,
            max_key,
            own,
            granted: 0,
            memory: 0,
            first: MIN_MEMORY,
            arena: Vec::new(),
            index: Vec::new(),
            out: Vec::new(),
            runs: Vec::new(),
            longest: 0,
            longest_key: 0,
            records: 0,
        }
    }

    /// Bytes of the sort's budget: the reservation of a sort that owns one,
    /// else what the caller's budget granted it.
    pub(crate) fn memory(&self) -> u64 {
        self.own.as_ref().map_or(self.granted, Fixed::bytes)
    }

    /// Bytes the budget granted the sort so far.
    pub(crate) fn granted(&self) -> u64 {
        self.granted
    }

    /// Bytes the sort's buffers hold now: never above
    /// [`Sorter::granted`].
    pub(crate) fn allocated(&self) -> usize {
        self.arena.capacity() + self.index.capacity() * INDEX_ENTRY + self.out.capacity()
    }

    /// Runs written so far.
    pub(crate) fn runs(&self) -> usize {
        self.runs.len()
    }

    /// Adds one record to a sort that owns its budget.
    ///
    /// # Errors
    ///
    /// As [`Sorter::push_in`]; [`Error::InvalidArgument`] for a sort
    /// without a budget of its own.
    pub(crate) fn push(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut own = self
            .own
            .take()
            .ok_or(Error::InvalidArgument("a sort without a budget of its own"))?;
        let r = self.push_in(key, value, &mut own);
        self.own = Some(own);
        r
    }

    /// Adds one record, asking `b` for memory.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key longer than the sort accepts or
    /// a value of 4 GiB or more; [`Error::Io`] if a run cannot be written
    /// (ENOSPC included); the budget's errors, among them its refusal of
    /// the 64 KiB minimum.
    pub(crate) fn push_in<B: Budget>(
        &mut self,
        key: &[u8],
        value: &[u8],
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        if key.len() > self.max_key
            || u32::try_from(key.len()).is_err()
            || u32::try_from(value.len()).is_err()
        {
            return Err(Error::InvalidArgument("sort record too long").into());
        }
        let len = HEAD + key.len() + value.len();
        if !self.fits(len) && !self.grow_for(len, b)? {
            self.spill()?;
            if !self.fits(len) {
                self.write_alone(key, value)?;
                self.note(key, len);
                return Ok(());
            }
        }
        self.index.push(self.arena.len());
        put_record(&mut self.arena, key, value);
        self.note(key, len);
        Ok(())
    }

    fn note(&mut self, key: &[u8], len: usize) {
        self.longest = self.longest.max(len);
        self.longest_key = self.longest_key.max(key.len());
        self.records += 1;
    }

    /// Whether a record of `len` bytes fits the arena and the index.
    fn fits(&self, len: usize) -> bool {
        self.arena.capacity() - self.arena.len() >= len && self.index.len() < self.index.capacity()
    }

    /// Grows the arena and the index until a record of `len` bytes fits.
    /// Returns `false` if the budget refuses first.
    fn grow_for<B: Budget>(
        &mut self,
        len: usize,
        b: &mut B,
    ) -> std::result::Result<bool, B::Error> {
        while !self.fits(len) {
            let g = self.memory as usize;
            if g < MIN_MEMORY as usize {
                // The first sizing: the minimum, whose refusal fails the
                // sort, or the whole reservation of a sort that owns one.
                // PERF: sizing an owned sort from its whole reservation at
                // once, as DuckDB sizes a run from its reservation
                // (`maximum_run_size`, R-DUCKDB @ `7d751a9`
                // `src/common/sort/sort.cpp:171`), makes its runs fill the
                // budget: grown by doubling, each move was charged for the
                // old buffers beside the new ones, so the buffers of a
                // 128 KiB to 1 MiB reservation stopped at half of it and
                // a run held a third of it in records (rmp #184).
                // PostgreSQL's `grow_memtuples` ends its doubling with one
                // last increase for the same reason (`tuplesort.c:948-952`).
                let first = self.first as usize;
                let need = self.charge_for(first);
                if need > 0 {
                    grow(b, need)?;
                    self.granted += need;
                }
                self.resize(first);
                continue;
            }
            let mut target = 2 * g;
            while split(target).2 < len {
                target *= 2;
            }
            let mut step = target - g;
            loop {
                let need = self.charge_for(g + step);
                if need == 0 || b.try_grow(need)? {
                    self.granted += need;
                    self.resize(g + step);
                    break;
                }
                step /= 2;
                if step < MIN_STEP {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// The bytes still to ask of the budget before the buffers grow to
    /// their shares of `m`: `m` plus the capacity of the arena and the
    /// index, which are held beside their new allocations while they move,
    /// less what is already granted.
    fn charge_for(&self, m: usize) -> u64 {
        let moving = self.arena.capacity() + self.index.capacity() * INDEX_ENTRY;
        ((m + moving) as u64).saturating_sub(self.granted)
    }

    /// Grows the arena and the index to their shares of `m` bytes, which
    /// [`Sorter::charge_for`] had the budget grant first.
    fn resize(&mut self, m: usize) {
        self.memory = m as u64;
        let (_, index, arena) = split(m);
        if arena > self.arena.capacity() {
            self.arena.reserve_exact(arena - self.arena.len());
        }
        if index > self.index.capacity() {
            self.index.reserve_exact(index - self.index.len());
        }
    }

    /// The run writer's buffer, of its share of the grant.
    fn out_buffer(&mut self) -> Vec<u8> {
        let (out, _, _) = split(self.memory as usize);
        let out = out.max(BLOCK);
        if self.out.capacity() < out {
            // Freed before the larger one is allocated.
            self.out = Vec::new();
            self.out = Vec::with_capacity(out);
        }
        std::mem::take(&mut self.out)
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
        let out = self.out_buffer();
        let mut w = SpillWriter::new(self.dir.create()?, out)?;
        for &at in &self.index {
            let (k, v, _) = record(&self.arena, at);
            write_record(&mut w, k, v)?;
        }
        let (mut run, out) = w.finish()?;
        run.close();
        self.out = out;
        self.runs.push(run);
        self.arena.clear();
        self.index.clear();
        Ok(())
    }

    /// Writes one record larger than the arena as a run of its own.
    fn write_alone(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let out = self.out_buffer();
        let mut w = SpillWriter::new(self.dir.create()?, out)?;
        write_record(&mut w, key, value)?;
        let (mut run, out) = w.finish()?;
        run.close();
        self.out = out;
        self.runs.push(run);
        Ok(())
    }

    /// Ends the input of a sort that owns its budget and returns the
    /// records in key order.
    ///
    /// # Errors
    ///
    /// As [`Sorter::finish_in`]; [`Error::InvalidArgument`] for a sort
    /// without a budget of its own.
    pub(crate) fn finish(mut self) -> Result<Sorted> {
        let mut own = self
            .own
            .take()
            .ok_or(Error::InvalidArgument("a sort without a budget of its own"))?;
        let mut sorted = self.finish_in(&mut own)?;
        sorted.own = Some(own);
        Ok(sorted)
    }

    /// Ends the input and returns the records in key order, asking `b` for
    /// the read buffers of the merge.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a run cannot be written or read, including an
    /// `InvalidData` error for a block that fails its CRC-32C; the budget's
    /// errors, among them its refusal of two read buffers for the longest
    /// record, and its status check's.
    pub(crate) fn finish_in<B: Budget>(
        mut self,
        b: &mut B,
    ) -> std::result::Result<Sorted, B::Error> {
        if self.runs.is_empty() {
            self.sort_index();
            return Ok(Sorted {
                inner: Inner::Memory { at: 0 },
                arena: self.arena,
                index: self.index,
                own: None,
                records: self.records,
            });
        }
        self.spill()?;
        // The arena, the index and the writer's buffer are no longer
        // needed: their bytes become read buffers.
        self.arena = Vec::new();
        self.index = Vec::new();
        self.out = Vec::new();
        // A refill keeps the part of a record already read and adds at
        // least one whole block.
        let read = (self.longest + BLOCK).max(MIN_READ);
        let heap = self.longest_key + HEAP_EXTRA;
        let per_run = read + heap;
        // Two runs, the spare key of the heap and one block of output.
        let least = 2 * per_run + heap + BLOCK;
        if (self.granted as usize) < least {
            grow(b, (least - self.granted as usize) as u64)?;
            self.granted = least as u64;
        }
        let memory = self.granted as usize;
        let fan_in = ((memory - heap) / per_run).min(MAX_FAN_IN);
        // Earlier passes keep an output buffer, and their output file
        // counts against the fan-in, so they open fewer runs.
        while self.runs.len() > fan_in {
            let out = split(memory).0.max(BLOCK).min(memory - 2 * per_run - heap) / BLOCK * BLOCK;
            let left = memory - out;
            let group = ((left - heap) / per_run)
                .min(fan_in - 1)
                .max(2)
                .min(self.runs.len());
            let inputs: Vec<SpillFile> = self.runs.drain(..group).collect();
            let buf = (left - heap) / group - heap;
            let mut m = Merge::open(inputs, buf)?;
            let mut w = SpillWriter::new(self.dir.create()?, Vec::with_capacity(out))?;
            while let Some((k, v)) = m.next()? {
                write_record(&mut w, k, v)?;
                b.tick()?;
            }
            let (mut run, _) = w.finish()?;
            run.close();
            // Removes the merged runs.
            drop(m);
            self.runs.push(run);
        }
        let buf = (memory - heap) / self.runs.len() - heap;
        let merge = Merge::open(std::mem::take(&mut self.runs), buf)?;
        Ok(Sorted {
            inner: Inner::Merge(merge),
            arena: Vec::new(),
            index: Vec::new(),
            own: None,
            records: self.records,
        })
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
struct Merge {
    readers: Vec<RecordReader>,
    heap: BinaryHeap<Head>,
    /// The run whose record was returned last; it advances on the next call.
    last: Option<usize>,
    spare: Vec<Vec<u8>>,
}

impl Merge {
    fn open(runs: Vec<SpillFile>, buf: usize) -> Result<Merge> {
        let mut m = Merge {
            readers: Vec::with_capacity(runs.len()),
            heap: BinaryHeap::with_capacity(runs.len()),
            last: None,
            spare: Vec::new(),
        };
        for (i, mut run) in runs.into_iter().enumerate() {
            run.reopen()?;
            let mut reader = RecordReader::new(run, Vec::with_capacity(buf));
            if reader.fill()? {
                let key = reader.current().0.to_vec();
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

enum Inner {
    Memory { at: usize },
    Merge(Merge),
}

/// The records of a finished sort, in key order. Its runs are removed when
/// it is dropped.
pub(crate) struct Sorted {
    inner: Inner,
    arena: Vec<u8>,
    index: Vec<usize>,
    /// The budget of a sort that owned one, released when this is dropped.
    own: Option<Fixed>,
    records: u64,
}

impl Sorted {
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
                .map(|r| r.file().path().to_path_buf())
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
