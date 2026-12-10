//! Streaming transaction cursors (TS-14 Cursors, design D9, rmp #81).
//!
//! A [`TxCursor`] reads one key range of one tree as the transaction's
//! snapshot sees it, with the transaction's own writes merged, one entry
//! per [`TxCursor::next`] call. It holds at most one leaf's copied entries
//! and one value ([`LeafScan`]), whatever the size of the range, and
//! reserves those bytes from the buffer pool and against the transaction's
//! memory limit while it lives.
//!
//! - **Snapshot.** Of the entries of one base key, the first the snapshot
//!   sees is returned (TS-06 Version entries; [`SnapshotRule`]).
//! - **Own writes.** The write set's entries of the range are merged in key
//!   order; for a key in both, the write wins, and a delete hides the key.
//!   The cursor borrows the transaction, so the write set cannot change
//!   while it reads. A caller that writes while it iterates (a node delete)
//!   reads in chunks and starts a new cursor after the last key of each.
//! - **Reads** (serializable). Before an entry is returned, the read
//!   interval `[lo, key ‖ 0x00)` is recorded, widened as the cursor moves;
//!   when the range is done, `[lo, hi)`. A caller that stops early has
//!   recorded exactly what it read.
//! - **Page reuse.** The leaf scan registers again every
//!   [`crate::storage::btree::scan::REREGISTER_LEAVES`] leaves; the
//!   registration is withdrawn when the cursor is dropped. A cursor never
//!   outlives the call that made it, so no registration is held while a
//!   statement waits for its caller to pull (PostgreSQL drops its leaf pin
//!   for idle cursors for the same reason, R-PG @ `71e406c`
//!   `src/backend/access/nbtree/README:450-455`).

use std::ops::Bound;

use super::conflict::Interval;
use super::{Isolation, Transaction};
use crate::storage::btree::Tree;
use crate::storage::btree::node::common_prefix;
use crate::storage::btree::scan::{LeafScan, SnapshotRule};
use crate::storage::error::Result;
use crate::storage::memory::Reservation;
use crate::sync::atomic::Ordering;

/// How a cursor reads the buffer pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanMode {
    /// A range read: pages enter the pool as for any read.
    Normal,
    /// A whole-tree read (integrity counts, exports, projections): its
    /// pages go through a ring of the buffer pool (TS-08 Ring,
    /// [`LeafScan::bulk`]).
    Bulk,
}

/// A streaming cursor over a key range of a tree (module documentation).
pub(crate) struct TxCursor<'t> {
    tx: &'t mut Transaction,
    tree: Tree,
    lo: Vec<u8>,
    hi: Option<Vec<u8>>,
    /// The committed side; `None` when the tree has none for this
    /// snapshot or once it is exhausted.
    scan: Option<LeafScan>,
    rule: SnapshotRule,
    /// Whether `ck` and `cv` hold the next committed entry, read ahead.
    peek: bool,
    ck: Vec<u8>,
    cv: Vec<u8>,
    /// Whether the write set holds entries of the range.
    own: bool,
    /// The write-set position: entries at (`own_inclusive`) or above it
    /// are still to merge.
    own_pos: (u64, Vec<u8>),
    own_inclusive: bool,
    /// The entry returned last.
    key: Vec<u8>,
    value: Vec<u8>,
    /// A buffer for the interval bound `key ‖ 0x00`.
    bound: Vec<u8>,
    /// Whether the cursor's read interval is recorded.
    recorded: bool,
    /// The bytes held, reserved from the pool and counted in the
    /// transaction's operator bytes.
    charge: Option<Reservation>,
    held: u64,
    /// Page-reuse registrations taken by leaf scans that have ended.
    registrations: u64,
    done: bool,
}

