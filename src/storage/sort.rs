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
//!   than the arena is written as a run of its own. The sort of an index
//!   whose records hold a key above 1 024 bytes calls [`Budget::walked`]
//!   with the bytes its comparisons read (rmp #417).
//! - **Merge.** If everything fit in memory, the arena is returned in index
//!   order and no file is written. Otherwise runs are combined by a k-way
//!   merge on a tree of losers ([`Losers`]), which compares the runs'
//!   current keys in place in their read buffers. Each open run needs one
//!   read buffer, which holds the longest record and one block, and is
//!   charged besides for a merge entry of the longest key's length (the
//!   key copy of the binary heap the merge used before rmp #241, kept in
//!   the accounting so that fan-in and buffer sizes did not change). If
//!   the budget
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
//! parts (at most the worker pool's threads), each part in place as a
//! task of the process-wide worker pool ([`crate::workers`]; rmp #241:
//! no thread per sort), and merges the sorted
//! parts as [`Sorted`] returns an in-memory sort, or, for a run it
//! spills, writes the run in key ranges, each range merged from its slice
//! of every part and written to its own file by a task of its own
//! ([`Sorter::spill_ranges`]); a merge reads such a run's files one after
//! the other. No memory beyond the index and the run's write buffer is
//! used. DuckDB sorts each thread's run
//! without a lock and merges the runs afterwards (R-DUCKDB @ `7d751a9`
//! `src/common/sort/sort.cpp:269-352`, `TryFinishSink` and `Combine`);
//! here the parts are one run's. Keys are unique in every sort that sets
//! workers, so the output does not depend on the number of parts. A
//! finished sort can also be merged ahead of its reader by tasks of the
//! pool ([`Sorted::prefetch`]). Without the pool (its threads could not
//! start) a sort runs on the calling thread.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::path::Path;
// `std` channels, not the `crate::sync` facade: no model checker runs the
// merge tasks of [`Prefetched`].
use std::sync::mpsc::{Receiver, Sender, channel};

use crate::sync::{Arc, Weak};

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

