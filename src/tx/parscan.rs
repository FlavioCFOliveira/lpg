//! Parallel snapshot scans of a whole tree (rmp #219).
//!
//! A transaction is used by one thread: its cursors hold
//! `&mut Transaction` to merge its own writes, record its reads and charge
//! its memory ([`super::cursor`]). A whole-tree read that a transaction
//! makes before it has written to the tree needs none of that per entry:
//! its own writes are empty, and its read is the one interval `[lo, ∞)`.
//! [`Transaction::par_scan`] then does the transaction's part once, on the
//! caller's thread, and [`ParScan::run`] reads the tree's committed entries
//! as the transaction's snapshot sees them on worker threads, which share
//! nothing of the transaction:
//!
//! * **Eligible** when the transaction has no write in the tree, the tree
//!   is committed and visible to the snapshot, and no plan is being
//!   compiled (`read_log`, whose intervals are per cursor). Otherwise the
//!   caller scans serially with a [`super::cursor::TxCursor`], which sees
//!   its own writes.
//! * **Read set.** The interval `[lo, ∞)` is recorded before any entry is
//!   read, as the serial chunked scan records it once it ends: its chunks
//!   resume at the key after the last one, so [`ReadSet::add`] keeps one
//!   interval. Serializable validation is at commit only
//!   (`super::conflict`: the read set is checked against the write keys of
//!   the commits between snapshot and commit), so the final content of the
//!   read set decides conflicts, not when it was recorded. A scan that
//!   fails part-way leaves the whole interval recorded, which only widens
//!   the read (TS-15 Merging: a wider read can add a false conflict and
//!   never hides one).
//! * **Ranges.** The tree's key space is cut at 8-byte prefixes of its
//!   inner pages' separator keys ([`crate::storage::btree::Store::split_keys`]).
//!   Every key of the trees scanned this way (node, edge and adjacency
//!   trees) starts with an 8-byte element identifier, and a version entry
//!   is its base key followed by 8 bytes (TS-06 Version entries), so a
//!   base key and its version entries fall in the same range and the
//!   snapshot rule ([`SnapshotRule`]) sees them together.
//! * **Order.** The ranges are read by tasks of the process-wide worker
//!   pool ([`crate::workers`]; rmp #241), at most `workers` at once, each
//!   task reading one chunk of one range and ending; a range between two
//!   chunks keeps its leaf scan and its page-reuse registration
//!   (`Paused`), so its next task resumes where the last one stopped,
//!   and at most one task reads a range at a time. The caller delivers the
//!   ranges in order, each range's chunks in order, so `deliver` sees the
//!   entries in key order, as the serial scan returns them. The caller
//!   starts the next chunk of the lowest undelivered range whenever a task
//!   is free, and of a range ahead of it only while that range has no
//!   chunk queued, so the pipeline cannot stall. At most `2 × workers + 1`
//!   chunks exist at once (filling, and read but not delivered), which
//!   bounds the memory the caller reserves for them. No task waits for
//!   the caller: a task blocked on its consumer would hold a pool thread
//!   that the caller's own pool work (a sort's parts) may need.
//! * **Counts.** Each chunk carries the entries its range passed
//!   (`entries_read`) and the thread counters of its reads
//!   ([`crate::storage::counters`]), added on the caller's thread when it
//!   is delivered, so PROFILE and the transaction's independent count see
//!   the same entries as with a serial scan. Buffer pool hits and misses
//!   can differ: each range starts with a descent from the root.
//!
//! References (studied, nothing copied): PostgreSQL's parallel workers
//! restore the leader's transaction snapshot (R-PG @ `e4c395d`
//! `src/backend/access/transam/parallel.c:402-410, 1516-1519`), run
//! strictly read-only (`src/backend/access/transam/README.parallel:84-86`,
//! the reason being state that writes would have to share, `:108-112`),
//! and record their serializable reads in the leader's `SERIALIZABLEXACT`
//! (`parallel.c:357, 1573`; `src/backend/storage/lmgr/predicate.c:4896-4905`),
//! as the reads here join the transaction's read set; its parallel heap
//! scan hands out blocks from a shared counter
//! (`src/backend/access/table/tableam.c:513-548`), as ranges are handed
//! out here. DuckDB hands row groups to its scan threads
//! (R-DUCKDB @ `7d751a9`
//! `src/storage/table/row_group_collection.cpp:396-409`) and restores the
//! order of their results by batch index (MIT). PostgreSQL licence.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
// `std` directly, not `crate::sync`: no model checker runs these pool
// tasks (as `crate::ops::bulk::par`).
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};

