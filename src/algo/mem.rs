//! The memory of an algorithm run ([TS-25] Memory; rmp #63).
//!
//! A run holds one reservation from the memory accountant for its
//! projection and state, from the projection's first array to the end of
//! the computation, in the shape of a blocking operator's
//! ([`Held::grow`], `src/query/exec/mod.rs`): reserved in chunks of at
//! least [`crate::query::exec::CHUNK`] bytes, each checked first against
//! the transaction's memory limit (51N73) and then by the buffer pool,
//! which evicts before it refuses (51N72). Arrays grow only through
//! [`Mem::push`] and [`Mem::vec`], which reserve before they allocate, so
//! the reservation always covers the capacity of every array. Not
//! charged: the moment of a reallocation, when an array's old buffer is
//! still held beside its new one, and the copy of one scan chunk
//! ([`super::projection::SCAN_CHUNK`] entries).
//!
//! [TS-25]: ../../docs/technical-spec/algorithms.md

use crate::error::Error;
use crate::query::exec::{Check, Cx, Held, State, Workspace};
use crate::storage::spill::Budget;
use crate::storage::spill::array::{FreeMem, Taken};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::sched::TxLimit;
use crate::tx::Transaction;

/// Bytes of the transaction's memory limit that a spill primitive of a run
/// (a projection or derived-graph sort, the output spool) leaves free when
/// it grows past its minimum, and that the worker reduction leaves free:
/// the steps after it need their own minimums (the next sort, the output
/// spool's write buffer, the `CALL` operator's batch of rows, TS-20), and
/// a primitive that took the last of the limit would fail them with 51N73.
pub(crate) const HEADROOM: u64 = 512 << 10;

/// The smallest number of elements an array grows by.
const MIN_GROWTH: usize = 1024;

/// The memory, transaction and statement of a run (module documentation).
pub(crate) struct Mem<'r> {
    pub(crate) tx: &'r mut Transaction,
    pub(crate) st: &'r mut State,
    held: Held,
    share: Share,
}

/// A run's use of the free part of the cap ([`Mem::free_share`]), kept
/// between the steps of the bench API (`crate::bench`).
#[derive(Debug, Clone)]
pub(crate) struct Share {
    /// Whether the run may take memory from it.
    on: bool,
    /// Set once memory was taken from it, by the caches of a projection
    /// too, which share the flag as long as they live.
    took: Arc<AtomicBool>,
}

impl Default for Share {
    fn default() -> Share {
        Share {
            on: true,
            took: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl<'r> Mem<'r> {
    /// A run's memory, with nothing reserved yet.
    pub(crate) fn new(tx: &'r mut Transaction, st: &'r mut State) -> Mem<'r> {
        Mem {
            tx,
            st,
            held: Held::default(),
            share: Share::default(),
        }
    }

    /// A run's memory that continues reservation `held` and the use `share`
    /// of the free part of an earlier step of the same run (the bench API's
    /// compute step, `crate::bench`).
    #[cfg(feature = "bench")]
    pub(crate) fn resume(
        tx: &'r mut Transaction,
        st: &'r mut State,
        held: Held,
        share: Share,
    ) -> Mem<'r> {
        Mem {
            tx,
            st,
            held,
            share,
        }
    }

    /// The run's use of the free part, for its next step ([`Mem::resume`]).
    #[cfg(feature = "bench")]
    pub(crate) fn share(&self) -> Share {
        self.share.clone()
    }

    /// The bytes the run's reservation holds for its arrays now.
    #[cfg(feature = "bench")]
    pub(crate) fn used(&self) -> u64 {
        self.held.used()
    }

    /// A reservation of `keep` bytes for a result the run returns while it
    /// goes on, reserved beside the run's own (the bench API's rows, which
    /// keep the projection for the next compute step).
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    #[cfg(feature = "bench")]
    pub(crate) fn split(&mut self, keep: usize) -> Result<Held, Error> {
        let mut out = Held::default();
        let mut cx = Cx {
            tx: self.tx,
            st: self.st,
        };
        out.grow(&mut cx, keep as u64)?;
        Ok(out)
    }

    /// Reserves `bytes` more for the run.
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap refuses; 51N73 beyond the transaction's
    /// memory limit.
    pub(crate) fn grow(&mut self, bytes: usize) -> Result<(), Error> {
        let mut cx = Cx {
            tx: self.tx,
            st: self.st,
        };
        self.held.grow(&mut cx, bytes as u64)
    }

    /// Whether `bytes` more would be granted now: within the transaction's
    /// memory limit less [`HEADROOM`], and within the cap, the pool evicting
    /// first (the probe of the worker reduction, design Q5 §5.5). Nothing
    /// stays reserved.
    pub(crate) fn fits(&mut self, bytes: usize) -> bool {
        let bytes = bytes as u64;
        if self
            .tx
            .check_memory(bytes.saturating_add(HEADROOM))
            .is_err()
        {
            return false;
        }
        self.tx.engine().core().pool.reserve(bytes).is_ok()
    }

    /// A vector of `n` copies of `x`, reserved first.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn vec<T: Clone>(&mut self, n: usize, x: T) -> Result<Vec<T>, Error> {
        self.grow(n.saturating_mul(size_of::<T>()))?;
        Ok(vec![x; n])
    }