#[cfg(test)]
std::thread_local! {
    /// The most parts a sort on this thread sorted its index in since the
    /// last [`take_parts`] (tests: the projection build's worker probe).
    static PARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The most parts a sort on this thread sorted its index in since the
/// last call, which resets it (tests).
#[cfg(test)]
pub(crate) fn take_parts() -> usize {
    PARTS.with(|p| p.replace(0))
}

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
/// Bytes per index entry ([`Entry`]).
const INDEX_ENTRY: usize = std::mem::size_of::<Entry>();

/// An index entry of a run: the first 16 bytes of the record's key as two
/// big-endian words, zero-padded, and the record's offset in the arena.
///
/// PERF (rmp #241 round 2): the sort compared keys through their offsets
/// in the arena, a load from a buffer of up to the sort's whole memory
/// for every comparison (`Sorter::sort_index` 26.1 % and `part_gt` 9 to
/// 16 % of the projection build, FINDING 2235). With the key's first 16
/// bytes in the entry, keys that differ there, every key of the
/// projection's sorts (9 and 16 bytes), compare without touching the
/// arena; equal prefixes fall back to the whole keys. This is the
/// abbreviated key of PostgreSQL's sorts and of Apache Arrow's byte-array
/// sort, which sorts `(index, 4-byte big-endian prefix, length)` and
/// compares the values only when the prefixes tie (arrow-rs @ `84c8e82`
/// `arrow-ord/src/sort.rs:341-412` `sort_bytes`; Apache-2.0, pattern
/// adapted, no code copied), widened to 16 bytes so that the
/// projection's keys never tie.
#[derive(Debug, Clone, Copy)]
struct Entry {
    hi: u64,
    lo: u64,
    at: usize,
}

impl Entry {
    /// The entry of `key` at offset `at`.
    #[inline]
    fn new(key: &[u8], at: usize) -> Entry {
        let mut w = [0u8; 16];
        let n = key.len().min(16);
        w[..n].copy_from_slice(&key[..n]);
        let (a, b) = w.split_at(8);
        Entry {
            hi: u64::from_be_bytes(a.try_into().expect("8 bytes")),
            lo: u64::from_be_bytes(b.try_into().expect("8 bytes")),
            at,
        }
    }

    /// The order of two entries' keys: by the padded prefixes, whose
    /// order is the keys' wherever they differ (a key that ends inside
    /// the prefix is padded with zeros, and is a prefix of the other key
    /// where they differ), else by the whole keys in `arena`.
    #[inline]
    fn cmp(&self, other: &Entry, arena: &[u8]) -> Ordering {
        (self.hi, self.lo)
            .cmp(&(other.hi, other.lo))
            .then_with(|| key_cmp(record(arena, self.at).0, record(arena, other.at).0))
    }
}

/// The longest key of a run that the standard library's sort orders alone
/// ([`Sorter::sort_index`]): the longest of an index build or a fast load.
const LONG_KEY: usize = MAX_KEY;

/// The least bytes a comparison counts for in [`Budget::walked`].
const LEAST_COMPARED: usize = 16;

/// Whether the key of `x` comes after the key of `y`, whose prefixes tie,
/// once `b` was told of the bytes the comparison may read.
fn after<B: Budget>(
    x: Entry,
    y: Entry,
    arena: &[u8],
    b: &mut B,
) -> std::result::Result<bool, B::Error> {
    let (x, y) = (record(arena, x.at).0, record(arena, y.at).0);
    b.walked(x.len().min(y.len()).max(LEAST_COMPARED) as u64)?;
    Ok(key_cmp(x, y).is_gt())
}

/// Sorts `v`, entries of equal prefixes, by key: a heapsort (Knuth, TAOCP
/// vol. 3, 2nd ed., 5.2.3, Algorithm H), which can stop at any comparison
/// and needs no memory. A comparator given to the standard library's sort
/// cannot return an error, and that sort may panic on an order that
/// changes while it runs.
///
/// # Errors
///
/// The status check's, from [`Budget::walked`]; `v` then holds the same
/// entries in no particular order.
fn sort_tied<B: Budget>(
    v: &mut [Entry],
    arena: &[u8],
    b: &mut B,
) -> std::result::Result<(), B::Error> {
    for i in (0..v.len() / 2).rev() {
        sift_down(v, i, arena, b)?;
    }
    for end in (1..v.len()).rev() {
        v.swap(0, end);
        sift_down(&mut v[..end], 0, arena, b)?;
    }
    Ok(())
}

/// Moves the entry at `at` of the heap `v`, largest key first, down to its
/// place.
fn sift_down<B: Budget>(
    v: &mut [Entry],
    mut at: usize,
    arena: &[u8],
    b: &mut B,
) -> std::result::Result<(), B::Error> {
    loop {
        let mut child = 2 * at + 1;
        if child >= v.len() {
            return Ok(());
        }
        if child + 1 < v.len() && after(v[child + 1], v[child], arena, b)? {
            child += 1;
        }
        if !after(v[child], v[at], arena, b)? {
            return Ok(());
        }
        v.swap(at, child);
        at = child;
    }
}

/// Memory charged for one merge entry besides a key of the longest key's
/// length (module documentation, Merge).
const HEAP_EXTRA: usize = 64;
/// Largest write buffer of a run.
const MAX_OUT: usize = 1 << 20;
/// Most runs one merge opens, and so most files a sort holds open (rmp
/// #142): SQLite merges at most 16 (`SORTER_MAX_MERGE_COUNT`), Lucene 10
/// (`OfflineSorter.MAX_TEMPFILES`), PostgreSQL 500 (`MAXORDER`) through
/// virtual descriptors; a fast load reads two sorts at once while a third
/// may merge, well within a soft limit of 1 024 descriptors.
pub(crate) const MAX_FAN_IN: usize = 64;

/// The buffers of a sort holding `m` bytes whose records take `rec`
/// bytes of arena on average: the run writer's buffer, an eighth in whole
/// blocks of at most 1 MiB; the index, one entry per `INDEX_ENTRY + rec`
/// bytes of the rest (records smaller than `rec` end a run when the
/// index is full, larger ones when the arena is); the arena, what
/// remains. Returns the writer's bytes, the index entries and the arena's
/// bytes.
fn split(m: usize, rec: usize) -> (usize, usize, usize) {
    let out = (m / 8).min(MAX_OUT) / BLOCK * BLOCK;
    let rest = m - out;
    let index = rest / (INDEX_ENTRY + rec.max(1));
    (out, index, rest - index * INDEX_ENTRY)
}

/// The average arena bytes per record a sort's buffers are first split
/// for, until a run shows its records' average ([`Sorter::rebalance`]):
/// between the projection's records (25 to 49 bytes with their headers)
/// and an index build's (rmp #241 round 2; before the entries held key
/// prefixes, a quarter of the buffers held 8-byte entries).
const DEFAULT_RECORD: usize = 40;

/// The byte-wise order of two keys, as `a.cmp(b)` (lexicographic, a
/// prefix first).
///
/// PERF (rmp #241): every comparison of the sort's quicksort and merges
/// called `memcmp` (`__memcmp_avx2_movbe` 8.6 % self of the projection
/// build at `concurrency` 1, FINDING on #241), for keys of 9 and 16 bytes
/// (the projection's sorts). Keys whose shorter one holds at most 16
/// bytes are compared inline, 8 bytes at a time as big-endian words,
/// whose integer order is the byte order; longer keys still go to
/// `memcmp`.
#[inline]
fn key_cmp(a: &[u8], b: &[u8]) -> Ordering {
    if a.len().min(b.len()) > 16 {
        return a.cmp(b);
    }
    let (mut a, mut b) = (a, b);
    while let (Some((x, ra)), Some((y, rb))) =
        (a.split_first_chunk::<8>(), b.split_first_chunk::<8>())
    {
        let (x, y) = (u64::from_be_bytes(*x), u64::from_be_bytes(*y));
        if x != y {
            return x.cmp(&y);
        }
        (a, b) = (ra, rb);
    }
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return x.cmp(y);
        }
    }
    a.len().cmp(&b.len())
}

/// A tree of losers over `n` sources (Knuth, TAOCP vol. 3, 2nd ed.,
/// section 5.4.1, "tree of losers"): node 0 holds the winner, the
/// smallest source; node `j` in `1..n` the loser of the match played
/// there. Source `i` enters the tree at node `(n + i) / 2`, so a tree of
/// any `n` needs only `n` nodes. Replacing the winner replays the matches
/// on its path to the root, one comparison per level. The merges compare
/// the sources' records where they lie, so no key is copied per record,
/// as the entries of the binary heap the merges used before rmp #241
/// were.
///
/// Ported from Apache DataFusion
/// (`datafusion/physical-plan/src/sorts/merge.rs` @ `73e0f8c`,
/// `init_loser_tree`, `update_loser_tree`, `lt_leaf_node_index`;
/// Apache-2.0, Copyright The Apache Software Foundation), without its
/// round-robin tie breaker: ties go to the lower source, as the order of
/// the merges here requires.
struct Losers {
    tree: Vec<usize>,
}

