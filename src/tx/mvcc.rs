//! The MVCC state shared by the transactions of one database (TS-14): the
//! snapshot registries, the committed write-key sets, the lock table and
//! the wake-up of garbage collection, whose work is in the garbage tree
//! ([`super::gc`]).
//!
//! **Snapshot registry** (TS-14). A slot registry with the protocol of the
//! page-reuse registry ([`Readers`]). Every atomic operation, and the store
//! that publishes a `commit_ts` ([`crate::storage::wal::Progress`]), is
//! `SeqCst`:
//! - **Begin** ([`begin`]): load the highest published `commit_ts` p, store
//!   p in a free slot with a compare-and-swap, issue a fence, then load the
//!   highest published `commit_ts` again. That second value is the
//!   snapshot; it is at least p. The slot is freed when the transaction
//!   ends.
//! - **Horizon** ([`horizon`]): load the highest published `commit_ts` P,
//!   issue a fence, then read every slot. The horizon is the minimum of P
//!   and the registered values.
//! - If the horizon misses a slot, its fence precedes the transaction's
//!   fence, so the transaction's second load returns at least P: no
//!   snapshot is ever below a horizon computed while it was registering
//!   (store buffering with fences on both sides). A `loom` model checks it.
//!
//! Serializable transactions also register in a second registry, whose
//! horizon bounds the committed write-key sets (TS-14 Garbage collection:
//! "older than the oldest snapshot of any active serializable
//! transaction").

use super::conflict::Committed;
use super::lock::LockTable;
use crate::storage::error::Result;
#[cfg(test)]
use crate::storage::freelist::Registered;
use crate::storage::freelist::{Charge, Detached, Readers};
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Registers a snapshot in `registry` against the published commit
/// timestamp `published` (TS-14 Begin). Returns the registration, which
/// ends the snapshot when dropped, and the snapshot.
#[cfg(test)]
pub(crate) fn begin<'a>(registry: &'a Readers, published: &AtomicU64) -> (Registered<'a>, u64) {
    // `Readers::enter` loads `published`, stores it with a SeqCst
    // compare-and-swap and issues a SeqCst fence. Uncharged: a test
    // registry has no accountant, so the registration cannot fail.
    let reg = registry
        .enter(published, None)
        .expect("an uncharged registration cannot fail");
    let snapshot = published.load(Ordering::SeqCst);
    (reg, snapshot)
}

/// [`begin`] with a registration that borrows nothing, for an owned
/// transaction (TS-02 "Owned transactions"); it is withdrawn with
/// [`Readers::leave`] on `registry`. `charge` reserves a new overflow
/// block's bytes (TS-05 Registry).
///
/// # Errors
///
/// The error of `charge`; nothing is registered.
pub(crate) fn begin_detached(
    registry: &Readers,
    published: &AtomicU64,
    charge: Charge<'_>,
) -> Result<(Detached, u64)> {
    // As `begin`.
    let reg = registry.enter_detached(published, charge)?;
    let snapshot = published.load(Ordering::SeqCst);
    Ok((reg, snapshot))
}

/// The horizon of `registry` (TS-14 Horizon): no running or starting
/// snapshot is below it.
pub(crate) fn horizon(registry: &Readers, published: &AtomicU64) -> u64 {
    let p = published.load(Ordering::SeqCst);
    // `Readers::horizon` issues a SeqCst fence, then reads every slot.
    p.min(registry.horizon())
}

/// The wake-up of the garbage-collection thread.
#[derive(Debug, Default)]
pub(crate) struct GcSignal {
    /// A commit ended since the last pass.
    pub(crate) notified: bool,
    /// The thread must stop.
    pub(crate) stop: bool,
}

/// Tests only: what the passes did, for the bounds TS-14 states.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct GcTrace {
    /// The most garbage entries one chunk held.
    pub(crate) chunk_entries: usize,
    /// The most bytes one chunk charged.
    pub(crate) chunk_bytes: u64,
    /// The pages each step of a dropped tree's free freed, in order.
    pub(crate) free_steps: Vec<u64>,
    /// When non-zero, the pass fails with
    /// [`crate::storage::error::Error::MemoryLimit`] once `free_steps`
    /// holds this many steps, as a crash between two steps would stop it.
    pub(crate) stop_after_steps: usize,
    /// The internal batches that removed the targets of a chunk of
    /// garbage entries, in all passes.
    pub(crate) chunk_batches: usize,
    /// When non-zero, the pass fails with
    /// [`crate::storage::error::Error::MemoryLimit`] once `chunk_batches`
    /// reaches this many, as a crash or a failed read between two chunks
    /// would stop it (rmp #210).
    pub(crate) stop_after_chunks: usize,
    /// Each internal batch of a pass waits until its WAL group is durable
    /// before the next one, so the pass's WAL calls do not depend on the
    /// writer's timing (the fault suite's call counts).
    pub(crate) settle: bool,
}