    /// Pushes `x` onto `v`, reserving the growth of its capacity first.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn push<T>(&mut self, v: &mut Vec<T>, x: T) -> Result<(), Error> {
        if v.len() == v.capacity() {
            let add = v.capacity().max(MIN_GROWTH);
            // The new capacity, while the old buffer is still held by the
            // move: `add` for the growth and `capacity` for the copy.
            self.grow((add + v.capacity()).saturating_mul(size_of::<T>()))?;
            v.reserve_exact(add);
        }
        v.push(x);
        Ok(())
    }

    /// Pushes `x` onto `h`, reserving the growth of its capacity first, as
    /// [`Mem::push`] (a heap whose length depends on the data, rmp #175).
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn push_heap<T: Ord>(
        &mut self,
        h: &mut std::collections::BinaryHeap<T>,
        x: T,
    ) -> Result<(), Error> {
        if h.len() == h.capacity() {
            let add = h.capacity().max(MIN_GROWTH);
            self.grow((add + h.capacity()).saturating_mul(size_of::<T>()))?;
            h.reserve_exact(add);
        }
        h.push(x);
        Ok(())
    }

    /// The budget of a spill primitive of the run (a projection or
    /// derived-graph sort, design Q5 §5.2; the output spool): operator
    /// workspace `ws`, which refuses past Q_op, or within [`HEADROOM`] of
    /// the transaction's memory limit, so that the primitive spills. The
    /// primitives charge the move of a growing buffer themselves (the old
    /// and the new allocation, rmp #95, #133).
    pub(crate) fn budget<'a>(&'a mut self, ws: &'a mut Workspace) -> RunBudget<'a, 'r> {
        RunBudget {
            mem: self,
            ws,
            extra: None,
        }
    }

    /// [`Mem::budget`], and past Q_op, memory taken from the free part of
    /// the cap through `free` and held in `held` (rmp #240 round 2: a
    /// projection or derived-graph sort spilled at Q_op whatever the
    /// memory free, FINDING 2247).
    pub(crate) fn budget_free<'a>(
        &'a mut self,
        ws: &'a mut Workspace,
        free: &'a Arc<dyn FreeMem>,
        held: &'a mut Option<Taken>,
    ) -> RunBudget<'a, 'r> {
        RunBudget {
            mem: self,
            ws,
            extra: Some((free, held)),
        }
    }

    /// Whether a run that failed with `err` runs again on disk: it held
    /// memory of the free part of the cap (its arrays, caches or sorts; rmp
    /// #240 round 2) and then found too little for the rest of its build or
    /// its computation, and memory held in arrays cannot be given back.
    pub(crate) fn retries(&self, err: &Error) -> bool {
        matches!(err.code(), "51N72" | "51N73")
            && self.share.on
            && self.share.took.load(Ordering::Relaxed)
    }

    /// Runs `attempt`, and once more on disk if it fails as
    /// [`Mem::retries`] says.
    ///
    /// # Errors
    ///
    /// Those of the last run of `attempt`.
    pub(crate) fn or_on_disk<T>(
        &mut self,
        attempt: impl Fn(&mut Mem<'r>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        match attempt(self) {
            Err(err) if self.retries(&err) => {
                self.no_free();
                attempt(self)
            }
            r => r,
        }
    }

    /// Takes no memory from the free part of the cap from now on, and
    /// releases the run's reservation: the run on disk exactly as before
    /// rmp #240 round 2, after an attempt that held memory failed for want
    /// of it and dropped everything it held ([`Mem::or_on_disk`]).
    pub(crate) fn no_free(&mut self) {
        self.share.on = false;
        // The failed attempt's arrays and state are gone.
        self.held.release();
    }

    /// The free part of the cap this run may take memory from
    /// ([`FreeShare`]).
    pub(crate) fn free_share(&self) -> Arc<FreeShare> {
        let core = self.tx.engine().core();
        let a = core.accountant.clone();
        #[allow(unused_mut)]
        let mut keep = a.cap() / FREE_KEPT;
        if !self.share.on {
            keep = u64::MAX;
        }
        #[cfg(test)]
        if core.free_off.load(std::sync::atomic::Ordering::Relaxed)
            || core
                .spill_quota_override
                .lock()
                .unwrap_or_else(crate::sync::PoisonError::into_inner)
                .is_some()
        {
            keep = u64::MAX;
        }
        // At most half of what the cap has free now, so that the rest of
        // the run (its state, its output, a write-back) keeps the other
        // half; under a transaction memory limit, at most a sixteenth of
        // it, as an operator workspace (TS-08 Quotas).
        let most = (a.cap().saturating_sub(a.used()) / 2)
            .min(self.tx.memory_limit.map_or(u64::MAX, |l| l / FREE_KEPT));
        Arc::new(FreeShare {
            accountant: a,
            keep: AtomicU64::new(keep),
            state: AtomicU64::new(0),
            most,
            taken: AtomicU64::new(0),
            took: self.share.took.clone(),
            tx: TxLimit::of(self.tx),
        })
    }

    /// The statement's status check, for the workers.
    pub(crate) fn check(&self) -> Option<Check> {
        self.st.check.clone()
    }

    /// Fails once the statement is stopped (25N14).
    ///
    /// # Errors
    ///
    /// As above.
    pub(crate) fn check_now(&self) -> Result<(), Error> {
        match &self.st.check {
            Some(c) => c(self.st.iterations),
            None => Ok(()),
        }
    }

    /// The bytes the run has reserved (the laboratory record).
    #[cfg(test)]
    pub(crate) fn reserved(&self) -> u64 {
        self.held.peak()
    }

    /// Ends the run and keeps `keep` bytes of its reservation for the rows
    /// it returns, which [`Mem::grow`] already charged; the rest is
    /// released.
    pub(crate) fn keep(mut self, keep: usize) -> Held {
        self.held.shrink_to(keep as u64);
        std::mem::take(&mut self.held)
    }

    /// Ends the run's reservation and returns one of `keep` bytes for the
    /// result the run returns, reserved before the run's is released, so
    /// that the accountant never counts less than is allocated.
    ///
    /// # Errors
    ///
    /// As [`Mem::grow`].
    pub(crate) fn finish(mut self, keep: usize) -> Result<Held, Error> {
        let mut out = Held::default();
        let mut cx = Cx {
            tx: self.tx,
            st: self.st,
        };
        out.grow(&mut cx, keep as u64)?;
        self.held.release();
        Ok(out)
    }
}