use super::Transaction;
use super::conflict::Interval;
use crate::storage::btree::Tree;
use crate::storage::btree::node::common_prefix;
use crate::storage::btree::scan::{LeafScan, SnapshotRule};
use crate::storage::counters::{self, Counts};
use crate::storage::engine::Core;
use crate::storage::error::{Error, Result};
use crate::storage::pool::Ring;

/// Ranges the key space is cut into, when the tree's inner pages give
/// that many, whatever the number of workers (rmp #219 fix round). A
/// range is read by at most one task at a time, chunk after chunk, and a
/// range ahead of the one being delivered gets its next chunk only while
/// it has none queued (module documentation, Order), so the caller reads
/// the range it delivers at the pace of the one task reading it, the
/// other tasks reading ahead in other ranges: ranges must be a few chunks
/// long for the reads to overlap. Measured before the pool (rmp #219, a
/// thread per worker with a channel of one chunk per range, the same
/// pacing): with 8 ranges per worker the Portal co-award adjacency tree
/// gave ranges of about 30 chunks and the projection took 491 / 468 /
/// 395 ms at 4 / 8 / 16 workers; with 64 per worker 235 / 140 / 116 ms,
/// with 256 per worker 178 / 143 / 133 ms (FINDING on rmp #219): 1 024
/// ranges was the best at 4 and 16 workers. Not measured again on other
/// hardware (rmp #240 FINDING 2247).
const RANGES: usize = 1024;

/// How long the caller waits for a task's report before it runs the
/// statement's status check again: a task may queue behind other work of
/// the pool, so a stopped statement notices its stop within this period
/// instead of after a chunk (rmp #241 review, FINDING 2228). A bound on
/// the latency of a stop, not a tuning of the hardware.
const POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Bytes of the range bounds: the element-identifier prefix of every key
/// of the trees scanned (module documentation, Ranges).
const BOUND: usize = 8;

/// One chunk of a scan: its entries' keys and values back to back, and
/// where each entry's key and value end. One buffer per chunk, not two
/// allocations per entry.
#[derive(Default)]
pub(crate) struct Chunk {
    pub(crate) buf: Vec<u8>,
    pub(crate) ends: Vec<(usize, usize)>,
    /// Current entries passed reading it, visible or not.
    passed: u64,
    /// The thread counters of the reads that filled it.
    counts: Counts,
}

impl Chunk {
    /// The chunk's entries, as `(key, value)`, in key order.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let mut at = 0;
        self.ends.iter().map(move |&(k, v)| {
            let e = (&self.buf[at..k], &self.buf[k..v]);
            at = v;
            e
        })
    }

    /// Appends an entry.
    fn push(&mut self, k: &[u8], v: &[u8]) {
        let need = k.len() + v.len();
        if self.buf.capacity() - self.buf.len() < need {
            self.buf.reserve_exact(need);
        }
        self.buf.extend_from_slice(k);
        let kend = self.buf.len();
        self.buf.extend_from_slice(v);
        self.ends.push((kend, self.buf.len()));
    }
}

/// Why a parallel scan failed.
pub(crate) enum ScanFail<E> {
    /// A storage error of a worker's read: the caller aborts the
    /// transaction with it, as a cursor's read error does
    /// ([`Transaction::abort_with`]).
    Storage(Error),
    /// An error of `deliver`.
    Deliver(E),
}