impl Transaction {
    /// A cursor over the keys `k` of `tree` with `lo <= k` and, if `hi` is
    /// given, `k < hi`, as the snapshot sees them with this transaction's
    /// writes merged (module documentation).
    ///
    /// # Errors
    ///
    /// [`crate::storage::error::Error::Aborted`];
    /// [`crate::storage::error::Error::TreeDropped`];
    /// [`crate::storage::error::Error::MemoryLimit`] for the read set,
    /// which aborts.
    pub(crate) fn cursor(
        &mut self,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        mode: ScanMode,
    ) -> Result<TxCursor<'_>> {
        self.active()?;
        self.use_tree(tree, false)?;
        let committed = !(tree.is_pending() || self.hidden(tree.id()));
        let common = hi.map_or(0, |h| common_prefix(lo, h));
        let own = self
            .writes
            .range((tree.id(), lo.to_vec())..)
            .next()
            .is_some_and(|((t, k), _)| *t == tree.id() && hi.is_none_or(|h| k.as_slice() < h));
        Ok(TxCursor {
            tree,
            lo: lo.to_vec(),
            hi: hi.map(<[u8]>::to_vec),
            scan: committed.then(|| {
                let scan = LeafScan::new(tree, &lo[..common], lo);
                match mode {
                    ScanMode::Normal => scan,
                    ScanMode::Bulk => scan.bulk(),
                }
            }),
            rule: SnapshotRule::new(self.snapshot, hi),
            peek: false,
            ck: Vec::new(),
            cv: Vec::new(),
            own,
            own_pos: (tree.id(), lo.to_vec()),
            own_inclusive: true,
            key: Vec::new(),
            value: Vec::new(),
            bound: Vec::new(),
            recorded: false,
            charge: None,
            held: 0,
            registrations: 0,
            done: false,
            tx: self,
        })
    }
}