/// The MVCC state of one database.
#[derive(Default)]
pub(crate) struct Mvcc {
    /// Snapshots of every running transaction.
    pub(crate) snapshots: Readers,
    /// Snapshots of running serializable transactions.
    pub(crate) serializable: Readers,
    /// Committed write-key sets.
    pub(crate) committed: Committed,
    /// The lock table, shared with the statuses whose stops end its waits
    /// ([`super::status::Status`]).
    pub(crate) locks: crate::sync::Arc<LockTable>,
    /// Garbage-collection wake-up.
    gc: Mutex<GcSignal>,
    gc_cv: Condvar,
    /// The next transaction identifier.
    next_tx: AtomicU64,
    /// Tests only: while `true`, the thread `lpg-gc` skips its passes, so
    /// a test runs them itself ([`super::gc::pass`]) at chosen points. The
    /// thread holds the lock across its check and its pass, so a test that
    /// sets the flag under it waits for a pass in flight to end.
    #[cfg(test)]
    pub(crate) gc_paused: Mutex<bool>,
    /// Tests only: the next pass fails with
    /// [`crate::storage::error::Error::MemoryLimit`] before its first read
    /// of the garbage tree, as [`crate::storage::pool::Pool::fetch`] does
    /// when every frame is pinned or dirty (TS-30 R10).
    #[cfg(test)]
    pub(crate) gc_fail_read: crate::sync::atomic::AtomicBool,
    /// Tests only: what the passes did ([`GcTrace`]).
    #[cfg(test)]
    pub(crate) gc_trace: Mutex<GcTrace>,
}

impl std::fmt::Debug for Mvcc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mvcc")
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

impl Mvcc {
    /// A new transaction identifier.
    pub(crate) fn next_tx(&self) -> u64 {
        self.next_tx.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The garbage-collection wake-up, locked.
    fn gc(&self) -> MutexGuard<'_, GcSignal> {
        // Updates are single stores.
        self.gc.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tests only: the trace of the passes ([`GcTrace`]), locked.
    #[cfg(test)]
    pub(crate) fn gc_trace(&self) -> MutexGuard<'_, GcTrace> {
        self.gc_trace.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tests only: records a chunk of `entries` garbage entries charging
    /// `bytes`.
    #[cfg(test)]
    pub(crate) fn note_chunk(&self, entries: usize, bytes: u64) {
        let mut t = self.gc_trace();
        t.chunk_entries = t.chunk_entries.max(entries);
        t.chunk_bytes = t.chunk_bytes.max(bytes);
    }

    /// Tests only: records a free step of `pages` pages; fails once the
    /// steps reach [`GcTrace::stop_after_steps`].
    ///
    /// # Errors
    ///
    /// [`crate::storage::error::Error::MemoryLimit`] at the stop.
    #[cfg(test)]
    pub(crate) fn note_free_step(&self, pages: u64) -> crate::storage::error::Result<()> {
        let mut t = self.gc_trace();
        t.free_steps.push(pages);
        if t.stop_after_steps != 0 && t.free_steps.len() >= t.stop_after_steps {
            return Err(crate::storage::error::Error::MemoryLimit { requested: 0 });
        }
        Ok(())
    }

    /// Tests only: records the internal batch of a chunk; fails once the
    /// batches reach [`GcTrace::stop_after_chunks`].
    ///
    /// # Errors
    ///
    /// [`crate::storage::error::Error::MemoryLimit`] at the stop.
    #[cfg(test)]
    pub(crate) fn note_chunk_batch(&self) -> crate::storage::error::Result<()> {
        let mut t = self.gc_trace();
        t.chunk_batches += 1;
        if t.stop_after_chunks != 0 && t.chunk_batches >= t.stop_after_chunks {
            return Err(crate::storage::error::Error::MemoryLimit { requested: 0 });
        }
        Ok(())
    }

    /// Wakes the garbage collector after a commit (TS-14: it runs after
    /// commits).
    pub(crate) fn notify_gc(&self) {
        self.gc().notified = true;
        self.gc_cv.notify_one();
    }

    /// Asks the garbage collector to stop.
    pub(crate) fn stop_gc(&self) {
        self.gc().stop = true;
        self.gc_cv.notify_all();
    }

    /// Whether the garbage collector was asked to stop.
    pub(crate) fn gc_stopped(&self) -> bool {
        self.gc().stop
    }

    /// Waits until a commit notifies, `interval` passes or a stop; returns
    /// `false` on a stop.
    pub(crate) fn wait_gc(&self, interval: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + interval;
        let mut q = self.gc();
        loop {
            if q.stop {
                return false;
            }
            if q.notified {
                q.notified = false;
                return true;
            }
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return true;
            };
            if left.is_zero() {
                return true;
            }
            q = self
                .gc_cv
                .wait_timeout(q, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests;
