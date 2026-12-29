//! The block scheduler of parallel entries ([TS-25] Parallelism and
//! Randomness; rmp #63).
//!
//! * **Blocks.** Node indexes `0..n` are cut into blocks of
//!   `max(1, min(4096, ceil(n / 64)))` indexes ([`block_size`]): the size
//!   depends on `n` only, never on `concurrency`.
//! * **Workers.** A parallel entry runs `min(concurrency, threads,
//!   blocks)` workers, `threads` being the pool's ([`crate::workers::cap`]),
//!   any other entry one; the thread of the calling statement is worker 0
//!   and the others are tasks (rmp #241 round 2: a call wakes no more pool
//!   threads than it needs, and runs serially on the calling thread when
//!   the pool cannot start). The tasks run on one process-wide pool of OS threads, one per
//!   hardware thread, created at the first call and reused by every call,
//!   round and run, and shared by concurrent runs ([`workers`]; rayon-core
//!   `ThreadPool::scope`, MIT OR Apache-2.0; rmp #241: spawning
//!   `std::thread::scope` threads per call created 2 255 threads per
//!   second in ALG-155 and made PageRank on small graphs 6.7 times slower
//!   at 16 workers than at 1). `concurrency` bounds the blocks in flight;
//!   it creates no thread. Workers take blocks in index order
//!   from one atomic counter, as Kùzu's morsel dispatcher hands out node
//!   ranges (`src/function/gds/frontier_morsel.cpp`,
//!   `getNextRangeMorsel`, studied), and each block's result is stored at
//!   its block index, so the merge reads them in block order whatever the
//!   completion order: a floating-point fold over blocks adds in the same
//!   order at every `concurrency`.
//! * **Rounds.** An iterative entry keeps two state arrays and runs each
//!   round with [`Sched::fill`], reading the previous round's array and
//!   writing the next one, so round *k* reads only round *k*−1.
//! * **Randomness.** Block *b* draws from `ChaCha8Rng::seed_from_u64(seed)`
//!   after `set_stream(b)` ([`rng`]).
//! * **Spooled blocks** ([`Sched::map_spooled`], rmp #94). An entry whose
//!   blocks produce rows of unbounded size writes each block's rows to a
//!   spool of its own ([`BlockRows`]); the blocks run in rounds of
//!   `workers` blocks, and after each round their spools are appended to
//!   the run's output in block order, so the row order does not depend on
//!   completion order (design Q6 of M-S8Q). A block spool's memory counts
//!   against the transaction's memory limit through [`TxLimit`] (rmp
//!   #132).
//! * **Cancellation.** Before each block a worker runs the statement's
//!   status check; the first failure stops every worker at its next block
//!   and becomes the run's error. A loop that may be long, inside a block
//!   or on the statement's thread, runs the check itself through a
//!   [`Pace`], every [`PACE`] units of work.
//!
//! Rejected (TS-25): a merge in completion order (results would depend on
//! the schedule) and one block per worker (results would depend on
//! `concurrency`); rayon's parallel iterators, whose `reduce` and `sum`
//! leave the order open. The pool's work stealing only decides which
//! thread runs a task; blocks are still taken from the counter in index
//! order and merged in block order.
//!
//! [TS-25]: ../../docs/technical-spec/algorithms.md

use std::ops::Range;

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;

use super::OutRows;
use super::mem::Mem;
use crate::error::Error;
use crate::query::exec::Check;
use crate::storage::spill::{Budget, OP_KIND, RowSpool};
use crate::types::Value;
// `std` directly, not `crate::sync`: no model checker runs the
// scheduler, whose workers are tasks of the rayon-core pool.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

/// The largest block.
pub(crate) const MAX_BLOCK: usize = 4096;

/// The work between two status checks of a [`Pace`], in units of one node,
/// edge or array element visited. PERF: a unit costs from about a
/// nanosecond (an array element) to a block read (an edge of a list that
/// is not cached), so a check comes at worst after this many reads, and
/// its two clock reads (TS-20) are spread over all of them.
pub(crate) const PACE: usize = 8192;

/// A status check that answers whether the statement may go on.
pub(crate) trait Gate {
    /// Runs the check.
    fn go_on(&self) -> bool;
}

impl Gate for &Sched {
    fn go_on(&self) -> bool {
        Sched::go_on(self)
    }
}

impl Gate for &dyn Fn() -> bool {
    fn go_on(&self) -> bool {
        self()
    }
}

/// Runs a status check once per [`PACE`] units of work (rmp #417): for the
/// loops of a block or of a serial kernel, whose length depends on the
/// graph or the configuration.
pub(crate) struct Pace<G> {
    gate: G,
    left: usize,
    stopped: bool,
}

impl<G: Gate> Pace<G> {
    pub(crate) fn new(gate: G) -> Pace<G> {
        Pace {
            gate,
            left: PACE,
            stopped: false,
        }
    }

    /// Accounts for `work` units, and runs the check when they are due.
    /// At `false`, and at every later call, the caller leaves its loops
    /// with whatever it holds; whoever runs it then fails with the check's
    /// error ([`Sched::status`], or the end of the call that runs the
    /// blocks) and uses no result.
    #[inline]
    pub(crate) fn go(&mut self, work: usize) -> bool {
        if work < self.left {
            self.left -= work;
            return true;
        }
        self.due()
    }

    #[cold]
    fn due(&mut self) -> bool {
        if !self.stopped && self.gate.go_on() {
            self.left = PACE;
            return true;
        }
        self.stopped = true;
        self.left = 0;
        false
    }
}

