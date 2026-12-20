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
//! * **Order.** Workers take ranges in key order from a counter and send
//!   each range's chunks through a channel of its own, of one chunk; the
//!   caller drains the channels in range order, so `deliver` sees the
//!   entries in key order, as the serial scan returns them. The lowest
//!   range not yet delivered is always held by a worker that the caller
//!   drains, so the pipeline cannot stall. At most `2 × workers + 1`
//!   chunks exist at once (one filling and one queued per worker, one
//!   delivered), which bounds the memory the caller reserves for them.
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

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
// `std` directly, not `crate::sync`: no model checker runs these scoped
// threads (as `crate::ops::bulk::par`).
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use super::conflict::Interval;
use super::{Isolation, Transaction};
use crate::storage::btree::Tree;
use crate::storage::btree::node::common_prefix;
use crate::storage::btree::scan::{LeafScan, Scan, SnapshotRule};
use crate::storage::counters::{self, Counts};
use crate::storage::engine::Core;
use crate::storage::error::{Error, Result};
use crate::storage::pool::Ring;

/// Ranges the key space is cut into, when the tree's inner pages give
/// that many, whatever the number of workers (rmp #219 fix round). A
/// range's channel holds one chunk, so the caller reads the range it
/// delivers at the pace of the one worker reading it, the other workers
/// holding at most a chunk queued and one filling: ranges must be a few
/// chunks long for the reads to overlap. With 8 ranges per worker the
/// Portal co-award adjacency tree gave ranges of about 30 chunks, and the
/// projection took 491 / 468 / 395 ms at 4 / 8 / 16 workers; with 64 per
/// worker 235 / 140 / 116 ms, with 256 per worker 178 / 143 / 133 ms
/// (FINDING on rmp #219): 1 024 ranges is the measured best at 4 and 16
/// workers and lies between the two equal results at 8.
const RANGES: usize = 1024;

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