impl Losers {
    /// The tree of sources `0..n`; `gt(a, b)` is whether source `a`'s
    /// current record comes after source `b`'s (an exhausted source after
    /// every other).
    fn new(n: usize, mut gt: impl FnMut(usize, usize) -> bool) -> Losers {
        let mut tree = vec![usize::MAX; n];
        for i in 0..n {
            let mut winner = i;
            let mut node = (n + i) / 2;
            while node != 0 && tree[node] != usize::MAX {
                let challenger = tree[node];
                if gt(winner, challenger) {
                    tree[node] = winner;
                    winner = challenger;
                }
                node /= 2;
            }
            tree[node] = winner;
        }
        Losers { tree }
    }

    /// The source whose current record comes first; `None` without
    /// sources.
    fn winner(&self) -> Option<usize> {
        self.tree.first().copied()
    }

    /// Restores the tree after the winner's current record changed.
    fn replay(&mut self, mut gt: impl FnMut(usize, usize) -> bool) {
        let n = self.tree.len();
        let Some(&first) = self.tree.first() else {
            return;
        };
        let mut winner = first;
        let mut node = (n + winner) / 2;
        while node != 0 {
            let challenger = self.tree[node];
            if gt(winner, challenger) {
                self.tree[node] = winner;
                winner = challenger;
            }
            node /= 2;
        }
        self.tree[0] = winner;
    }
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
    index: Vec<Entry>,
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
    /// The task budget the index parts and range writers of a run take
    /// their tasks from ([`Sorter::set_workers`], [`Sorter::set_tasks`]).
    tasks: Option<crate::workers::Tasks>,
    /// The arena bytes per record the buffers are split for ([`split`]).
    rec: usize,
    /// Whether `first` comes from [`Sorter::expect`]: the first sizing
    /// asks for it, halving on refusal, instead of growing by doubling.
    hinted: bool,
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
        let mut s = Sorter::fixed(self.spill_dir(SORT_KIND), &self.core().pool, memory)?;
        s.own = s.own.map(|b| b.of(self));
        Ok(s)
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
            tasks: None,
            rec: DEFAULT_RECORD,
            hinted: false,
            parts: Vec::new(),
        }
    }

    /// Sorts each run's index in up to `workers` parts (at most the
    /// pool's threads), the calling thread and pool tasks sorting them
    /// (module documentation). Only for sorts whose keys are unique: the
    /// order of equal keys would depend on the parts.
    pub(crate) fn set_workers(&mut self, workers: usize) {
        self.tasks =
            (workers > 1).then(|| crate::workers::Tasks::new(crate::workers::cap(workers)));
    }

    /// Sorts each run's index in up to `tasks.limit()` parts, the tasks
    /// taken from `tasks`, a budget other stages share (rmp #241 DECISION
    /// 2231); as [`Sorter::set_workers`] otherwise.
    pub(crate) fn set_tasks(&mut self, tasks: crate::workers::Tasks) {
        self.tasks = Some(tasks);
    }

    /// Declares the input: about `records` records of `bytes` bytes in all
    /// (headers included). The first sizing then asks the budget for the
    /// memory that holds them, at most its grant, halving on refusal, and
    /// the buffers are allocated once (rmp #241 round 2: the arena's
    /// growth by doubling, each step a `realloc` copy, was 7.2 % of the
    /// serial projection build, FINDING 2235). A sort that owns its budget
    /// is sized from it already.
    pub(crate) fn expect(&mut self, records: u64, bytes: u64) {
        if self.own.is_some() || records == 0 {
            return;
        }
        let rec = usize::try_from(bytes / records)
            .unwrap_or(usize::MAX)
            .max(1);
        let (Ok(records), Ok(bytes)) = (usize::try_from(records), usize::try_from(bytes)) else {
            return;
        };
        let rest = records
            .saturating_mul(INDEX_ENTRY)
            .saturating_add(bytes)
            .saturating_add(rec);
        let mut m = rest
            .saturating_add((rest / 7).min(MAX_OUT))
            .saturating_add(BLOCK);
        while m < usize::MAX / 2 && {
            let (_, index, arena) = split(m, rec);
            index < records || arena < bytes
        } {
            m = m.saturating_add(m / 16 + BLOCK);
        }
        self.rec = rec;
        self.first = (m as u64).max(MIN_MEMORY);
        self.hinted = true;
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
    /// without a budget of its own; [`Error::Stopped`] once the request
    /// the sort works for is stopped.
    pub(crate) fn push(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut own = self
            .own
            .take()
            .ok_or(Error::InvalidArgument("a sort without a budget of its own"))?;
        let r = own.tick().and_then(|()| self.push_in(key, value, &mut own));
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
    /// the 64 KiB minimum, and its status check's.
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
            self.spill(b)?;
            if !self.fits(len) {
                self.write_alone(key, value)?;
                self.note(key, len);
                return Ok(());
            }
        }
        self.index.push(Entry::new(key, self.arena.len()));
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
                let mut first = self.first as usize;
                if self.hinted {
                    // The declared input's memory, as much of it as the
                    // budget grants (`Sorter::expect`).
                    self.hinted = false;
                    while first > MIN_MEMORY as usize {
                        let need = self.charge_for(first);
                        if need == 0 || b.try_grow(need)? {
                            self.granted += need;
                            break;
                        }
                        first = (first / 2).max(MIN_MEMORY as usize);
                    }
                }
                let need = self.charge_for(first);
                if need > 0 {
                    grow(b, need)?;
                    self.granted += need;
                }
                self.resize(first);
                continue;
            }
            if let Some(avg) = self.arena.len().checked_div(self.index.len()) {
                self.rec = avg.max(1);
            }
            let mut target = 2 * g;
            while split(target, self.rec).2 < len {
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
        let (_, index, arena) = split(m, self.rec);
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
        let (out, _, _) = split(self.memory as usize, self.rec);
        let out = out.max(BLOCK);
        if self.out.capacity() < out {
            // Freed before the larger one is allocated.
            self.out = Vec::new();
            self.out = Vec::with_capacity(out);
        }
        std::mem::take(&mut self.out)
    }

    /// Sorts the index of the arena by key, in [`Sorter::parts`] parts of
    /// at least [`MIN_PART`] records, the calling thread and as many pool
    /// tasks as the task budget grants now sorting them
    /// ([`crate::workers::run_shared`]); [`Sorter::parts`] then holds the
    /// end of each part.
    ///
    /// A run that may hold a key above [`LONG_KEY`] is one part, sorted
    /// first by the prefixes in the entries, then, where they tie, by the
    /// whole keys, each comparison counted in [`Budget::walked`] by the
    /// bytes it may read (rmp #417): a stop does not wait for the rest of
    /// the sort. PostgreSQL's sort is interruptible alike
    /// (`ST_CHECK_FOR_INTERRUPTS`, R-PG @ `0fd30e2`
    /// `src/include/lib/sort_template.h:311-333`, defined by
    /// `src/backend/utils/sort/tuplesort.c:493`), by comparisons.
    ///
    /// PERF: a sort without such a key pays one test per run; its
    /// comparisons count nothing.
    ///
    /// # Errors
    ///
    /// The status check's, from [`Budget::walked`].
    fn sort_index<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        let arena = &self.arena;
        let index = &mut self.index;
        let n = index.len();
        if self.longest_key > LONG_KEY {
            index.sort_unstable_by_key(|e| (e.hi, e.lo));
            for tied in index.chunk_by_mut(|x, y| (x.hi, x.lo) == (y.hi, y.lo)) {
                sort_tied(tied, arena, b)?;
            }
            self.parts.clear();
            if n > 0 {
                self.parts.push(n);
            }
            return Ok(());
        }
        let parts = match &self.tasks {
            Some(t) => t.limit().min(n / MIN_PART).max(1),
            None => 1,
        };
        let size = n.div_ceil(parts).max(1);
        let by_key = |a: &Entry, b: &Entry| a.cmp(b, arena);
        #[cfg(test)]
        PARTS.with(|p| p.set(p.get().max(parts)));
        if parts > 1 {
            // PERF: the parts sort in place, on this thread and as tasks
            // of the worker pool (rmp #241: no thread per run); the merge
            // that reads them needs no buffer (module documentation).
            let slots: Vec<std::sync::Mutex<Option<&mut [Entry]>>> = index
                .chunks_mut(size)
                .map(|c| std::sync::Mutex::new(Some(c)))
                .collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            crate::workers::run_shared(slots.len(), self.tasks.as_ref(), |_| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(slot) = slots.get(i) else {
                        return;
                    };
                    let part = slot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    if let Some(part) = part {
                        part.sort_unstable_by(by_key);
                    }
                }
            });
        } else {
            index.sort_unstable_by(by_key);
        }
        self.parts.clear();
        let mut end = 0;
        while end < n {
            end = (end + size).min(n);
            self.parts.push(end);
        }
        Ok(())
    }

    /// Sorts the arena's index ([`Sorter::sort_index`]) and writes it as a
    /// new run ([`Sorter::write_run`]).
    ///
    /// # Errors
    ///
    /// As both.
    fn spill<B: Budget>(&mut self, b: &mut B) -> std::result::Result<(), B::Error> {
        if self.index.is_empty() {
            return Ok(());
        }
        self.sort_index(b)?;
        Ok(self.write_run()?)
    }

    /// Writes the arena, whose index is sorted, as a new run: in key ranges,
    /// one file per range written by a pool task of its own, when the index
    /// was sorted in several parts and the write buffer holds a block per
    /// range ([`Sorter::spill_ranges`]); else as one file.
    fn write_run(&mut self) -> Result<()> {
        let (out, _, _) = split(self.memory as usize, self.rec);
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
        self.rebalance();
        Ok(())
    }

    /// Empties the arena and the index after a run was written, and splits
    /// the buffers again for the run's average record when it differs from
    /// the split's by more than a quarter ([`split`]): the buffers of a
    /// sort that owns its budget are sized once, from its first record.
    /// The old buffers are freed before the new ones are allocated, within
    /// the same memory.
    fn rebalance(&mut self) {
        let avg = self.arena.len().checked_div(self.index.len());
        self.arena.clear();
        self.index.clear();
        let Some(avg) = avg.map(|a| a.max(1)) else {
            return;
        };
        if 4 * avg >= 3 * self.rec && 3 * avg <= 4 * self.rec {
            return;
        }
        self.rec = avg;
        let (_, index, arena) = split(self.memory as usize, avg);
        self.arena = Vec::new();
        self.index = Vec::new();
        self.arena.reserve_exact(arena);
        self.index.reserve_exact(index);
    }

    /// [`Sorter::write_run`] in `ranges` key ranges (rmp #216, #219): the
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
        // The parts, as index ranges.
        let mut parts = Vec::with_capacity(self.parts.len());
        let mut start = 0;
        for &end in &self.parts {
            parts.push((start, end));
            start = end;
        }
        let index = &self.index;
        let mut samples: Vec<Entry> = Vec::with_capacity(parts.len() * ranges);
        for &(s, e) in &parts {
            for j in 1..ranges {
                if e > s {
                    samples.push(index[s + (e - s) * j / ranges]);
                }
            }
        }
        samples.sort_unstable_by(|a, b| a.cmp(b, arena));
        let splitters: Vec<Entry> = (1..ranges)
            .map(|k| samples[(samples.len() * k / ranges).min(samples.len() - 1)])
            .collect();
        // For each range, its slice of every part: the records whose keys
        // are at or above the range's splitter and below the next one.
        let cut = |p: (usize, usize), k: &Entry| {
            p.0 + index[p.0..p.1].partition_point(|e| e.cmp(k, arena).is_lt())
        };
        let mut slices: Vec<Vec<(usize, usize)>> = Vec::with_capacity(ranges);
        for r in 0..ranges {
            slices.push(
                parts
                    .iter()
                    .map(|&p| {
                        let lo = if r == 0 {
                            p.0
                        } else {
                            cut(p, &splitters[r - 1])
                        };
                        let hi = if r + 1 == ranges {
                            p.1
                        } else {
                            cut(p, &splitters[r])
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
        let write = |sl: Vec<(usize, usize)>,
                     file: SpillFile,
                     buf: Vec<u8>|
         -> Result<(SpillFile, Vec<u8>)> {
            let mut w = SpillWriter::new(file, buf)?;
            let mut m = PartMerge::of(&sl, arena, index);
            while let Some(at) = m.next(arena, index) {
                let (k, v, _) = record(arena, at);
                write_record(&mut w, k, v)?;
            }
            w.finish()
        };
        // Each range: its job, then its result. The calling thread and
        // as many pool tasks as the budget grants now take the ranges in
        // order ([`crate::workers::run_shared`]).
        type Job = (Vec<(usize, usize)>, SpillFile, Vec<u8>);
        let jobs: Vec<std::sync::Mutex<(Option<Job>, Option<Written>)>> = slices
            .into_iter()
            .zip(files)
            .zip(bufs)
            .map(|((sl, file), buf)| std::sync::Mutex::new((Some((sl, file, buf)), None)))
            .collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        crate::workers::run_shared(jobs.len(), self.tasks.as_ref(), |_| {
            loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(slot) = jobs.get(i) else {
                    return;
                };
                let job = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
                    .take();
                if let Some((sl, file, buf)) = job {
                    let r = write(sl, file, buf);
                    slot.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .1 = Some(r);
                }
            }
        });
        let mut run = Vec::with_capacity(jobs.len());
        // Every worker ended before `run_shared` returned: a result is
        // missing only if its writer panicked, and the panic was resumed.
        for w in jobs.into_iter().filter_map(|m| {
            m.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .1
        }) {
            // On an error the files written so far are dropped, which
            // removes them.
            let (mut f, buf) = w?;
            f.close();
            run.push(f);
            self.outs.push(buf);
        }
        self.runs.push(run);
        self.rebalance();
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
    pub(crate) fn finish_in<B: Budget>(self, b: &mut B) -> std::result::Result<Sorted, B::Error> {
        self.finish_within(u64::MAX, b)
    }

    /// As [`Sorter::finish_in`], but a sort that was granted more than `most`
    /// bytes writes its records out and then holds no more than them, or than
    /// the two read buffers of its longest record: the caller takes back what
    /// it granted past [`Sorted::granted`] (rmp #662).
    ///
    /// # Errors
    ///
    /// As [`Sorter::finish_in`].
    pub(crate) fn finish_within<B: Budget>(
        mut self,
        most: u64,
        b: &mut B,
    ) -> std::result::Result<Sorted, B::Error> {
        if self.runs.is_empty() && self.granted <= most {
            self.sort_index(b)?;
            let parts = PartMerge::new(&self.parts, &self.arena, &self.index);
            return Ok(Sorted {
                inner: Inner::Memory { parts, last: None },
                arena: self.arena,
                index: self.index,
                own: None,
                granted: self.granted,
                records: self.records,
                read: 0,
            });
        }
        self.spill(b)?;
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
        self.granted = self.granted.min(most.max(least as u64));
        if (self.granted as usize) < least {
            grow(b, (least - self.granted as usize) as u64)?;
            self.granted = least as u64;
        }
        let memory = self.granted as usize;
        let fan_in = ((memory - heap) / per_run).min(MAX_FAN_IN);
        // Earlier passes keep an output buffer, and their output file
        // counts against the fan-in, so they open fewer runs.
        while self.runs.len() > fan_in {
            let out = split(memory, self.rec)
                .0
                .max(BLOCK)
                .min(memory - 2 * per_run - heap)
                / BLOCK
                * BLOCK;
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
                let bytes = (k.len() + v.len()) as u64;
                b.tick()?;
                b.walked(bytes)?;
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
            granted: self.granted,
            records: self.records,
            read: 0,
        })
    }
}

/// The merge of the sorted parts of a run's index ([`Sorter::sort_index`])
/// on a tree of losers ([`Losers`]) of parts by their current key, then
/// part number. One part is read in order with no comparison.
struct PartMerge {
    /// The next position and the end of each part.
    pos: Vec<(usize, usize)>,
    tree: Losers,
}

impl PartMerge {
    fn new(ends: &[usize], arena: &[u8], index: &[Entry]) -> PartMerge {
        let mut ranges = Vec::with_capacity(ends.len());
        let mut start = 0;
        for &end in ends {
            ranges.push((start, end));
            start = end;
        }
        PartMerge::of(&ranges, arena, index)
    }

    /// The merge of the sorted index ranges `ranges`.
    fn of(ranges: &[(usize, usize)], arena: &[u8], index: &[Entry]) -> PartMerge {
        let pos = ranges.to_vec();
        let tree = Losers::new(pos.len(), |a, b| part_gt(&pos, a, b, arena, index));
        PartMerge { pos, tree }
    }

    /// The arena offset of the next record in key order.
    fn next(&mut self, arena: &[u8], index: &[Entry]) -> Option<usize> {
        let p = self.tree.winner()?;
        let (at, end) = self.pos[p];
        if at == end {
            return None;
        }
        self.pos[p].0 += 1;
        let pos = &self.pos;
        self.tree.replay(|a, b| part_gt(pos, a, b, arena, index));
        Some(index[at].at)
    }
}

/// Whether part `a`'s current record comes after part `b`'s: by key, then
/// part number; an exhausted part after every other.
#[inline]
fn part_gt(pos: &[(usize, usize)], a: usize, b: usize, arena: &[u8], index: &[Entry]) -> bool {
    let ((pa, ea), (pb, eb)) = (pos[a], pos[b]);
    if pa == ea {
        return true;
    }
    if pb == eb {
        return false;
    }
    // PERF: the entries' key prefixes decide without a load from the
    // arena unless they tie ([`Entry`]).
    index[pa].cmp(&index[pb], arena).then(a.cmp(&b)).is_gt()
}

/// A k-way merge of runs, each run read file after file, on a tree of
/// losers ([`Losers`]) that compares the runs' current keys in their read
/// buffers. Dropping it removes the runs.
struct Merge {
    readers: Vec<RecordReader>,
    /// The files of each run after the one its reader reads.
    rest: Vec<std::collections::VecDeque<SpillFile>>,
    /// Whether each run has no record left.
    done: Vec<bool>,
    tree: Losers,
    /// The run whose record was returned last; it advances on the next call.
    last: Option<usize>,
}

/// Whether run `a`'s current record comes after run `b`'s: by key, then
/// run number, as the binary heap the merge used before rmp #241 ordered
/// them; an exhausted run after every other.
#[inline]
fn run_gt(readers: &[RecordReader], done: &[bool], a: usize, b: usize) -> bool {
    if done[a] {
        return true;
    }
    if done[b] {
        return false;
    }
    key_cmp(readers[a].current().0, readers[b].current().0)
        .then(a.cmp(&b))
        .is_gt()
}

impl Merge {
    fn open(runs: Vec<Vec<SpillFile>>, buf: usize) -> Result<Merge> {
        let mut m = Merge {
            readers: Vec::with_capacity(runs.len()),
            rest: Vec::with_capacity(runs.len()),
            done: Vec::with_capacity(runs.len()),
            tree: Losers { tree: Vec::new() },
            last: None,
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
            let more = m.fill(i)?;
            m.done.push(!more);
        }
        let (readers, done) = (&m.readers, &m.done);
        m.tree = Losers::new(readers.len(), |a, b| run_gt(readers, done, a, b));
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
            if !self.fill(run)? {
                self.done[run] = true;
            }
            let (readers, done) = (&self.readers, &self.done);
            self.tree.replay(|a, b| run_gt(readers, done, a, b));
        }
        let Some(run) = self.tree.winner() else {
            return Ok(None);
        };
        if self.done[run] {
            return Ok(None);
        }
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
    index: Vec<Entry>,
    /// The budget of a sort that owned one, released when this is dropped.
    own: Option<Fixed>,
    /// The bytes of the budget that its buffers are sized from.
    granted: u64,
    records: u64,
    /// The calls of [`Sorted::next_record`].
    read: u64,
}

impl Sorted {
    /// Records sorted.
    pub(crate) fn len(&self) -> u64 {
        self.records
    }

    /// The bytes of the caller's budget that it still needs.
    pub(crate) fn granted(&self) -> u64 {
        self.granted
    }

    /// Whether [`Sorted::next_record`] has returned the last record.
    pub(crate) fn ended(&self) -> bool {
        self.read >= self.records
    }

    /// The next record, or `None` after the last.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if a run cannot be read, including an `InvalidData`
    /// error for a block that fails its CRC-32C.
    pub(crate) fn next_record(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        self.read = self.read.saturating_add(1);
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

/// A range file of a spilled run and its write buffer, or the error that
/// stopped its writer ([`Sorter::spill_ranges`]).
type Written = Result<(SpillFile, Vec<u8>)>;

/// A batch of records of a [`Prefetched`] sort, laid out as a run's
/// records are ([`put_record`]), and the reservation of the bytes it holds
/// past the batch size, for a record longer than a batch.
struct Batch {
    buf: Vec<u8>,
    extra: Option<Reservation>,
}

/// A finished sort merged ahead of its reader by tasks of the worker pool
/// ([`Sorted::prefetch`]; rmp #216, #241): a task fills batches of whole
/// records while the reader uses the previous one, as a pipeline stage.
/// Two batches exist, reserved from the cap when the reader is created; a
/// record longer than a batch grows its batch, the growth reserved first.
/// The batch size is rounded up to one block. A task fills the free
/// batches and ends when none is free, never waiting for the reader
/// ([`crate::workers`]); the reader starts the next task when it hands a
/// batch back. Dropping the reader waits for a running task to end and
/// then drops the sort, which removes the runs.
///
/// A task holds the engine's core only inside [`put`], while it reserves
/// memory, so none holds it once the reader is dropped. The owner of the
/// reader, a load or the build of a projection, drops it before it returns,
/// and the database's `close` waits for that operation or transaction: no
/// task outlives `close` with the core and its `LOCK` (rmp #413).
pub(crate) struct Prefetched {
    ahead: Arc<Ahead>,
    pool: &'static rayon_core::ThreadPool,
    /// The budget a merge task takes a token of; `None`: no budget.
    tasks: Option<crate::workers::Tasks>,
    /// Weak: the reader itself does not keep the database's files open
    /// ([`super::spill::SpillDir`]).
    core: Weak<super::engine::Core>,
    batch: usize,
    tx: Sender<Filled>,
    rx: Receiver<Filled>,
    /// The merge has ended: after the last batch, or with an error.
    ended: bool,
    cur: Batch,
    at: usize,
    /// The offset in `cur` of the record returned last.
    last: Option<usize>,
    _reserved: Option<Reservation>,
}

/// The merge of a [`Prefetched`] sort, shared with its task.
struct Ahead {
    state: std::sync::Mutex<AheadState>,
    /// Signalled when a task ends.
    idle: std::sync::Condvar,
}

struct AheadState {
    /// The sort; out of the state while a task fills a batch.
    sorted: Option<Sorted>,
    /// Batches the reader has handed back.
    free: Vec<Batch>,
    /// Whether the record read last is not in a batch yet.
    carry: bool,
    /// The merge has ended.
    done: bool,
    /// The reader is gone.
    stop: bool,
    /// A task is running or queued.
    running: bool,
}

/// What a task sends the reader.
enum Filled {
    Batch(Batch),
    Failed(Error),
    Panicked(Box<dyn std::any::Any + Send>),
    End,
}

impl Ahead {
    fn lock(&self) -> std::sync::MutexGuard<'_, AheadState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Sorted {
    /// Merges the sort ahead of its reader in batches of `batch` bytes
    /// ([`Prefetched`]), reserving the two batches from the cap if
    /// `reserve`, else the caller has charged them; each merge task takes
    /// a token of `tasks` when given (rmp #241 DECISION 2231), and when
    /// none is free the reader fills its next batch itself. Returns the
    /// sort unchanged, boxed, when the cap cannot hold the two batches or
    /// the worker pool cannot start.
    pub(crate) fn prefetch(
        self,
        engine: &Engine,
        batch: usize,
        reserve: bool,
        tasks: Option<&crate::workers::Tasks>,
    ) -> std::result::Result<Prefetched, Box<Sorted>> {
        let batch = batch.max(BLOCK);
        let Some(pool) = crate::workers::pool() else {
            return Err(Box::new(self));
        };
        let reserved = if reserve {
            match engine.core().pool.reserve(2 * batch as u64) {
                Ok(r) => Some(r),
                Err(_) => return Err(Box::new(self)),
            }
        } else {
            None
        };
        let empty = || Batch {
            buf: Vec::with_capacity(batch),
            extra: None,
        };
        let ahead = Arc::new(Ahead {
            state: std::sync::Mutex::new(AheadState {
                sorted: Some(self),
                free: vec![empty(), empty()],
                carry: false,
                done: false,
                stop: false,
                running: false,
            }),
            idle: std::sync::Condvar::new(),
        });
        let (tx, rx) = channel::<Filled>();
        let p = Prefetched {
            ahead,
            pool,
            tasks: tasks.cloned(),
            core: Arc::downgrade(&engine.core_arc()),
            batch,
            tx,
            rx,
            ended: false,
            cur: Batch {
                buf: Vec::new(),
                extra: None,
            },
            at: 0,
            last: None,
            _reserved: reserved,
        };
        if let Some(token) = p.token() {
            p.ahead.lock().running = true;
            p.start(token);
        }
        Ok(p)
    }
}

impl Prefetched {
    /// A token for a merge task: `Some(None)` without a budget, `None`
    /// when the budget has none free.
    fn token(&self) -> Option<Option<crate::workers::Token>> {
        match &self.tasks {
            None => Some(None),
            Some(t) => t.try_take().map(Some),
        }
    }

    /// Starts a task that fills the free batches ([`fill_free`]) holding
    /// `token`; the state's `running` is already set.
    fn start(&self, token: Option<crate::workers::Token>) {
        let (ahead, core, tx, batch) = (
            Arc::clone(&self.ahead),
            Weak::clone(&self.core),
            self.tx.clone(),
            self.batch,
        );
        self.pool
            .spawn(move || fill_free(&ahead, &core, batch, &tx, token));
    }
}

/// The task of a [`Prefetched`] sort: fills the free batches with the
/// sort's next records and sends them, ending when no batch is free, the
/// merge has ended or the reader is gone.
fn fill_free(
    ahead: &Ahead,
    core: &Weak<super::engine::Core>,
    batch: usize,
    tx: &Sender<Filled>,
    mut token: Option<crate::workers::Token>,
) {
    loop {
        let (mut sorted, mut b, carry) = {
            let mut st = ahead.lock();
            let next = match (st.stop || st.done, st.free.pop(), st.sorted.take()) {
                (false, Some(b), Some(sorted)) => Some((sorted, b, st.carry)),
                (_, b, sorted) => {
                    st.free.extend(b);
                    st.sorted = sorted;
                    None
                }
            };
            let Some(next) = next else {
                // The token goes back first, so a reader that sees the
                // task ended finds it free.
                drop(token.take());
                st.running = false;
                ahead.idle.notify_all();
                return;
            };
            next
        };
        // A panic is sent on, so the reader never waits for a batch that
        // will not come (a panic in a pool task would abort the process).
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fill(&mut sorted, &mut b, carry, batch, core)
        }));
        let mut st = ahead.lock();
        st.sorted = Some(sorted);
        let sent = match r {
            Ok(Ok((carry, done))) => {
                st.carry = carry;
                st.done = done;
                let full = if b.buf.is_empty() {
                    st.free.push(b);
                    None
                } else {
                    Some(b)
                };
                drop(st);
                let mut sent = true;
                if let Some(b) = full {
                    sent = tx.send(Filled::Batch(b)).is_ok();
                }
                if done && sent {
                    sent = tx.send(Filled::End).is_ok();
                }
                sent
            }
            Ok(Err(e)) => {
                st.done = true;
                drop(st);
                tx.send(Filled::Failed(e)).is_ok()
            }
            Err(p) => {
                st.done = true;
                drop(st);
                tx.send(Filled::Panicked(p)).is_ok()
            }
        };
        if !sent {
            // The reader is gone.
            ahead.lock().stop = true;
        }
    }
}

/// Fills batch `b` with `sorted`'s next records, the record read last
/// first if `carry`. Returns whether the record read last did not fit
/// (the next batch carries it) and whether the merge has ended.
fn fill(
    sorted: &mut Sorted,
    b: &mut Batch,
    carry: bool,
    batch: usize,
    core: &Weak<super::engine::Core>,
) -> Result<(bool, bool)> {
    if b.buf.capacity() > batch {
        // Back to the batch size; the growth's reservation goes with it.
        b.buf = Vec::with_capacity(batch);
        b.extra = None;
    }
    b.buf.clear();
    if carry && let Ok(Some((k, v))) = sorted.current() {
        put(b, k, v, core)?;
    }
    loop {
        match sorted.next_record()? {
            None => return Ok((false, true)),
            Some((k, v)) => {
                if !b.buf.is_empty() && b.buf.len() + HEAD + k.len() + v.len() > batch {
                    return Ok((true, false));
                }
                put(b, k, v, core)?;
            }
        }
    }
}

/// Appends a record to `b`, reserving first what it holds past its
/// capacity.
fn put(b: &mut Batch, key: &[u8], value: &[u8], core: &Weak<super::engine::Core>) -> Result<()> {
    let len = HEAD + key.len() + value.len();
    let free = b.buf.capacity() - b.buf.len();
    if free < len {
        let more = len - free;
        // Gone once the database has closed.
        let core = core.upgrade().ok_or(Error::Unusable)?;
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
            self.last = None;
            if self.ended {
                return Ok(None);
            }
            let mut st = self.ahead.lock();
            if used.buf.capacity() > 0 {
                st.free.push(used);
            }
            let msg = if st.running {
                drop(st);
                None
            } else if st.done || st.stop {
                drop(st);
                // The ended task sent its last messages before it ended.
                Some(self.rx.try_recv().unwrap_or(Filled::End))
            } else if let Some(token) = self.token() {
                st.running = true;
                drop(st);
                self.start(token);
                None
            } else if let Ok(m) = self.rx.try_recv() {
                drop(st);
                Some(m)
            } else {
                // PERF: no token is free (the build's other stages hold
                // them): the reader merges its next batch itself (rmp
                // #241 DECISION 2231).
                let (Some(mut sorted), Some(mut b)) = (st.sorted.take(), st.free.pop()) else {
                    unreachable!("no task holds the sort or a batch");
                };
                let carry = st.carry;
                drop(st);
                let r = fill(&mut sorted, &mut b, carry, self.batch, &self.core);
                let mut st = self.ahead.lock();
                st.sorted = Some(sorted);
                Some(match r {
                    Ok((carry, done)) => {
                        st.carry = carry;
                        st.done = done;
                        if b.buf.is_empty() {
                            st.free.push(b);
                            Filled::End
                        } else {
                            Filled::Batch(b)
                        }
                    }
                    Err(e) => {
                        st.done = true;
                        Filled::Failed(e)
                    }
                })
            };
            // A task is running or a message is queued until `End` or an
            // error: this thread holds a sender, so the channel stays open.
            let msg = match msg {
                Some(m) => Ok(m),
                None => {
                    crate::workers::debug_assert_outside_pool();
                    self.rx.recv()
                }
            };
            match msg {
                Ok(Filled::Batch(b)) => {
                    self.cur = b;
                    self.at = 0;
                }
                Ok(Filled::Failed(e)) => {
                    self.ended = true;
                    return Err(e);
                }
                Ok(Filled::Panicked(p)) => {
                    self.ended = true;
                    std::panic::resume_unwind(p);
                }
                Ok(Filled::End) | Err(_) => {
                    self.ended = true;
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
        // The running task ends at its next batch; the sort is then
        // dropped here, which removes the runs before the drop returns.
        let sorted = {
            let mut st = self.ahead.lock();
            st.stop = true;
            while st.running {
                st = self
                    .ahead
                    .idle
                    .wait(st)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            st.sorted.take()
        };
        drop(sorted);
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
        match sorted.prefetch(engine, batch, true, None) {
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