/// A whole-tree scan at a transaction's snapshot that runs on worker
/// threads (module documentation). It holds nothing of the transaction.
pub(crate) struct ParScan {
    core: Arc<Core>,
    tree: Tree,
    snapshot: u64,
    bulk: bool,
}

#[cfg(test)]
std::thread_local! {
    /// The parallel scans run on this thread and their ranges (tests of
    /// the fallback and of the range cut).
    static RUNS: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// The parallel scans this thread has run, and their ranges in all
/// (tests).
#[cfg(test)]
pub(crate) fn runs() -> (u64, u64) {
    RUNS.with(std::cell::Cell::get)
}

impl Transaction {
    /// A parallel scan of every key of `tree` (keys of at least 8 bytes
    /// that start with an element identifier: the node, edge and
    /// adjacency trees), with its read recorded; `None` when the scan must
    /// run serially through a cursor: the transaction wrote to the tree,
    /// the tree is not committed or not visible, or a plan is being
    /// compiled (module documentation). `bulk` reads through rings of the
    /// buffer pool, as [`super::cursor::ScanMode::Bulk`].
    ///
    /// # Errors
    ///
    /// As [`Transaction::cursor`].
    pub(crate) fn par_scan(&mut self, tree: Tree, bulk: bool) -> Result<Option<ParScan>> {
        self.active()?;
        if self.read_log.is_some() || tree.is_pending() || self.hidden(tree.id()) {
            return Ok(None);
        }
        match self.writes.seek(tree.id(), &[], true, None) {
            Ok(Some(_)) => return Ok(None),
            Ok(None) => {}
            Err(e) => return Err(self.abort_with(e)),
        }
        self.use_tree(tree, false)?;
        if self.records_reads() {
            let pool = &self.engine.core().pool;
            let r = self.reads.add(
                |b| pool.reserve(b),
                tree.id(),
                Interval {
                    lo: Vec::new(),
                    hi: None,
                },
            );
            if let Err(e) = r {
                return Err(self.fail(e));
            }
        }
        // A ring only for a tree larger than a quarter of the pool (rmp
        // #229, `Store::bulk_ring`).
        let bulk = match bulk {
            true => match self.engine.store().bulk_ring(tree) {
                Ok(b) => b,
                Err(e) => return Err(self.fail(e)),
            },
            false => false,
        };
        Ok(Some(ParScan {
            core: self.engine.core_arc(),
            tree,
            snapshot: self.snapshot,
            bulk,
        }))
    }
}

impl ParScan {
    /// Reads the tree with at most `workers` tasks of `pool` at once, each
    /// spawned with a token of `tasks` (rmp #241 DECISION 2231: the
    /// budget the stages of one build share), in chunks of at most
    /// `chunk_entries` entries, each ending at the entry that reaches
    /// `chunk_bytes` bytes or at its range's end; runs `work` on each
    /// chunk in the task that read it, and calls `deliver` with each chunk
    /// and its `work` result on this thread, in key order (module
    /// documentation, Order). When the range to deliver next needs a chunk
    /// and no token is free, this thread reads that chunk itself. While it
    /// waits for a task, it runs `check` every [`POLL`]. Returns the
    /// current entries passed, for the transaction's `entries_read`.
    ///
    /// # Errors
    ///
    /// The first storage error of a read, or of `deliver`, in key order;
    /// the first error of `check`.
    ///
    /// # Panics
    ///
    /// A panic of `work` is resumed on this thread.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(crate) fn run<O: Send, E>(
        &self,
        pool: &rayon_core::ThreadPool,
        tasks: &crate::workers::Tasks,
        workers: usize,
        chunk_entries: usize,
        chunk_bytes: usize,
        mut check: impl FnMut() -> std::result::Result<(), E>,
        work: impl Fn(&Chunk) -> O + Sync,
        mut deliver: impl FnMut(&Chunk, O) -> std::result::Result<(), E>,
    ) -> std::result::Result<u64, ScanFail<E>> {
        crate::workers::debug_assert_outside_pool();
        let workers = workers.max(1);
        let bounds = self.bounds(workers).map_err(ScanFail::Storage)?;
        let ranges = bounds.len() + 1;
        #[cfg(test)]
        RUNS.with(|r| r.set((r.get().0 + 1, r.get().1 + ranges as u64)));
        let stop = AtomicBool::new(false);
        let free: Mutex<Vec<Chunk>> = Mutex::new(Vec::new());
        let rings: Mutex<Vec<Ring>> = Mutex::new(Vec::new());
        let statement = counters::statement();
        let range = |i: usize| -> (&[u8], Option<&[u8]>) {
            let lo = if i == 0 { &[][..] } else { &bounds[i - 1][..] };
            (lo, bounds.get(i).map(Vec::as_slice))
        };
        // Chunks that exist at once: filling (one per task) and read but
        // not delivered (module documentation, Order).
        let limit = 2 * workers + 1;
        let (report, reports) = channel::<Report<O>>();
        let mut slots: Vec<Slot> = (0..ranges).map(|_| Slot::Fresh).collect();
        let mut queued: Vec<VecDeque<(Chunk, O)>> = (0..ranges).map(|_| VecDeque::new()).collect();
        let (work, free, rings, stop, range) = (&work, &free, &rings, &stop, &range);
        let (out, panicked) = pool.in_place_scope(|s| {
            let read = move |i: usize, paused: Option<Box<Paused>>| -> Outcome<O> {
                if stop.load(Ordering::Relaxed) {
                    return Outcome::Stopped;
                }
                let (lo, hi) = range(i);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.scan_chunk(
                        lo,
                        hi,
                        paused,
                        chunk_entries,
                        chunk_bytes,
                        free,
                        rings,
                        work,
                    )
                })) {
                    Ok(Ok((chunk, paused))) => Outcome::Read(chunk, paused),
                    Ok(Err(e)) => Outcome::Failed(e),
                    Err(p) => Outcome::Panicked(p),
                }
            };
            let spawn = |i: usize, paused: Option<Box<Paused>>, token: crate::workers::Token| {
                let report = report.clone();
                s.spawn(move |_| {
                    let _st = counters::enter_statement(statement);
                    let outcome = read(i, paused);
                    // The token goes back before the report, so the
                    // caller that receives it finds the token free.
                    drop(token);
                    let _ = report.send(Report { range: i, outcome });
                });
            };
            let mut cur = 0usize;
            let (mut in_flight, mut held) = (0usize, 0usize);
            let mut passed = 0u64;
            let out = 'scan: loop {
                // Deliver the lowest range's chunks, in order.
                while cur < ranges {
                    if let Some((chunk, o)) = queued[cur].pop_front() {
                        held -= 1;
                        counters::add(chunk.counts);
                        passed += chunk.passed;
                        let r = deliver(&chunk, o);
                        free.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(chunk);
                        if let Err(e) = r {
                            break 'scan Err(ScanFail::Deliver(e));
                        }
                    } else if matches!(slots[cur], Slot::Done) {
                        cur += 1;
                    } else if matches!(slots[cur], Slot::Failed(_)) {
                        // A range's error comes after the ranges below it,
                        // in key order, as the serial scan meets it.
                        let Slot::Failed(e) = std::mem::replace(&mut slots[cur], Slot::Done) else {
                            unreachable!("matched above");
                        };
                        break 'scan Err(ScanFail::Storage(e));
                    } else {
                        break;
                    }
                }
                if cur == ranges {
                    break Ok(passed);
                }
                // Start the next chunk of each range from the lowest, at
                // most one per range: a range is read in order. The lowest
                // undelivered range is always started when a task is free,
                // so it never waits for the ranges ahead of it; a range
                // ahead waits while it has a chunk queued, as a worker
                // waited on its channel of one chunk, and the ranges ahead
                // keep one chunk of `limit` for the lowest.
                let mut r = cur;
                // Whether the lowest undelivered range needs a chunk that
                // no task was free to read.
                let mut starved = false;
                while r < ranges
                    && in_flight < workers
                    && (r == cur || in_flight + held + 1 < limit)
                {
                    let ready = r == cur || queued[r].is_empty();
                    let startable = ready && matches!(slots[r], Slot::Fresh | Slot::Paused(_));
                    if startable {
                        let Some(token) = tasks.try_take() else {
                            starved = r == cur;
                            break;
                        };
                        match std::mem::replace(&mut slots[r], Slot::Running) {
                            Slot::Fresh => spawn(r, None, token),
                            Slot::Paused(p) => spawn(r, Some(p), token),
                            _ => unreachable!("matched above"),
                        }
                        in_flight += 1;
                    }
                    r += 1;
                }
                let report = if starved {
                    // PERF: no token is free (the build's other stages
                    // hold them): this thread reads the chunk it must
                    // deliver next, instead of waiting (rmp #241 DECISION
                    // 2231). Its reads are already this thread's counts.
                    let paused = match std::mem::replace(&mut slots[cur], Slot::Running) {
                        Slot::Paused(p) => Some(p),
                        _ => None,
                    };
                    in_flight += 1;
                    let mut outcome = read(cur, paused);
                    if let Outcome::Read(Some((chunk, _)), _) = &mut outcome {
                        chunk.counts = Counts::default();
                    }
                    Report {
                        range: cur,
                        outcome,
                    }
                } else {
                    // The lowest undelivered range has a task in flight or
                    // a chunk queued, so a report always comes.
                    loop {
                        match reports.recv_timeout(POLL) {
                            Ok(rep) => break rep,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                if let Err(e) = check() {
                                    stop.store(true, Ordering::Relaxed);
                                    break 'scan Err(ScanFail::Deliver(e));
                                }
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                unreachable!("this thread holds a sender")
                            }
                        }
                    }
                };
                let Report { range: i, outcome } = report;
                in_flight -= 1;
                match outcome {
                    Outcome::Read(chunk, paused) => {
                        if let Some(c) = chunk {
                            queued[i].push_back(c);
                            held += 1;
                        }
                        slots[i] = paused.map_or(Slot::Done, Slot::Paused);
                    }
                    Outcome::Failed(e) => slots[i] = Slot::Failed(e),
                    Outcome::Panicked(p) => {
                        stop.store(true, Ordering::Relaxed);
                        return (Ok(passed), Some(p));
                    }
                    Outcome::Stopped => slots[i] = Slot::Done,
                }
            };
            // Tasks still in flight end at their start or after their
            // chunk; the scope waits for them.
            stop.store(true, Ordering::Relaxed);
            (out, None)
        });
        // Paused ranges and undelivered chunks are dropped here, on this
        // thread: each paused range withdraws its registration.
        drop(slots);
        drop(queued);
        drop(reports);
        if let Some(p) = panicked {
            std::panic::resume_unwind(p);
        }
        out
    }

    /// The bounds of the ranges: 8-byte prefixes of the tree's separator
    /// keys (module documentation, Ranges), ascending and unique, at most
    /// `RANGES − 1` of them, evenly spaced among
    /// those the tree gives.
    fn bounds(&self, workers: usize) -> Result<Vec<Vec<u8>>> {
        let want = RANGES;
        if workers <= 1 {
            return Ok(Vec::new());
        }
        let keys = self.core.store().split_keys(self.tree, want)?;
        let mut cut: Vec<Vec<u8>> = keys
            .iter()
            .map(|k| {
                let mut b = [0u8; BOUND];
                let n = k.len().min(BOUND);
                b[..n].copy_from_slice(&k[..n]);
                b.to_vec()
            })
            .filter(|b| b.iter().any(|&x| x != 0))
            .collect();
        cut.sort_unstable();
        cut.dedup();
        if cut.len() < want {
            return Ok(cut);
        }
        // `want − 1` bounds, evenly spaced: ranges of about equal numbers
        // of leaves.
        Ok((1..want)
            .map(|i| cut[i * cut.len() / want].clone())
            .collect())
    }

    /// Reads the next chunk of range `[lo, hi)`: from `paused`, or from
    /// `lo` when the range starts (its leaf scan takes a ring of `rings`
    /// for a bulk read). Returns the chunk with its `work` result, `None`
    /// when it holds nothing to deliver, and the paused range, `None` when
    /// the range is done (its ring back in `rings`).
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn scan_chunk<O>(
        &self,
        lo: &[u8],
        hi: Option<&[u8]>,
        paused: Option<Box<Paused>>,
        chunk_entries: usize,
        chunk_bytes: usize,
        free: &Mutex<Vec<Chunk>>,
        rings: &Mutex<Vec<Ring>>,
        work: &(impl Fn(&Chunk) -> O + Sync),
    ) -> Result<(Option<(Chunk, O)>, Option<Box<Paused>>)> {
        let store = self.core.store();
        let mut p = match paused {
            Some(p) => p,
            None => {
                let common = hi.map_or(0, |h| common_prefix(lo, h));
                let mut leaf = LeafScan::new(self.tree, &lo[..common], lo);
                if self.bulk {
                    // One ring per range being read (rmp #229): a range is
                    // a few chunks, fewer pages than a ring holds, so a
                    // ring goes from a finished range to the next.
                    let ring = rings.lock().unwrap_or_else(PoisonError::into_inner).pop();
                    leaf = leaf.bulk_with(ring);
                }
                Box::new(Paused {
                    core: Arc::clone(&self.core),
                    leaf,
                    rule: SnapshotRule::new(self.snapshot, hi),
                })
            }
        };
        let mut chunk = free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default();
        chunk.buf.clear();
        chunk.ends.clear();
        if chunk.buf.capacity() < chunk_bytes {
            chunk.buf.reserve_exact(chunk_bytes);
            chunk.ends.reserve_exact(chunk_entries);
        }
        let before = counters::current();
        let passed = p.rule.passed();
        let mut done = false;
        while chunk.ends.len() < chunk_entries && chunk.buf.len() < chunk_bytes {
            let rule = &mut p.rule;
            // An error drops `p`, which withdraws its registration.
            match p.leaf.next(&store, &mut |k, st| rule.pick(k, st))? {
                Some((k, v, st)) => chunk.push(SnapshotRule::reported(k, st), v),
                None => {
                    done = true;
                    break;
                }
            }
        }
        chunk.passed = p.rule.passed() - passed;
        chunk.counts = counters::current().since(before);
        let out = if !chunk.ends.is_empty() || chunk.passed > 0 || chunk.counts != Counts::default()
        {
            let o = work(&chunk);
            Some((chunk, o))
        } else {
            free.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(chunk);
            None
        };
        if done {
            if let Some(r) = p.leaf.take_ring() {
                rings.lock().unwrap_or_else(PoisonError::into_inner).push(r);
            }
            return Ok((out, None));
        }
        Ok((out, Some(p)))
    }
}

/// A range between two of its chunks: its leaf scan, which keeps its
/// page-reuse registration, as a worker blocked on its channel kept it
/// before, and its snapshot rule. Dropping it withdraws the registration,
/// also on unwinding.
struct Paused {
    core: Arc<Core>,
    leaf: LeafScan,
    rule: SnapshotRule,
}

impl Drop for Paused {
    fn drop(&mut self) {
        self.leaf.release(&self.core.store());
    }
}

/// The state of a range on the delivering thread.
enum Slot {
    /// Not started.
    Fresh,
    /// A task reads its next chunk.
    Running,
    /// Between two chunks.
    Paused(Box<Paused>),
    /// Read to its end.
    Done,
    /// Its read failed: the scan's error once the ranges below it are
    /// delivered.
    Failed(Error),
}

/// What a task did.
enum Outcome<O> {
    /// A chunk (or nothing to deliver) and the paused range (or the end).
    Read(Option<(Chunk, O)>, Option<Box<Paused>>),
    Failed(Error),
    Panicked(Box<dyn std::any::Any + Send>),
    /// The scan stopped before the task read anything.
    Stopped,
}

/// A task's report for range `range`.
struct Report<O> {
    range: usize,
    outcome: Outcome<O>,
}