impl Pace<&Sched> {
    /// As [`Pace::go`], for a serial loop that can fail.
    ///
    /// # Errors
    ///
    /// The status check's error.
    #[inline]
    pub(crate) fn step(&mut self, work: usize) -> Result<(), Error> {
        if self.go(work) {
            Ok(())
        } else {
            self.gate.status()
        }
    }
}

/// The block size for `n` nodes: `max(1, min(4096, ceil(n / 64)))`.
#[must_use]
pub(crate) fn block_size(n: usize) -> usize {
    n.div_ceil(64).clamp(1, MAX_BLOCK)
}

/// The generator of block `block` for `seed` (module documentation).
#[must_use]
pub(crate) fn rng(seed: u64, block: usize) -> ChaCha8Rng {
    let mut r = ChaCha8Rng::seed_from_u64(seed);
    r.set_stream(block as u64);
    r
}

/// The scheduler of one run (module documentation).
pub(crate) struct Sched {
    n: usize,
    size: usize,
    blocks: usize,
    /// Lowered by [`Sched::reduce_workers`] (design Q5 §5.5).
    workers: AtomicUsize,
    concurrency: usize,
    parallel: bool,
    check: Option<Check>,
    /// The error of a check inside a block ([`Sched::go_on`]), until
    /// [`Sched::status`] or the end of the call takes it.
    stopped: Mutex<Option<Error>>,
    /// The key the worker-count probe records under ([`probe`]).
    #[cfg(test)]
    pub(crate) probe: Option<String>,
}

impl Clone for Sched {
    fn clone(&self) -> Sched {
        Sched {
            n: self.n,
            size: self.size,
            blocks: self.blocks,
            workers: AtomicUsize::new(self.worker_count()),
            concurrency: self.concurrency,
            parallel: self.parallel,
            check: self.check.clone(),
            stopped: Mutex::new(None),
            #[cfg(test)]
            probe: self.probe.clone(),
        }
    }
}

impl std::fmt::Debug for Sched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sched")
            .field("n", &self.n)
            .field("size", &self.size)
            .field("blocks", &self.blocks)
            .field("workers", &self.worker_count())
            .finish_non_exhaustive()
    }
}

impl Sched {
    /// The scheduler of a run over `n` nodes, with at most `concurrency`
    /// workers if `parallel`, else one.
    #[must_use]
    pub(crate) fn new(n: usize, concurrency: usize, parallel: bool, check: Option<Check>) -> Sched {
        let size = block_size(n);
        let blocks = n.div_ceil(size);
        // PERF: at most the pool's threads (rmp #241 round 2, FINDING
        // 2228): per-worker state is reserved and sized for this count,
        // and a worker above the pool's size would only queue.
        let workers = if parallel {
            crate::workers::cap(concurrency).min(blocks).max(1)
        } else {
            1
        };
        Sched {
            n,
            size,
            blocks,
            workers: AtomicUsize::new(workers),
            concurrency,
            parallel,
            check,
            stopped: Mutex::new(None),
            #[cfg(test)]
            probe: None,
        }
    }

    /// The scheduler of the same run over `n` items instead (an
    /// aggregated graph of a community entry): the blocks of `n`, the
    /// same `concurrency`, status check and probe key.
    #[must_use]
    pub(crate) fn resized(&self, n: usize) -> Sched {
        let s = Sched {
            #[cfg(test)]
            probe: self.probe.clone(),
            ..Sched::new(n, self.concurrency, self.parallel, self.check.clone())
        };
        // A reduced worker count stays reduced.
        let k = s.worker_count().min(self.worker_count());
        s.workers.store(k, Ordering::Relaxed);
        s
    }

    /// The number of blocks.
    #[cfg(test)]
    pub(crate) fn blocks(&self) -> usize {
        self.blocks
    }

    /// The number of workers a call starts.
    #[cfg(test)]
    pub(crate) fn workers(&self) -> usize {
        self.worker_count()
    }

    /// The number of workers a call starts, for the memory a run
    /// reserves per worker.
    pub(crate) fn worker_count(&self) -> usize {
        // Relaxed: set before the run's workers start, by the thread that
        // starts them.
        self.workers.load(Ordering::Relaxed)
    }