impl TxCursor<'_> {
    /// The next entry, as `(key, value)`, or `None` when the range is done.
    ///
    /// # Errors
    ///
    /// Storage errors and [`crate::storage::error::Error::MemoryLimit`],
    /// which abort the transaction; the cursor returns nothing after an
    /// error.
    pub(crate) fn next(&mut self) -> Result<Option<(&[u8], &[u8])>> {
        if self.done {
            return Ok(None);
        }
        let r = self.advance();
        match r {
            Ok(true) => Ok(Some((&self.key, &self.value))),
            Ok(false) => {
                self.done = true;
                Ok(None)
            }
            Err(e) => {
                self.done = true;
                self.release();
                Err(e)
            }
        }
    }

    /// Moves to the next entry into `key` and `value`; `false` when the
    /// range is done.
    fn advance(&mut self) -> Result<bool> {
        loop {
            if !self.peek && self.scan.is_some() {
                self.read_ahead()?;
            }
            let tid = self.tree.id();
            let own = if self.own {
                let lower = if self.own_inclusive {
                    Bound::Included(&self.own_pos)
                } else {
                    Bound::Excluded(&self.own_pos)
                };
                let hi = self.hi.as_deref();
                self.tx
                    .writes
                    .range::<(u64, Vec<u8>), _>((lower, Bound::Unbounded))
                    .next()
                    .filter(|((t, k), _)| *t == tid && hi.is_none_or(|h| k.as_slice() < h))
                    .map(|((_, k), p)| (k, p.value.as_deref()))
            } else {
                None
            };
            let own_first = match (self.peek, &own) {
                (false, None) => {
                    let hi = self.hi.clone();
                    self.record(hi.as_deref())?;
                    return Ok(false);
                }
                (false, Some(_)) => true,
                (true, None) => false,
                (true, Some((ok, _))) => ok.as_slice() <= self.ck.as_slice(),
            };
            if own_first {
                let (ok, ov) = own.expect("an own entry");
                if self.peek && self.ck == **ok {
                    // The write replaces the committed entry.
                    self.peek = false;
                }
                self.own_pos.1.clear();
                self.own_pos.1.extend_from_slice(ok);
                self.own_inclusive = false;
                let Some(v) = ov else {
                    // A delete hides the key.
                    continue;
                };
                self.key.clear();
                self.key.extend_from_slice(ok);
                self.value.clear();
                self.value.extend_from_slice(v);
            } else {
                std::mem::swap(&mut self.key, &mut self.ck);
                std::mem::swap(&mut self.value, &mut self.cv);
                self.peek = false;
            }
            self.bound.clear();
            self.bound.extend_from_slice(&self.key);
            self.bound.push(0);
            let bound = std::mem::take(&mut self.bound);
            let r = self.record(Some(&bound));
            self.bound = bound;
            r?;
            return Ok(true);
        }
    }

    /// Reads the next committed entry the snapshot sees into `peek`, or
    /// ends the committed side.
    fn read_ahead(&mut self) -> Result<()> {
        let tx = &mut *self.tx;
        let Some(scan) = self.scan.as_mut() else {
            return Ok(());
        };
        let store = tx.engine.store();
        let rule = &mut self.rule;
        let before = rule.passed();
        let r = scan.next(&store, &mut |k, st| rule.pick(k, st));
        let mut end = false;
        let out = match r {
            Ok(Some((k, v, st))) => {
                self.ck.clear();
                self.ck.extend_from_slice(SnapshotRule::reported(k, st));
                self.cv.clear();
                self.cv.extend_from_slice(v);
                Ok(true)
            }
            Ok(None) => {
                end = true;
                Ok(false)
            }
            Err(e) => {
                end = true;
                Err(e)
            }
        };
        if end {
            scan.release(&store);
            self.registrations += scan.registrations();
        }
        tx.entries_read += rule.passed() - before;
        let out = match out {
            Ok(p) => p,
            Err(e) => {
                self.scan = None;
                return Err(tx.fail(e));
            }
        };
        if end {
            self.scan = None;
        }
        self.peek = out;
        self.charge()
    }

    /// Records the read `[lo, hi)` (serializable only): the first time as
    /// a new interval, then by raising its upper bound.
    fn record(&mut self, hi: Option<&[u8]>) -> Result<()> {
        let tx = &mut *self.tx;
        if tx.isolation != Isolation::Serializable {
            return Ok(());
        }
        let pool = &tx.engine.core().pool;
        let tid = self.tree.id();
        let r = if self.recorded {
            tx.reads.extend_last(|b| pool.reserve(b), tid, hi)
        } else {
            tx.reads.add(
                |b| pool.reserve(b),
                tid,
                Interval {
                    lo: self.lo.clone(),
                    hi: hi.map(<[u8]>::to_vec),
                },
            )
        };
        match r {
            Ok(()) => {
                self.recorded = true;
                Ok(())
            }
            Err(e) => Err(tx.fail(e)),
        }
    }

    /// Reserves the bytes the cursor holds beyond what it has reserved:
    /// from the buffer pool, which evicts before it refuses, and against
    /// the transaction's memory limit (TS-14 Cursors, TS-20 Memory).
    fn charge(&mut self) -> Result<()> {
        let bytes = self.scan.as_ref().map_or(0, LeafScan::heap_bytes)
            + (self.ck.capacity()
                + self.cv.capacity()
                + self.key.capacity()
                + self.value.capacity()
                + self.bound.capacity()
                + self.lo.capacity()) as u64;
        if bytes <= self.held {
            return Ok(());
        }
        let more = bytes - self.held;
        let tx = &mut *self.tx;
        if let Err(e) = tx.check_memory(more) {
            return Err(tx.fail(e));
        }
        // A refusal first merges read intervals, which only widens them
        // (TS-15 Merging), as the read set does for its own reservations.
        let r = loop {
            match tx.engine.core().pool.reserve(more) {
                Err(crate::storage::error::Error::MemoryLimit { .. })
                    if tx.reads.merge_largest() => {}
                r => break r,
            }
        };
        match r {
            Ok(r) => {
                match &mut self.charge {
                    Some(c) => c.absorb(r),
                    None => self.charge = Some(r),
                }
                self.held = bytes;
                tx.operator_bytes.fetch_add(more, Ordering::Relaxed);
                Ok(())
            }
            Err(e) => Err(tx.fail(e)),
        }
    }

    /// Withdraws the leaf scan's page-reuse registration and ends the
    /// committed side.
    fn release(&mut self) {
        if let Some(mut s) = self.scan.take() {
            s.release(&self.tx.engine.store());
            self.registrations += s.registrations();
        }
    }

    /// Whether the transaction's write set holds a write of `key` in
    /// `tree`: an index scan leaves out the committed entries of an element
    /// the transaction changed (TS-18 Own writes).
    pub(crate) fn writes(&self, tree: Tree, key: &[u8]) -> bool {
        self.tx.writes.contains_key(&(tree.id(), key.to_vec()))
    }

    /// The page-reuse registrations the cursor's leaf scan has taken (tests
    /// of the re-registration, TS-05 Reuse).
    #[cfg(test)]
    pub(crate) fn registrations(&self) -> u64 {
        self.registrations + self.scan.as_ref().map_or(0, LeafScan::registrations)
    }

    /// The bytes the cursor holds reserved (tests of its bound).
    #[cfg(test)]
    pub(crate) fn held(&self) -> u64 {
        self.held
    }
}

impl Drop for TxCursor<'_> {
    fn drop(&mut self) {
        self.release();
        if self.held > 0 {
            self.tx
                .operator_bytes
                .fetch_sub(self.held, Ordering::Relaxed);
        }
    }
}