/// What a worker sends for its range.
enum Msg<O> {
    Chunk(Chunk, O),
    Failed(Error),
    /// The range is done.
    End,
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
        if self.isolation == Isolation::Serializable {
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
    /// Reads the tree on `workers` threads in chunks of at most
    /// `chunk_entries` entries, each ending at the entry that reaches
    /// `chunk_bytes` bytes or at its range's end; runs `work` on each
    /// chunk on the worker that read it, and calls `deliver` with each
    /// chunk and its `work` result on this thread, in key order. Returns
    /// the current entries passed, for the transaction's `entries_read`.
    ///
    /// # Errors
    ///
    /// The first storage error of a read, or of `deliver`, in key order.
    ///
    /// # Panics
    ///
    /// A panic of `work` is resumed on this thread.
    pub(crate) fn run<O: Send, E>(
        &self,
        workers: usize,
        chunk_entries: usize,
        chunk_bytes: usize,
        work: impl Fn(&Chunk) -> O + Sync,
        mut deliver: impl FnMut(&Chunk, O) -> std::result::Result<(), E>,
    ) -> std::result::Result<u64, ScanFail<E>> {
        let workers = workers.max(1);
        let bounds = self.bounds(workers).map_err(ScanFail::Storage)?;
        let ranges = bounds.len() + 1;
        #[cfg(test)]
        RUNS.with(|r| r.set((r.get().0 + 1, r.get().1 + ranges as u64)));
        let mut senders = Vec::with_capacity(ranges);
        let mut receivers: Vec<Receiver<Msg<O>>> = Vec::with_capacity(ranges);
        for _ in 0..ranges {
            let (s, r) = sync_channel::<Msg<O>>(1);
            senders.push(Mutex::new(Some(s)));
            receivers.push(r);
        }
        let next = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let free: Mutex<Vec<Chunk>> = Mutex::new(Vec::new());
        let statement = counters::statement();
        let range = |i: usize| -> (&[u8], Option<&[u8]>) {
            let lo = if i == 0 { &[][..] } else { &bounds[i - 1][..] };
            (lo, bounds.get(i).map(Vec::as_slice))
        };
        std::thread::scope(|s| {
            for _ in 0..workers.min(ranges) {
                s.spawn(|| {
                    let _st = counters::enter_statement(statement);
                    let mut ring = None;
                    while !stop.load(Ordering::Relaxed) {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= ranges {
                            return;
                        }
                        let Some(tx) = senders[i]
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .take()
                        else {
                            return;
                        };
                        let (lo, hi) = range(i);
                        let ok = self.scan_range(
                            lo,
                            hi,
                            chunk_entries,
                            chunk_bytes,
                            &free,
                            &work,
                            &tx,
                            &mut ring,
                        );
                        if !ok {
                            // The caller stopped, or this range failed.
                            stop.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                });
            }
            let mut passed = 0u64;
            let mut out = Ok(());
            'ranges: for rx in receivers {
                loop {
                    match rx.recv() {
                        Ok(Msg::Chunk(chunk, o)) => {
                            counters::add(chunk.counts);
                            passed += chunk.passed;
                            let r = deliver(&chunk, o);
                            free.lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(chunk);
                            if let Err(e) = r {
                                out = Err(ScanFail::Deliver(e));
                                break 'ranges;
                            }
                        }
                        Ok(Msg::Failed(e)) => {
                            out = Err(ScanFail::Storage(e));
                            break 'ranges;
                        }
                        Ok(Msg::End) => break,
                        // The worker panicked: the scope resumes its
                        // panic when it joins the workers.
                        Err(_) => break 'ranges,
                    }
                }
            }
            // The receivers are dropped: a worker blocked on a send gets
            // an error and ends.
            stop.store(true, Ordering::Relaxed);
            out.map(|()| passed)
        })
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

    /// Scans `[lo, hi)` into chunks sent on `tx`, ending with
    /// [`Msg::End`]. Returns `false` when the caller has gone or the scan
    /// failed (the error sent).
    #[allow(clippy::too_many_arguments)]
    fn scan_range<O>(
        &self,
        lo: &[u8],
        hi: Option<&[u8]>,
        chunk_entries: usize,
        chunk_bytes: usize,
        free: &Mutex<Vec<Chunk>>,
        work: &(impl Fn(&Chunk) -> O + Sync),
        tx: &SyncSender<Msg<O>>,
        ring: &mut Option<Ring>,
    ) -> bool {
        let store = self.core.store();
        let common = hi.map_or(0, |h| common_prefix(lo, h));
        let mut leaf = LeafScan::new(self.tree, &lo[..common], lo);
        if self.bulk {
            // One ring per worker across its ranges (rmp #229): a range is
            // a few chunks, fewer pages than a ring holds.
            leaf = leaf.bulk_with(ring.take());
        }
        // Withdraws the page-reuse registration when dropped.
        let mut scan = Scan::new(&store, leaf);
        let mut rule = SnapshotRule::new(self.snapshot, hi);
        loop {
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
            let passed = rule.passed();
            let mut done = false;
            let mut failed = None;
            while chunk.ends.len() < chunk_entries && chunk.buf.len() < chunk_bytes {
                match scan.next(&mut |k, st| rule.pick(k, st)) {
                    Ok(Some((k, v, st))) => chunk.push(SnapshotRule::reported(k, st), v),
                    Ok(None) => {
                        done = true;
                        break;
                    }
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = failed {
                let _ = tx.send(Msg::Failed(e));
                return false;
            }
            chunk.passed = rule.passed() - passed;
            chunk.counts = counters::current().since(before);
            if !chunk.ends.is_empty() || chunk.passed > 0 || chunk.counts != Counts::default() {
                let o = work(&chunk);
                if tx.send(Msg::Chunk(chunk, o)).is_err() {
                    return false;
                }
            }
            if done {
                *ring = scan.take_ring();
                return tx.send(Msg::End).is_ok();
            }
        }
    }
}
