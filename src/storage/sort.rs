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
//!
//! **Workers** (rmp #216, #219). A sort given more than one worker
//! ([`Sorter::set_workers`]) sorts the index of each run in that many
//! parts on scoped threads, each part in place, and merges the sorted
//! parts as [`Sorted`] returns an in-memory sort, or, for a run it
//! spills, writes the run in key ranges, each range merged from its slice
//! of every part and written to its own file on its own thread
//! ([`Sorter::spill_ranges`]); a merge reads such a run's files one after
//! the other. No memory beyond the index and the run's write buffer is
//! used. DuckDB sorts each thread's run
//! without a lock and merges the runs afterwards (R-DUCKDB @ `7d751a9`
//! `src/common/sort/sort.cpp:269-352`, `TryFinishSink` and `Combine`);
//! here the parts are one run's. Keys are unique in every sort that sets
//! workers, so the output does not depend on the number of parts. A
//! finished sort can also be merged ahead of its reader on a thread of
//! its own ([`Sorted::prefetch`]).

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::ffi::OsStr;
use std::path::Path;
// `std` channels, not the `crate::sync` facade: no model checker runs the
// merge threads of [`Prefetched`].
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use crate::sync::Arc;

use super::Storage;
use super::btree::MAX_KEY;
use super::engine::Engine;
use super::error::{Error, Result};
use super::memory::Reservation;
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
    /// The write buffers of a run written in key ranges on several
    /// threads ([`Sorter::spill`]), together never larger than `out`'s
    /// share.
    outs: Vec<Vec<u8>>,
    /// Each run: its files, in key order (one, unless it was written in
    /// key ranges).
    runs: Vec<Vec<SpillFile>>,
    /// Longest record seen, header included.
    longest: usize,
    /// Longest key seen.
    longest_key: usize,
    records: u64,
    /// Threads that sort the index of a run ([`Sorter::set_workers`]).
    workers: usize,
    /// The ends of the index parts sorted by [`Sorter::sort_index`].
    parts: Vec<usize>,
}