/// A spill primitive's budget in a run ([`Mem::budget`]).
pub(crate) struct RunBudget<'a, 'r> {
    mem: &'a mut Mem<'r>,
    ws: &'a mut Workspace,
    /// The free part of the cap and what was taken from it
    /// ([`Mem::budget_free`]).
    extra: Option<(&'a Arc<dyn FreeMem>, &'a mut Option<Taken>)>,
}

/// The share of the cap that memory taken from its free part leaves
/// unreserved: a sixteenth, an operator quota's (TS-08 Quotas), so that
/// another operator still gets its quota without evicting, and an
/// operator does not take the cap's last bytes (rmp #90, DECISION 839).
pub(crate) const FREE_KEPT: u64 = 16;

/// The free part of the memory cap a run may take memory from (rmp #240
/// round 2, A5 and A8): a reservation of the accountant without eviction
/// (`MemoryAccountant::try_reserve`: a compare-and-swap on the reserved
/// total, so concurrent transactions never pass the cap together),
/// granted only while it leaves the cap's `keep` bytes unreserved and
/// within the transaction's memory limit less [`HEADROOM`] ([`TxLimit`],
/// whose operator counter it adds to). When it refuses, the caller does
/// what it did before: a sort spills, a block is read from its file, an
/// array goes to its file.
#[derive(Debug)]
pub(crate) struct FreeShare {
    accountant: crate::sync::Arc<crate::storage::memory::MemoryAccountant>,
    /// Bytes of the cap left unreserved: a sixteenth of the cap
    /// ([`FREE_KEPT`]).
    keep: AtomicU64,
    /// Bytes the run keeps for its state, left unreserved in the cap and
    /// within the transaction's memory limit ([`FreeShare::keep_more`]).
    state: AtomicU64,
    /// The most taken at once: half of the cap's free part when the share
    /// was created, and a sixteenth of the transaction's memory limit when
    /// it has one.
    most: u64,
    /// Bytes taken now.
    taken: AtomicU64,
    /// The run's flag of memory taken ([`Share`]).
    took: Arc<AtomicBool>,
    tx: TxLimit,
}