    /// Reserves `shared` bytes plus `per_worker` bytes for each worker,
    /// lowering the number of workers down to one while the memory refuses
    /// (design Q5 §5.5 of M-S8Q). Results do not change: blocks depend on
    /// the node count only (module documentation).
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`], with one worker.
    pub(crate) fn reduce_workers(
        &self,
        mem: &mut Mem<'_>,
        shared: usize,
        per_worker: usize,
    ) -> Result<(), Error> {
        let mut k = self.worker_count();
        while k > 1 && !mem.fits(shared.saturating_add(k.saturating_mul(per_worker))) {
            k -= 1;
        }
        mem.grow(shared.saturating_add(k.saturating_mul(per_worker)))?;
        self.workers.store(k, Ordering::Relaxed);
        Ok(())
    }

    /// Whether the statement may go on: the status check for a loop inside
    /// a block whose length depends on the configuration, not on the block
    /// (rmp #417). At `false` the caller leaves the block at once with
    /// whatever it holds; the call that runs the blocks then fails with the
    /// check's error, and outside such a call [`Sched::status`] does.
    pub(crate) fn go_on(&self) -> bool {
        match self.check.as_ref().map_or(Ok(()), |c| c(0)) {
            Ok(()) => true,
            Err(e) => {
                self.stopped
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get_or_insert(e);
                false
            }
        }
    }

    /// The error a [`Sched::go_on`] kept.
    ///
    /// # Errors
    ///
    /// That error: 25N14, or the cancellation's.
    pub(crate) fn status(&self) -> Result<(), Error> {
        match self
            .stopped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// The node indexes of block `b`.
    pub(crate) fn range(&self, b: usize) -> Range<usize> {
        let start = b * self.size;
        start..(start + self.size).min(self.n)
    }

    /// Runs `f` on every block and returns its results in block order.
    ///
    /// # Errors
    ///
    /// The status check's error (25N14).
    pub(crate) fn map<R: Send>(
        &self,
        f: impl Fn(usize, Range<usize>) -> R + Sync,
    ) -> Result<Vec<R>, Error> {
        let results: Vec<Mutex<Option<R>>> = (0..self.blocks).map(|_| Mutex::new(None)).collect();
        self.run(0..self.blocks, |b| {
            let r = f(b, self.range(b));
            *results[b].lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        })?;
        Ok(results
            .into_iter()
            .map(|m| {
                m.into_inner()
                    .unwrap_or_else(PoisonError::into_inner)
                    .expect("every block ran")
            })
            .collect())
    }

    /// Runs `f` on every block with the block's part of `out` (`out` has
    /// one element per node) and returns its results in block order.
    ///
    /// # Errors
    ///
    /// As [`Sched::map`].
    pub(crate) fn fill<T: Send, R: Send>(
        &self,
        out: &mut [T],
        f: impl Fn(usize, Range<usize>, &mut [T]) -> R + Sync,
    ) -> Result<Vec<R>, Error> {
        debug_assert_eq!(out.len(), self.n);
        let parts: Vec<Mutex<Option<&mut [T]>>> = out
            .chunks_mut(self.size)
            .map(|c| Mutex::new(Some(c)))
            .collect();
        self.map(|b, r| {
            let part = parts[b]
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .expect("each block once");
            f(b, r, part)
        })
    }

    /// Runs `f` on every block and folds each block's result into `acc`
    /// with `merge`, in block order. Blocks run in waves of as many
    /// blocks as the run has workers, so at most that many results are
    /// held at once (per-source partial sums of a centrality); the merge
    /// order is the block order whatever the wave size, so the result
    /// does not depend on `concurrency`.
    ///
    /// # Errors
    ///
    /// As [`Sched::map`].
    pub(crate) fn fold<R: Send, A>(
        &self,
        acc: &mut A,
        f: impl Fn(usize, Range<usize>) -> R + Sync,
        mut merge: impl FnMut(&mut A, R),
    ) -> Result<(), Error> {
        let mut start = 0;
        while start < self.blocks {
            let end = (start + self.worker_count()).min(self.blocks);
            let results: Vec<Mutex<Option<R>>> = (start..end).map(|_| Mutex::new(None)).collect();
            self.run(start..end, |b| {
                let r = f(b, self.range(b));
                *results[b - start]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(r);
            })?;
            for m in results {
                merge(
                    acc,
                    m.into_inner()
                        .unwrap_or_else(PoisonError::into_inner)
                        .expect("every block ran"),
                );
            }
            start = end;
        }
        Ok(())
    }

    /// Runs `f` on every block with the block's own row spool
    /// ([`BlockRows`]) and appends the spools to `out` in block order
    /// (module documentation). A block's spool may hold up to Q_op /
    /// `workers` bytes in memory, reserved from the memory cap and counted
    /// against the transaction's memory limit ([`TxLimit`]), before it
    /// writes to a spill file of `tmp/`.
    ///
    /// # Errors
    ///
    /// The first error of a block, in block order; as [`Sched::fold`]; the
    /// spools' storage and memory errors: 51N73 when the transaction's
    /// memory limit, 51N72 when the cap, refuses a spool's minimum.
    pub(crate) fn map_spooled(
        &self,
        mem: &mut Mem<'_>,
        out: &mut OutRows,
        f: impl Fn(usize, Range<usize>, &mut BlockRows) -> Result<(), Error> + Sync,
    ) -> Result<(), Error> {
        let quota = {
            let cx = crate::query::exec::Cx {
                tx: &mut *mem.tx,
                st: &mut *mem.st,
            };
            crate::query::exec::Workspace::quota(&cx)
        };
        let limit = quota / self.worker_count().max(1) as u64;
        let mut start = 0;
        while start < self.blocks {
            let end = (start + self.worker_count()).min(self.blocks);
            // Taken per round: the transaction's own reservation does not
            // change while the workers run, its thread waiting for them.
            let tx = TxLimit::of(mem.tx);
            let mut slots: Vec<Mutex<Option<Result<BlockRows, Error>>>> = Vec::new();
            for _ in start..end {
                let res = mem.tx.engine().core().pool.reserve(0)?;
                slots.push(Mutex::new(Some(Ok(BlockRows {
                    spool: RowSpool::new(mem.tx.engine().spill_dir(OP_KIND)),
                    budget: BlockBudget {
                        res,
                        limit,
                        used: 0,
                        tx: tx.clone(),
                        counted: 0,
                    },
                    buf: Vec::new(),
                }))));
            }
            let ran = self.run(start..end, |b| {
                let mut slot = slots[b - start]
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(Ok(mut rows)) = slot.take() {
                    *slot = Some(f(b, self.range(b), &mut rows).map(|()| rows));
                }
            });
            // The workers reserve without the statement: their peak joins
            // the statement's as an operator's reservation does (TS-25
            // Phases).
            mem.st.peak_memory = mem.st.peak_memory.max(tx.peak_held());
            ran?;
            for m in slots {
                let rows = m
                    .into_inner()
                    .unwrap_or_else(PoisonError::into_inner)
                    .expect("every block ran")?;
                out.append(mem, rows)?;
            }
            start = end;
        }
        Ok(())
    }

    fn run(&self, blocks: Range<usize>, f: impl Fn(usize) + Sync) -> Result<(), Error> {
        let first = blocks.start;
        let last = blocks.end;
        let next = AtomicUsize::new(first);
        let stop = AtomicBool::new(false);
        let failure: Mutex<Option<Error>> = Mutex::new(None);
        let fail = |e: Error| {
            stop.store(true, Ordering::Relaxed);
            failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(e);
        };
        let body = |_worker: usize| {
            loop {
                // Relaxed suffices: the counter only hands out distinct
                // block indexes; the scope's join orders the results.
                let b = next.fetch_add(1, Ordering::Relaxed);
                if b >= last || stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(c) = &self.check
                    && let Err(e) = c(0)
                {
                    fail(e);
                    return;
                }
                #[cfg(test)]
                super::trace::block(Some(b));
                f(b);
                #[cfg(test)]
                super::trace::block(None);
            }
        };
        #[cfg(test)]
        let key = self.probe.as_deref();
        #[cfg(not(test))]
        let key = None;
        let k = self.worker_count().min(last - first).max(1);
        if let Err(e) = workers(k, key, body) {
            fail(e);
        }
        match failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(e) => Err(e),
            None => self.status(),
        }
    }
}

/// The rows of one block of [`Sched::map_spooled`]: a [`RowSpool`] whose
/// memory is a reservation of the memory cap bounded per block.
pub(crate) struct BlockRows {
    pub(crate) spool: RowSpool,
    pub(crate) budget: BlockBudget,
    buf: Vec<u8>,
}

impl BlockRows {
    /// Appends `row`.
    ///
    /// # Errors
    ///
    /// The spool's storage errors (ENOSPC included); 51N72 when the cap
    /// refuses the spool's minimum.
    pub(crate) fn emit(&mut self, row: &[Value]) -> Result<(), Error> {
        self.buf.clear();
        crate::types::record::encode_row(row, &mut self.buf)
            .map_err(|_| crate::query::expr::internal("an algorithm row too large to spool"))?;
        Ok(self.spool.push(&self.buf, &mut self.budget)?)
    }
}

/// The transaction's memory limit as the worker threads see it (rmp #132,
/// FR-LIM-007): the limit, what the transaction held besides its
/// operators when the round started, and its operators' counter, which a
/// block's spool adds its reservation to and checks with one
/// compare-and-swap, so that concurrent blocks never pass the limit
/// together. The calling statement's [`Workspace`]s and
/// [`crate::query::exec::Held`]s count against the same counter, as
/// DataFusion's partitions grow one shared pool by compare-and-swap
/// (`GreedyMemoryPool::try_grow`, studied).
///
/// [`Workspace`]: crate::query::exec::Workspace
#[derive(Debug, Clone)]
pub(crate) struct TxLimit {
    limit: Option<u64>,
    fixed: u64,
    operators: crate::sync::Arc<crate::sync::atomic::AtomicU64>,
    /// The highest value of `operators` after an addition through this
    /// limit or one of its clones.
    peak: crate::sync::Arc<crate::sync::atomic::AtomicU64>,
}

impl TxLimit {
    /// The limit of `tx` now.
    pub(crate) fn of(tx: &crate::tx::Transaction) -> TxLimit {
        let operators = tx.operator_bytes.clone();
        let ops = operators.load(crate::sync::atomic::Ordering::Relaxed);
        TxLimit {
            limit: tx.memory_limit,
            fixed: tx.memory_held().saturating_sub(ops),
            operators,
            peak: crate::sync::Arc::new(crate::sync::atomic::AtomicU64::new(ops)),
        }
    }

    /// The most the transaction held through additions of this limit and
    /// its clones: its own share and the operator counter's peak.
    pub(crate) fn peak_held(&self) -> u64 {
        self.fixed
            .saturating_add(self.peak.load(crate::sync::atomic::Ordering::Relaxed))
    }

    /// Counts `bytes` more against the limit if the transaction then holds
    /// at most the limit less `spare`; else returns the limit.
    pub(crate) fn add(&self, bytes: u64, spare: u64) -> Result<(), u64> {
        use crate::sync::atomic::Ordering::Relaxed;
        // Relaxed suffices: the counter orders no other memory, and the
        // compare-and-swap alone keeps concurrent additions within the
        // limit.
        let Some(limit) = self.limit else {
            let now = self.operators.fetch_add(bytes, Relaxed);
            self.peak.fetch_max(now.saturating_add(bytes), Relaxed);
            return Ok(());
        };
        let mut now = self.operators.load(Relaxed);
        loop {
            let total = self
                .fixed
                .saturating_add(now)
                .saturating_add(bytes)
                .saturating_add(spare);
            if total > limit {
                return Err(limit);
            }
            match self
                .operators
                .compare_exchange_weak(now, now + bytes, Relaxed, Relaxed)
            {
                Ok(_) => {
                    self.peak.fetch_max(now + bytes, Relaxed);
                    return Ok(());
                }
                Err(seen) => now = seen,
            }
        }
    }

    /// Returns `bytes` counted earlier.
    pub(crate) fn sub(&self, bytes: u64) {
        self.operators
            .fetch_sub(bytes, crate::sync::atomic::Ordering::Relaxed);
    }
}

/// The budget of one block's spool: a reservation of the memory cap that
/// grants up to `limit` bytes, then refuses so that the spool writes to its
/// file; its minimum is granted past `limit` while the cap allows it. Every
/// byte it reserves is counted against the transaction's memory limit
/// ([`TxLimit`]): a growth is refused within
/// [`super::mem::HEADROOM`] of the limit, as a run's other spill
/// primitives are, and the minimum past the limit fails with 51N73.
#[derive(Debug)]
pub(crate) struct BlockBudget {
    res: crate::storage::memory::Reservation,
    limit: u64,
    used: u64,
    tx: TxLimit,
    /// Bytes added to the transaction's operator counter.
    counted: u64,
}

impl BlockBudget {
    /// Reserves `bytes`: first against the transaction's memory limit
    /// less `spare`, then from the cap. `Ok(false)` when the cap refuses;
    /// the limit's refusal is returned as the limit.
    fn reserve(&mut self, bytes: u64, spare: u64) -> Result<bool, u64> {
        self.tx.add(bytes, spare)?;
        if !self.res.try_extend(bytes) {
            self.tx.sub(bytes);
            return Ok(false);
        }
        self.counted += bytes;
        self.used = self.used.saturating_add(bytes);
        Ok(true)
    }
}

impl Budget for BlockBudget {
    type Error = crate::storage::error::Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool, Self::Error> {
        if self.used.saturating_add(bytes) > self.limit {
            return Ok(false);
        }
        Ok(self.reserve(bytes, super::mem::HEADROOM).unwrap_or(false))
    }

    fn must_grow(&mut self, bytes: u64) -> Result<(), Self::Error> {
        match self.reserve(bytes, 0) {
            Ok(true) => Ok(()),
            Ok(false) => Err(crate::storage::error::Error::MemoryLimit { requested: bytes }),
            Err(limit) => Err(crate::storage::error::Error::TransactionMemoryLimit { limit }),
        }
    }
}

impl Drop for BlockBudget {
    fn drop(&mut self) {
        self.tx.sub(self.counted);
    }
}

/// Runs `body` as `k` workers, each with its worker number, and waits for
/// them: worker 0 on the calling thread, the others as tasks of the
/// process-wide pool ([`crate::workers::run_shared`]; rmp #241 round 2:
/// a call of one worker touches no pool thread, and one of `k` wakes at
/// most `k - 1`), so at most `k` of the run's blocks are in flight.
/// `body` takes its blocks from a shared counter, so the workers that run
/// do every block: without a pool (its threads could not start) worker 0
/// alone runs the call, serially. Each task runs for the calling
/// statement (TS-08 Reuse accounting). Under test, each worker records
/// itself with the worker-count probe under `key`, and worker 0 of several
/// is a task of the pool too, so that its heap is measured
/// ([`probe::apart`]).
///
/// # Errors
///
/// None today; the signature keeps the callers' error path.
pub(crate) fn workers(
    k: usize,
    key: Option<&str>,
    body: impl Fn(usize) + Sync,
) -> Result<(), Error> {
    #[cfg(test)]
    let seen = probe::Scope::new(k);
    #[cfg(test)]
    let sink = super::trace::current();
    #[cfg(test)]
    let heap = std::sync::Mutex::new(probe::Heap::default());
    #[cfg(test)]
    let measured = |w| {
        let before = super::trace::current();
        super::trace::adopt(sink.clone());
        // The worker's heap peak (rmp #95 acceptance: a run's reservation
        // covers its heap growth, every worker).
        let info = allocation_counter::measure(|| body(w));
        heap.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .add(&info);
        super::trace::adopt(before);
    };
    #[cfg(not(test))]
    let _ = key;
    crate::workers::run_shared(k, None, |w| {
        #[cfg(test)]
        {
            seen.enter(w);
            match w {
                // Alone, the calling thread is measured by its caller.
                0 if k <= 1 => body(w),
                0 => probe::apart(|| measured(w), || body(w)),
                _ => measured(w),
            }
        }
        #[cfg(not(test))]
        body(w);
    });
    #[cfg(test)]
    heap.into_inner()
        .unwrap_or_else(PoisonError::into_inner)
        .take_over();
    #[cfg(test)]
    if let Some(key) = key {
        probe::record(key, seen.count());
    }
    Ok(())
}

/// The worker-count probe (rmp #61, FR-ALG-006): each worker task records
/// its worker number when it starts; a call's count is the number of
/// distinct workers that ran, at most the blocks in flight at once, and a
/// key keeps the largest count of its calls. Threads are not counted: the
/// pool's threads run the tasks of every run, and one thread may run
/// several tasks of a call one after the other. Keys are chosen by the caller (the database location for
/// a run), so tests running at the same time do not mix.
#[cfg(test)]
pub(crate) mod probe {
    use std::collections::{BTreeMap, HashSet};
    use std::sync::{Mutex, PoisonError};

    static COUNTS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

    /// The heap of one call's tasks on the pool's threads. The allocation
    /// counter is per thread, and the caller frees the results of the tasks:
    /// what a task leaves allocated is moved to the caller's count, as every
    /// call would otherwise lower it and hide as much real growth (rmp #416).
    /// The rest of a task's peak raises the caller's peak when the call ends,
    /// not the peak of the whole run, which may come later.
    #[derive(Default)]
    pub(crate) struct Heap {
        /// The bytes the tasks left allocated, or freed when negative.
        kept: i64,
        /// The sum of the tasks' peaks beyond what each left.
        beyond: u64,
    }

    /// Runs worker 0 of a call of several workers as a task of the pool. A
    /// measurement on the calling thread would add its peak to that thread's
    /// (`AllocationInfo::add_assign`), and without one the peak is unknown.
    /// Without a pool, `alone` runs on the calling thread, whose caller
    /// measures it: no other worker runs then.
    pub(crate) fn apart(task: impl FnOnce() + Send, alone: impl FnOnce()) {
        let Some(pool) = crate::workers::pool() else {
            return alone();
        };
        let statement = crate::storage::counters::statement();
        pool.in_place_scope(|s| {
            // As in `run_shared`: the pool's threads free what this allocates.
            allocation_counter::opt_out(|| {
                s.spawn(move |_| {
                    let _statement = crate::storage::counters::enter_statement(statement);
                    task();
                });
            });
        });
    }

    impl Heap {
        pub(crate) fn add(&mut self, task: &allocation_counter::AllocationInfo) {
            let left = u64::try_from(task.bytes_current).unwrap_or(0);
            let beyond = task.bytes_max.saturating_sub(left);
            self.kept += task.bytes_current;
            self.beyond += beyond;
        }

        /// Moves the bytes left to the calling thread's count, and raises that
        /// thread's peak to the call's: what it holds now, with the tasks'
        /// peaks all at once.
        pub(crate) fn take_over(self) {
            let size = usize::try_from(self.kept.unsigned_abs()).expect("a heap size");
            let peak = usize::try_from(self.beyond).expect("a heap size");
            // `black_box`: the compiler may drop an allocation nobody reads.
            let block = |n| std::hint::black_box(Vec::<u8>::with_capacity(n));
            if self.kept > 0 {
                let left = block(size);
                allocation_counter::opt_out(|| drop(left));
                drop(block(peak));
            } else {
                drop(block(peak));
                let mut freed = Vec::new();
                allocation_counter::opt_out(|| freed = block(size));
                drop(freed);
            }
        }
    }

    /// The workers (tasks) one call started.
    pub(crate) struct Scope(Mutex<HashSet<usize>>);

    impl Scope {
        /// For at most `workers` workers. The calling thread makes the set at
        /// its full size and drops it: the heap counts are per thread, and a
        /// set that a worker allocated would lower the caller's.
        pub(crate) fn new(workers: usize) -> Scope {
            Scope(Mutex::new(HashSet::with_capacity(workers)))
        }

        pub(crate) fn enter(&self, worker: usize) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(worker);
        }

        pub(crate) fn count(&self) -> usize {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
        }
    }

    pub(crate) fn record(key: &str, count: usize) {
        let mut m = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        let c = m.entry(key.to_string()).or_insert(0);
        *c = (*c).max(count);
    }

    /// The largest count recorded under `key` since the last call, which
    /// clears it.
    pub(crate) fn take(key: &str) -> Option<usize> {
        COUNTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
    }

    /// The rounds of the iterative entries (rmp #67), by key.
    static ROUNDS: Mutex<BTreeMap<String, Vec<(&'static str, usize)>>> =
        Mutex::new(BTreeMap::new());

    /// Records that a run under `key` took `rounds` rounds of `what`.
    pub(crate) fn record_rounds(key: &str, what: &'static str, rounds: usize) {
        ROUNDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.to_string())
            .or_default()
            .push((what, rounds));
    }

    /// The rounds recorded under `key` since the last call, which clears
    /// them.
    pub(crate) fn take_rounds(key: &str) -> Vec<(&'static str, usize)> {
        ROUNDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gqlstatus::codes;

    #[test]
    fn block_sizes() {
        assert_eq!(block_size(0), 1);
        assert_eq!(block_size(1), 1);
        assert_eq!(block_size(64), 1);
        assert_eq!(block_size(65), 2);
        assert_eq!(block_size(64 * 4096), 4096);
        assert_eq!(block_size(usize::MAX / 2), 4096);
        let cap = crate::workers::cap;
        let s = Sched::new(130, 4, true, None);
        assert_eq!((s.blocks(), s.workers()), (44, cap(4)));
        assert_eq!(s.range(43), 129..130);
        assert_eq!(Sched::new(1, 16, true, None).workers(), 1);
        assert_eq!(Sched::new(2, 16, true, None).workers(), cap(2));
        assert_eq!(Sched::new(5000, 64, true, None).workers(), cap(64));
        assert_eq!(Sched::new(500, 16, false, None).workers(), 1);
        assert_eq!(Sched::new(0, 4, true, None).blocks(), 0);
    }

    /// The heap of a call is at its peak while the call runs: it is not added
    /// to what the caller allocates later, and nothing of it is missed.
    #[test]
    fn a_calls_heap_peak_is_not_added_to_a_later_one() {
        let task = allocation_counter::AllocationInfo {
            bytes_current: 100,
            bytes_max: 300,
            ..Default::default()
        };
        let info = |later: usize| {
            allocation_counter::measure(|| {
                let mut heap = probe::Heap::default();
                heap.add(&task);
                heap.add(&task);
                heap.take_over();
                drop(std::hint::black_box(Vec::<u8>::with_capacity(later)));
            })
        };
        // What the two tasks left, and their peaks beyond it.
        assert_eq!(info(0).bytes_max, 200 + 400);
        assert_eq!(info(300).bytes_max, 600);
        assert_eq!(info(700).bytes_max, 900);
        assert_eq!(info(700).bytes_current, 200);
    }

    /// The peak of a call is the sum of what its workers had, also when they
    /// differ: no worker's peak stands for another's.
    #[test]
    fn a_calls_heap_peak_is_the_sum_of_its_workers() {
        const KIB: usize = 1 << 10;
        for (caller, other) in [(64 * KIB, 4096 * KIB), (4096 * KIB, 64 * KIB)] {
            let info = allocation_counter::measure(|| {
                workers(2, None, |w| {
                    let n = if w == 0 { caller } else { other };
                    drop(std::hint::black_box(Vec::<u8>::with_capacity(n)));
                })
                .expect("the workers");
            });
            // Without a pool the calling thread runs alone.
            let ran = if crate::workers::cap(2) < 2 {
                caller
            } else {
                caller + other
            };
            let peak = usize::try_from(info.bytes_max).expect("a peak");
            assert!((ran..ran + 16 * KIB).contains(&peak), "{peak}, not {ran}");
        }
    }

    /// Results come back in block order however the workers interleave;
    /// `fill` hands each block its own part of the output.
    #[test]
    fn block_order_and_fill() {
        for c in [1, 3, 16] {
            let s = Sched::new(1000, c, true, None);
            let got = s.map(|b, r| (b, r.start)).unwrap();
            assert!(
                got.iter()
                    .enumerate()
                    .all(|(i, (b, st))| i == *b && *st == i * 16)
            );
            let mut out = vec![0usize; 1000];
            let lens = s
                .fill(&mut out, |_, r, part| {
                    for (x, v) in part.iter_mut().zip(r.clone()) {
                        *x = v * 2;
                    }
                    part.len()
                })
                .unwrap();
            assert_eq!(lens.iter().sum::<usize>(), 1000);
            assert!(out.iter().enumerate().all(|(i, x)| *x == 2 * i));
        }
    }

    /// `fold` merges the block results in block order, whatever the
    /// number of workers (and so of waves); `resized` keeps the run's
    /// `concurrency`.
    #[test]
    fn fold_in_block_order() {
        let sum = |c: usize| {
            let s = Sched::new(1000, c, true, None);
            let mut acc = (0.0f64, Vec::new());
            s.fold(
                &mut acc,
                |b, r| (b, r.map(|v| 1.0 / (v as f64 + 1.0)).sum::<f64>()),
                |acc, (b, x)| {
                    acc.0 += x;
                    acc.1.push(b);
                },
            )
            .unwrap();
            acc
        };
        let one = sum(1);
        assert_eq!(one.1, (0..63).collect::<Vec<_>>());
        for c in [2, 5, 16] {
            let other = sum(c);
            assert_eq!(other.0.to_bits(), one.0.to_bits());
            assert_eq!(other.1, one.1);
        }
        let s = Sched::new(1000, 3, true, None).resized(10);
        assert_eq!((s.blocks(), s.workers()), (10, crate::workers::cap(3)));
        assert_eq!(Sched::new(1000, 3, false, None).resized(10).workers(), 1);
    }

    /// The first failed check stops the run with its error.
    #[test]
    fn a_failed_check_stops_the_run() {
        let calls = AtomicUsize::new(0);
        let check: Check =
            std::sync::Arc::new(|_| Err(Error::new(codes::C25N14, "transaction terminated")));
        let s = Sched::new(1000, 4, true, Some(check));
        let e = s
            .map(|_, _| calls.fetch_add(1, Ordering::Relaxed))
            .unwrap_err();
        assert_eq!(e.code(), "25N14");
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// rmp #416: the calling thread's allocation count follows what the
    /// calls leave allocated, whichever thread allocated it: nothing when the
    /// results are dropped, however many calls a run makes, and their size
    /// when they are kept.
    #[test]
    fn the_callers_heap_count_follows_the_results_of_many_calls() {
        const CALLS: usize = 1_000;
        const BYTES: usize = 64;
        for k in [1, 4] {
            let s = Sched::new(8, k, true, None);
            let call = || s.map(|_, _| vec![0_u8; BYTES]).unwrap();
            call();
            let dropped = allocation_counter::measure(|| {
                for _ in 0..CALLS {
                    call();
                }
            });
            assert_eq!(dropped.bytes_current, 0, "{k} workers: {dropped:?}");
            assert!(dropped.bytes_max < 16 << 10, "{k} workers: {dropped:?}");
            let mut all = Vec::with_capacity(CALLS);
            let kept = allocation_counter::measure(|| {
                for _ in 0..CALLS {
                    all.push(call());
                }
            });
            let blocks: usize = all.iter().map(Vec::len).sum();
            assert!(
                kept.bytes_current >= (blocks * BYTES) as i64,
                "{k} workers, {blocks} blocks: {kept:?}"
            );
        }
    }

    /// Without a pool (its threads could not start) a parallel run runs
    /// serially on the calling thread with the same results, instead of
    /// failing (rmp #241 review, FINDING 2228).
    #[test]
    fn no_pool_runs_serially() {
        let want = Sched::new(1000, 4, true, None)
            .map(|b, r| (b, r.start))
            .unwrap();
        crate::workers::NO_POOL.with(|c| c.set(true));
        let s = Sched::new(1000, 4, true, None);
        let caller = std::thread::current().id();
        let got = s.map(|b, r| {
            assert_eq!(std::thread::current().id(), caller);
            (b, r.start)
        });
        crate::workers::NO_POOL.with(|c| c.set(false));
        assert_eq!(s.workers(), 1);
        assert_eq!(got.unwrap(), want);
    }

    /// Block generators are reproducible and distinct per block.
    #[test]
    fn block_generators() {
        use rand::Rng;
        let a: u64 = rng(7, 3).next_u64();
        assert_eq!(a, rng(7, 3).next_u64());
        assert_ne!(a, rng(7, 4).next_u64());
        assert_ne!(a, rng(8, 3).next_u64());
    }
}

/// rmp #132 (FR-LIM-007): the spools of [`Sched::map_spooled`]'s blocks
/// count against the transaction's memory limit.
#[cfg(test)]
mod limit_tests {
    use super::Sched;
    use crate::algo::OutRows;
    use crate::algo::mem::{HEADROOM, Mem};
    use crate::query::binder::SessionCtx;
    use crate::query::exec::{Counters, State};
    use crate::storage::spill::WRITE_BUFFER;
    use crate::sync::atomic::Ordering;
    use crate::tx::Isolation;
    use crate::tx::tests::{CAP, db_with_cap};
    use crate::types::Value;
    use std::sync::atomic::{AtomicBool, AtomicU64};

    fn state() -> State {
        State {
            width: 0,
            params: Vec::new(),
            graphs: Vec::new(),
            graph_ids: Vec::new(),
            late: Vec::new(),
            dropped: false,
            graph_types: Vec::new(),
            args: Vec::new(),
            ledger: Default::default(),
            spare_args: Vec::new(),
            tables: Vec::new(),
            constants: Vec::new(),
            pins: Default::default(),
            once: Vec::new(),
            sub_values: Vec::new(),
            subs: Vec::new(),
            levels: 0,
            now: crate::types::temporal::now(),
            session: SessionCtx::new(crate::test_support::OWNER),
            check: None,
            iterations: 0,
            scan_rows: 0,
            type_checks: 0,
            counters: Counters::default(),
            external: Default::default(),
            warnings: Vec::new(),
            peak_memory: 0,
            profile: None,
            algo_phases: Default::default(),
            elements: None,
            adjacency: Default::default(),
            label_sets: Default::default(),
        }
    }

    /// Nodes of the run: 64 blocks of 128, on 4 workers.
    const N: usize = 8_192;

    /// What one spooled run gave: its rows or its error code, the most
    /// bytes one block's spool added to the transaction's operator
    /// counter, whether the counter rose by at least that much during
    /// every block, and whether a block's spool went to its file.
    struct Ran {
        rows: Result<Vec<Vec<Value>>, String>,
        counted: u64,
        seen: bool,
        spilled: bool,
    }

    /// Runs `map_spooled` over [`N`] nodes, each block emitting three rows
    /// of about 100 bytes per node, in a snapshot transaction whose memory
    /// limit is what it holds plus `room` (`None`: no limit). Checks that
    /// the operator counter is back at its start afterwards.
    fn spooled(e: &crate::storage::engine::Engine, room: Option<u64>) -> Ran {
        let mut tx = e.begin(Isolation::Snapshot).unwrap();
        tx.memory_limit = room.map(|r| tx.memory_held() + r);
        let ops = tx.operator_bytes.clone();
        let start = ops.load(Ordering::Relaxed);
        let counted = AtomicU64::new(0);
        let seen = AtomicBool::new(true);
        let spilled = AtomicBool::new(false);
        let mut st = state();
        let rows = {
            let mut mem = Mem::new(&mut tx, &mut st);
            let sched = Sched::new(N, 4, true, None);
            let mut out = OutRows::new();
            let text = "x".repeat(90);
            let r = sched.map_spooled(&mut mem, &mut out, |_, range, rows| {
                // Within a round the counter only rises (spools are
                // released after it), so it rises by at least what this
                // block's spool added while the block runs.
                let before = ops.load(Ordering::Relaxed);
                for v in range {
                    for k in 0..3 {
                        rows.emit(&[Value::Int((3 * v + k) as i64), Value::string(&text)])?;
                    }
                }
                let rose = ops.load(Ordering::Relaxed) - before;
                let own = rows.budget.counted;
                if own == 0 || rose < own {
                    seen.store(false, Ordering::Relaxed);
                }
                counted.fetch_max(own, Ordering::Relaxed);
                spilled.fetch_or(rows.spool.spilled(), Ordering::Relaxed);
                Ok(())
            });
            drop(mem);
            r.map(|()| out.rows(e.pool()))
                .map_err(|err| err.code().to_string())
        };
        assert_eq!(
            ops.load(Ordering::Relaxed),
            start,
            "the operator counter is back at its start"
        );
        drop(tx);
        Ran {
            rows,
            counted: counted.into_inner(),
            seen: seen.into_inner(),
            spilled: spilled.into_inner(),
        }
    }

    /// Under an operator quota no spool reaches: without a limit the
    /// blocks' spools stay in memory and their reservations show on the
    /// transaction's operator counter; with room
    /// for the spools' minimums but not their growth (within
    /// [`HEADROOM`]), every block's spool spills and the rows are the
    /// same, in the same order; with room below one spool's minimum (its
    /// file's write buffer), the run fails with 51N73. The counter returns
    /// to its start in every case.
    #[test]
    fn worker_spools_count_against_the_transaction_limit() {
        let (_d, e) = db_with_cap(CAP);
        // A quota no spool reaches, so that only the transaction's limit
        // can send a spool to its file.
        *e.core().spill_quota_override.lock().unwrap() = Some(64 << 20);
        let free = spooled(&e, None);
        let all = free.rows.expect("no limit");
        assert_eq!(all.len(), 3 * N);
        assert!(
            all.iter()
                .enumerate()
                .all(|(i, r)| r[0] == Value::Int(i as i64))
        );
        assert!(!free.spilled, "the spools fit their share of Q_op");
        assert!(free.seen, "every block spool counted on the transaction");
        assert!(free.counted >= 4096, "{} B", free.counted);
        let tight = spooled(&e, Some(HEADROOM + 6 * WRITE_BUFFER as u64));
        assert!(tight.spilled, "the spools went to their files");
        assert!(tight.seen, "every block spool counted on the transaction");
        assert_eq!(tight.rows.as_deref().ok(), Some(&all[..]), "same rows");
        let none = spooled(&e, Some(WRITE_BUFFER as u64 / 2));
        assert_eq!(none.rows.err().as_deref(), Some("51N73"));
        println!(
            "worker spools: counted {} B in memory, {} B under a tight limit",
            free.counted, tight.counted
        );
    }
}
