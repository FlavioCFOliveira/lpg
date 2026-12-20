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
}

impl<'r> Mem<'r> {
    /// A run's memory, with nothing reserved yet.
    pub(crate) fn new(tx: &'r mut Transaction, st: &'r mut State) -> Mem<'r> {
        Mem {
            tx,
            st,
            held: Held::default(),
        }
    }

    /// A run's memory that continues reservation `held` of an earlier
    /// step of the same run (the bench API's compute step, `crate::bench`).
    #[cfg(feature = "bench")]
    pub(crate) fn with_held(tx: &'r mut Transaction, st: &'r mut State, held: Held) -> Mem<'r> {
        Mem { tx, st, held }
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
        RunBudget { mem: self, ws }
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
        self.ws.try_grow(&mut cx, bytes)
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