impl FreeShare {
    /// Keeps `bytes` more of the cap and of the transaction's memory
    /// limit unreserved (the state of the run's computation, once its
    /// node count is known).
    pub(crate) fn keep_more(&self, bytes: u64) {
        self.state.fetch_add(bytes, Ordering::Relaxed);
    }
}

impl FreeMem for FreeShare {
    fn take(&self, bytes: u64) -> Option<crate::storage::memory::Reservation> {
        let a = &self.accountant;
        // Relaxed: bounds read once per request; the reservation's
        // compare-and-swap alone keeps the cap.
        let state = self.state.load(Ordering::Relaxed);
        let keep = self.keep.load(Ordering::Relaxed).saturating_add(state);
        if a.cap().saturating_sub(a.used()) < bytes.saturating_add(keep) {
            return None;
        }
        if self
            .taken
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes)
            > self.most
        {
            self.taken.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        if self.tx.add(bytes, HEADROOM.saturating_add(state)).is_err() {
            self.taken.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        let r = a.try_reserve(bytes);
        match r {
            Some(_) => self.took.store(true, Ordering::Relaxed),
            None => {
                self.tx.sub(bytes);
                self.taken.fetch_sub(bytes, Ordering::Relaxed);
            }
        }
        r
    }

    fn give(&self, bytes: u64) {
        self.tx.sub(bytes);
        self.taken.fetch_sub(bytes, Ordering::Relaxed);
    }
}

impl Budget for RunBudget<'_, '_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool, Error> {
        if self
            .mem
            .tx
            .check_memory(bytes.saturating_add(HEADROOM))
            .is_err()
        {
            return Ok(false);
        }
        let mut cx = Cx {
            tx: &mut *self.mem.tx,
            st: &mut *self.mem.st,
        };
        if self.ws.try_grow(&mut cx, bytes)? {
            return Ok(true);
        }
        // PERF: past Q_op, memory the cap has free (rmp #240 round 2).
        let Some((free, held)) = &mut self.extra else {
            return Ok(false);
        };
        let Some(t) = Taken::take(free, bytes) else {
            return Ok(false);
        };
        match held {
            Some(h) => h.absorb(t),
            None => **held = Some(t),
        }
        cx.st.peak_memory = cx.st.peak_memory.max(cx.tx.memory_held());
        Ok(true)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<(), Error> {
        let mut cx = Cx {
            tx: &mut *self.mem.tx,
            st: &mut *self.mem.st,
        };
        self.ws.must_grow(&mut cx, bytes)
    }

    fn tick(&mut self) -> Result<(), Error> {
        self.mem.st.tick()
    }
}