/// Fewest records per part of a parallel run sort: below it a part's
/// thread costs more than it saves. Tests use small parts, so that small
/// sorts have several.
const MIN_PART: usize = if cfg!(test) { 64 } else { 4096 };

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
            outs: Vec::new(),
            runs: Vec::new(),
            longest: 0,
            longest_key: 0,
            records: 0,
            workers: 1,
            parts: Vec::new(),
        }
    }

    /// Sorts each run's index in up to `workers` parts on as many threads
    /// (module documentation). Only for sorts whose keys are unique: the
    /// order of equal keys would depend on the parts.
    pub(crate) fn set_workers(&mut self, workers: usize) {
        self.workers = workers.max(1);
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
        self.arena.capacity()
            + self.index.capacity() * INDEX_ENTRY
            + self.out.capacity()
            + self.outs.iter().map(Vec::capacity).sum::<usize>()
    }

    /// Runs written so far.
    pub(crate) fn runs(&self) -> usize {
        self.runs.len()
    }

    /// Files of the runs written so far (tests: runs written in key
    /// ranges).
    #[cfg(test)]
    pub(crate) fn run_files(&self) -> usize {
        self.runs.iter().map(Vec::len).sum()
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
        self.outs = Vec::new();
        let (out, _, _) = split(self.memory as usize);
        let out = out.max(BLOCK);
        if self.out.capacity() < out {
            // Freed before the larger one is allocated.
            self.out = Vec::new();
            self.out = Vec::with_capacity(out);
        }
        std::mem::take(&mut self.out)
    }

    /// Sorts the index of the arena by key, in [`Sorter::parts`] parts of
    /// at least [`MIN_PART`] records, one thread each when there are
    /// several; [`Sorter::parts`] then holds the end of each part.
    fn sort_index(&mut self) {
        let arena = &self.arena;
        let index = &mut self.index;
        let n = index.len();
        let parts = self.workers.min(n / MIN_PART).max(1);
        let size = n.div_ceil(parts).max(1);
        let by_key = |a: &usize, b: &usize| record(arena, *a).0.cmp(record(arena, *b).0);
        if parts == 1 {
            index.sort_unstable_by(by_key);
        } else {
            // PERF: the parts sort in place on their own threads; the merge
            // that reads them needs no buffer (module documentation).
            std::thread::scope(|s| {
                for part in index.chunks_mut(size) {
                    s.spawn(move || part.sort_unstable_by(by_key));
                }
            });
        }
        self.parts.clear();
        let mut end = 0;
        while end < n {
            end = (end + size).min(n);
            self.parts.push(end);
        }
    }

    /// Writes the arena, sorted, as a new run: in key ranges, one file per
    /// range written on its own thread, when the index was sorted in
    /// several parts and the write buffer holds a block per range
    /// ([`Sorter::spill_ranges`]); else as one file.
    fn spill(&mut self) -> Result<()> {
        if self.index.is_empty() {
            return Ok(());
        }
        self.sort_index();
        let (out, _, _) = split(self.memory as usize);
        let ranges = self.parts.len().min(out.max(BLOCK) / BLOCK);
        if ranges > 1 {
            return self.spill_ranges(ranges, out.max(BLOCK));
        }
        let out = self.out_buffer();
        let mut w = SpillWriter::new(self.dir.create()?, out)?;
        let mut parts = PartMerge::new(&self.parts, &self.arena, &self.index);
        while let Some(at) = parts.next(&self.arena, &self.index) {
            let (k, v, _) = record(&self.arena, at);
            write_record(&mut w, k, v)?;
        }
        let (mut run, out) = w.finish()?;
        run.close();
        self.out = out;
        self.runs.push(vec![run]);
        self.arena.clear();
        self.index.clear();
        Ok(())
    }

    /// [`Sorter::spill`] in `ranges` key ranges (rmp #216, #219): the
    /// splitting keys are chosen by regular sampling of the sorted parts,
    /// as Parallel Sorting by Regular Sampling does (Shi and Schaeffer,
    /// "Parallel sorting by regular sampling", J. Parallel Distrib.
    /// Comput. 14(4), 1992): `ranges - 1` evenly spaced keys of each part,
    /// sorted, every `ranges`-th of them a splitter. Each range is merged
    /// from its slice of every part and written to its own file on its own
    /// thread, with a share of the write buffer (`out` bytes in all), so
    /// the run is its files in range order. The merge that reads the run
    /// reads its files one after the other ([`Merge`]): the run is the one
    /// a single file would hold, record for record, as the keys of a sort
    /// with workers are unique. GNU libstdc++'s parallel mode splits a
    /// multiway merge the same way (`parallel/multiway_merge.h`,
    /// `multiway_merge_sampling_splitting`; studied, nothing copied).
    fn spill_ranges(&mut self, ranges: usize, out: usize) -> Result<()> {
        let arena = &self.arena;
        let key = |at: usize| record(arena, at).0;
        // The parts, as index ranges.
        let mut parts = Vec::with_capacity(self.parts.len());
        let mut start = 0;
        for &end in &self.parts {
            parts.push((start, end));
            start = end;
        }
        let index = &self.index;
        let mut samples: Vec<usize> = Vec::with_capacity(parts.len() * ranges);
        for &(s, e) in &parts {
            for j in 1..ranges {
                if e > s {
                    samples.push(index[s + (e - s) * j / ranges]);
                }
            }
        }
        samples.sort_unstable_by(|a, b| key(*a).cmp(key(*b)));
        let splitters: Vec<&[u8]> = (1..ranges)
            .map(|k| key(samples[(samples.len() * k / ranges).min(samples.len() - 1)]))
            .collect();
        // For each range, its slice of every part: the records whose keys
        // are at or above the range's splitter and below the next one.
        let cut =
            |p: (usize, usize), k: &[u8]| p.0 + index[p.0..p.1].partition_point(|&at| key(at) < k);
        let mut slices: Vec<Vec<(usize, usize)>> = Vec::with_capacity(ranges);
        for r in 0..ranges {
            slices.push(
                parts
                    .iter()
                    .map(|&p| {
                        let lo = if r == 0 {
                            p.0
                        } else {
                            cut(p, splitters[r - 1])
                        };
                        let hi = if r + 1 == ranges {
                            p.1
                        } else {
                            cut(p, splitters[r])
                        };
                        (lo, hi.max(lo))
                    })
                    .collect(),
            );
        }
        slices.retain(|sl| sl.iter().any(|&(lo, hi)| hi > lo));
        // The write buffers: the single one is freed first, so that the
        // sort never holds more than its share.
        let each = (out / slices.len()).max(BLOCK) / BLOCK * BLOCK;
        self.out = Vec::new();
        self.outs.retain(|b| b.capacity() == each);
        self.outs.truncate(slices.len());
        while self.outs.len() < slices.len() {
            self.outs.push(Vec::with_capacity(each));
        }
        let mut files = Vec::with_capacity(slices.len());
        for _ in 0..slices.len() {
            files.push(self.dir.create()?);
        }
        let bufs = std::mem::take(&mut self.outs);
        let written: Vec<Result<(SpillFile, Vec<u8>)>> = std::thread::scope(|sc| {
            let handles: Vec<_> = slices
                .into_iter()
                .zip(files)
                .zip(bufs)
                .map(|((sl, file), buf)| {
                    sc.spawn(move || -> Result<(SpillFile, Vec<u8>)> {
                        let mut w = SpillWriter::new(file, buf)?;
                        let mut m = PartMerge::of(&sl, arena, index);
                        while let Some(at) = m.next(arena, index) {
                            let (k, v, _) = record(arena, at);
                            write_record(&mut w, k, v)?;
                        }
                        w.finish()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                .collect()
        });
        let mut run = Vec::with_capacity(written.len());
        for w in written {
            // On an error the files written so far are dropped, which
            // removes them.
            let (mut f, buf) = w?;
            f.close();
            run.push(f);
            self.outs.push(buf);
        }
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
        self.runs.push(vec![run]);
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
            let parts = PartMerge::new(&self.parts, &self.arena, &self.index);
            return Ok(Sorted {
                inner: Inner::Memory { parts, last: None },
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
        self.outs = Vec::new();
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
            let inputs: Vec<Vec<SpillFile>> = self.runs.drain(..group).collect();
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
            self.runs.push(vec![run]);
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

/// The merge of the sorted parts of a run's index ([`Sorter::sort_index`]):
/// a binary min-heap of parts by their current key, then part number. One
/// part is read in order with no comparison.
struct PartMerge {
    /// The next position and the end of each part.
    pos: Vec<(usize, usize)>,
    /// The parts with records left, as a min-heap.
    heap: Vec<usize>,
}

impl PartMerge {
    fn new(ends: &[usize], arena: &[u8], index: &[usize]) -> PartMerge {
        let mut ranges = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends {
            ranges.push((start, end));
            start = end;
        }
        PartMerge::of(&ranges, arena, index)
    }

    /// The merge of the sorted index ranges `ranges`.
    fn of(ranges: &[(usize, usize)], arena: &[u8], index: &[usize]) -> PartMerge {
        let mut m = PartMerge {
            pos: ranges.to_vec(),
            heap: Vec::with_capacity(ranges.len()),
        };
        for p in 0..m.pos.len() {
            if m.pos[p].0 < m.pos[p].1 {
                m.heap.push(p);
                m.up(m.heap.len() - 1, arena, index);
            }
        }
        m
    }

    /// Whether part `a`'s current record comes before part `b`'s.
    fn before(&self, a: usize, b: usize, arena: &[u8], index: &[usize]) -> bool {
        let ka = record(arena, index[self.pos[a].0]).0;
        let kb = record(arena, index[self.pos[b].0]).0;
        (ka, a) < (kb, b)
    }

    fn up(&mut self, mut i: usize, arena: &[u8], index: &[usize]) {
        while i > 0 {
            let p = (i - 1) / 2;
            if !self.before(self.heap[i], self.heap[p], arena, index) {
                return;
            }
            self.heap.swap(i, p);
            i = p;
        }
    }

    fn down(&mut self, mut i: usize, arena: &[u8], index: &[usize]) {
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut m = i;
            if l < self.heap.len() && self.before(self.heap[l], self.heap[m], arena, index) {
                m = l;
            }
            if r < self.heap.len() && self.before(self.heap[r], self.heap[m], arena, index) {
                m = r;
            }
            if m == i {
                return;
            }
            self.heap.swap(i, m);
            i = m;
        }
    }

    /// The arena offset of the next record in key order.
    fn next(&mut self, arena: &[u8], index: &[usize]) -> Option<usize> {
        let p = *self.heap.first()?;
        let at = index[self.pos[p].0];
        self.pos[p].0 += 1;
        if self.pos[p].0 == self.pos[p].1 {
            let last = self.heap.pop()?;
            if self.heap.is_empty() {
                return Some(at);
            }
            self.heap[0] = last;
        }
        self.down(0, arena, index);
        Some(at)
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

/// A k-way merge of runs, each run read file after file. Dropping it
/// removes them.
struct Merge {
    readers: Vec<RecordReader>,
    /// The files of each run after the one its reader reads.
    rest: Vec<std::collections::VecDeque<SpillFile>>,
    heap: BinaryHeap<Head>,
    /// The run whose record was returned last; it advances on the next call.
    last: Option<usize>,
    spare: Vec<Vec<u8>>,
}

impl Merge {
    fn open(runs: Vec<Vec<SpillFile>>, buf: usize) -> Result<Merge> {
        let mut m = Merge {
            readers: Vec::with_capacity(runs.len()),
            rest: Vec::with_capacity(runs.len()),
            heap: BinaryHeap::with_capacity(runs.len()),
            last: None,
            spare: Vec::new(),
        };
        for run in runs {
            let mut files: std::collections::VecDeque<SpillFile> = run.into();
            let Some(mut first) = files.pop_front() else {
                continue;
            };
            let i = m.readers.len();
            first.reopen()?;
            m.readers
                .push(RecordReader::new(first, Vec::with_capacity(buf)));
            m.rest.push(files);
            if m.fill(i)? {
                let key = m.readers[i].current().0.to_vec();
                m.heap.push(Head { key, run: i });
            }
        }
        Ok(m)
    }

    /// [`RecordReader::fill`] of run `i`, which goes on to the run's next
    /// file at the end of one, removing the one read.
    fn fill(&mut self, i: usize) -> Result<bool> {
        loop {
            if self.readers[i].fill()? {
                return Ok(true);
            }
            let Some(mut next) = self.rest[i].pop_front() else {
                return Ok(false);
            };
            next.reopen()?;
            let buf = self.readers[i].take_buf();
            // The reader of the file read is replaced, which removes it.
            self.readers[i] = RecordReader::new(next, buf);
        }
    }

    fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        if let Some(run) = self.last.take() {
            self.readers[run].advance();
            if self.fill(run)? {
                let r = &self.readers[run];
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
    /// The arena, read through the merge of its index's parts; `last` is
    /// the offset of the record returned last.
    Memory {
        parts: PartMerge,
        last: Option<usize>,
    },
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
            Inner::Memory { parts, last } => {
                let Some(off) = parts.next(&self.arena, &self.index) else {
                    *last = None;
                    return Ok(None);
                };
                *last = Some(off);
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
            Inner::Memory { last, .. } => last.map(|off| {
                let (k, v, _) = record(&self.arena, off);
                (k, v)
            }),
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

/// A batch of records of a [`Prefetched`] sort, laid out as a run's
/// records are ([`put_record`]), and the reservation of the bytes it holds
/// past the batch size, for a record longer than a batch.
struct Batch {
    buf: Vec<u8>,
    extra: Option<Reservation>,
}

/// A finished sort merged ahead of its reader on a thread of its own
/// ([`Sorted::prefetch`]; rmp #216): the thread fills batches of whole
/// records while the reader uses the previous one, as a pipeline stage. Two
/// batches exist, reserved from the cap when the reader is created; a
/// record longer than a batch grows its batch, the growth reserved first.
/// The batch size is rounded up to one block.
/// Dropping the reader stops the thread, which removes the runs.
pub(crate) struct Prefetched {
    rx: Option<Receiver<Result<Batch>>>,
    back: Option<SyncSender<Batch>>,
    cur: Batch,
    at: usize,
    /// The offset in `cur` of the record returned last.
    last: Option<usize>,
    thread: Option<std::thread::JoinHandle<()>>,
    _reserved: Option<Reservation>,
}

impl Sorted {
    /// Merges the sort ahead of its reader in batches of `batch` bytes
    /// ([`Prefetched`]), reserving the two batches from the cap if
    /// `reserve`, else the caller has charged them. Returns the sort
    /// unchanged, boxed, when the cap cannot hold the two batches or no thread can
    /// be started.
    pub(crate) fn prefetch(
        self,
        engine: &Engine,
        batch: usize,
        reserve: bool,
    ) -> std::result::Result<Prefetched, Box<Sorted>> {
        let batch = batch.max(BLOCK);
        let reserved = if reserve {
            match engine.core().pool.reserve(2 * batch as u64) {
                Ok(r) => Some(r),
                Err(_) => return Err(Box::new(self)),
            }
        } else {
            None
        };
        let (tx, rx) = sync_channel::<Result<Batch>>(1);
        let (back, back_rx) = sync_channel::<Batch>(2);
        let core = engine.core_arc();
        // The sort is handed over once the thread runs, so that it comes
        // back if no thread can be started.
        let (give, take) = sync_channel::<Sorted>(1);
        let started = std::thread::Builder::new()
            .name("lpg-sort-merge".into())
            .spawn(move || {
                let Ok(sorted) = take.recv() else {
                    return;
                };
                merge_ahead(sorted, &core, batch, &tx, &back_rx);
            });
        let Ok(thread) = started else {
            return Err(Box::new(self));
        };
        if let Err(e) = give.send(self) {
            // The thread ended before it took the sort: only a panic does.
            let _ = thread.join();
            return Err(Box::new(e.0));
        }
        Ok(Prefetched {
            rx: Some(rx),
            back: Some(back),
            cur: Batch {
                buf: Vec::new(),
                extra: None,
            },
            at: 0,
            last: None,
            thread: Some(thread),
            _reserved: reserved,
        })
    }
}

/// The loop of a [`Prefetched`] thread: batches of `sorted`'s records to
/// `tx`, the reader's used batches back from `back`.
fn merge_ahead(
    mut sorted: Sorted,
    core: &Arc<super::engine::Core>,
    batch: usize,
    tx: &SyncSender<Result<Batch>>,
    back: &Receiver<Batch>,
) {
    let mut free = vec![
        Batch {
            buf: Vec::with_capacity(batch),
            extra: None,
        },
        Batch {
            buf: Vec::with_capacity(batch),
            extra: None,
        },
    ];
    // Whether the record read last is not in a batch yet.
    let mut carry = false;
    loop {
        let mut b = match free.pop() {
            Some(b) => b,
            None => match back.recv() {
                Ok(b) => b,
                Err(_) => return,
            },
        };
        if b.buf.capacity() > batch {
            // Back to the batch size; the growth's reservation goes with it.
            b.buf = Vec::with_capacity(batch);
            b.extra = None;
        }
        b.buf.clear();
        let mut done = false;
        if carry {
            carry = false;
            if let Ok(Some((k, v))) = sorted.current()
                && let Err(e) = put(&mut b, k, v, core)
            {
                let _ = tx.send(Err(e));
                return;
            }
        }
        loop {
            match sorted.next_record() {
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
                Ok(None) => {
                    done = true;
                    break;
                }
                Ok(Some((k, v))) => {
                    if !b.buf.is_empty() && b.buf.len() + HEAD + k.len() + v.len() > batch {
                        carry = true;
                        break;
                    }
                    if let Err(e) = put(&mut b, k, v, core) {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        }
        if !b.buf.is_empty() && tx.send(Ok(b)).is_err() {
            return;
        }
        if done {
            return;
        }
    }
}

/// Appends a record to `b`, reserving first what it holds past its
/// capacity.
fn put(b: &mut Batch, key: &[u8], value: &[u8], core: &Arc<super::engine::Core>) -> Result<()> {
    let len = HEAD + key.len() + value.len();
    let free = b.buf.capacity() - b.buf.len();
    if free < len {
        let more = len - free;
        let r = core.pool.reserve(more as u64)?;
        match &mut b.extra {
            Some(h) => h.absorb(r),
            None => b.extra = Some(r),
        }
        b.buf.reserve_exact(len);
    }
    put_record(&mut b.buf, key, value);
    Ok(())
}

impl Prefetched {
    /// The next record, or `None` after the last.
    ///
    /// # Errors
    ///
    /// As [`Sorted::next_record`]; [`Error::MemoryLimit`] when a record
    /// longer than a batch does not fit the cap.
    pub(crate) fn next_record(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        if self.at >= self.cur.buf.len() {
            let used = std::mem::replace(
                &mut self.cur,
                Batch {
                    buf: Vec::new(),
                    extra: None,
                },
            );
            if used.buf.capacity() > 0
                && let Some(b) = &self.back
            {
                // Never full: the thread holds the other batch.
                let _ = b.try_send(used);
            }
            self.last = None;
            let got = match &self.rx {
                Some(rx) => rx.recv(),
                None => return Ok(None),
            };
            match got {
                Ok(Ok(b)) => {
                    self.cur = b;
                    self.at = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    // The thread ended: after the last batch, or in a panic,
                    // which must not read as the end of the records.
                    self.rx = None;
                    if let Some(t) = self.thread.take()
                        && let Err(p) = t.join()
                    {
                        std::panic::resume_unwind(p);
                    }
                    return Ok(None);
                }
            }
        }
        let at = self.at;
        let (k, v, len) = record(&self.cur.buf, at);
        self.at += len;
        self.last = Some(at);
        Ok(Some((k, v)))
    }

    /// The record [`Prefetched::next_record`] returned last, again, as
    /// [`Sorted::current`].
    pub(crate) fn current(&self) -> Option<(&[u8], &[u8])> {
        self.last.map(|at| {
            let (k, v, _) = record(&self.cur.buf, at);
            (k, v)
        })
    }
}

impl Drop for Prefetched {
    fn drop(&mut self) {
        // Closing both channels ends the thread at its next send or
        // receive; joining it removes the runs before the drop returns.
        self.rx = None;
        self.back = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The records of a finished sort, read directly or merged ahead
/// ([`Records::new`]).
pub(crate) enum Records {
    Direct(Sorted),
    Ahead(Prefetched),
}

impl Records {
    /// `sorted`, merged ahead in batches of `batch` bytes if `ahead` and
    /// the cap holds them ([`Sorted::prefetch`]), else read directly.
    pub(crate) fn new(sorted: Sorted, engine: &Engine, ahead: bool, batch: usize) -> Records {
        if !ahead {
            return Records::Direct(sorted);
        }
        match sorted.prefetch(engine, batch, true) {
            Ok(p) => Records::Ahead(p),
            Err(s) => Records::Direct(*s),
        }
    }

    /// The next record, or `None` after the last.
    ///
    /// # Errors
    ///
    /// As [`Sorted::next_record`] and [`Prefetched::next_record`].
    pub(crate) fn next_record(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        match self {
            Records::Direct(s) => s.next_record(),
            Records::Ahead(p) => p.next_record(),
        }
    }

    /// The record returned last, again ([`Sorted::current`]).
    ///
    /// # Errors
    ///
    /// None; the signature matches [`Records::next_record`].
    pub(crate) fn current(&self) -> Result<Option<(&[u8], &[u8])>> {
        match self {
            Records::Direct(s) => s.current(),
            Records::Ahead(p) => Ok(p.current()),
        }
    }
}

#[cfg(test)]
mod tests;
