//! Per-thread read counters (rmp #45; FR-OBS-006, TS-20 PROFILE): B+tree
//! entries returned to callers and buffer pool hits and misses, counted
//! on the thread that reads. A statement runs on one thread at a time
//! (NFR-PERF-007), so PROFILE attributes the counts between two reads of
//! [`current`] to the operator that ran in between, as Neo4j's page
//! cursor tracers count per thread of execution.

use std::cell::Cell;

use crate::sync::thread_local;

/// The counts of the current thread since it started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    /// B+tree entries returned by point reads and scans.
    pub(crate) entries: u64,
    /// Buffer pool hits.
    pub(crate) hits: u64,
    /// Buffer pool misses.
    pub(crate) misses: u64,
}

#[cfg(not(loom))]
thread_local! {
    static COUNTS: Cell<Counts> = const { Cell::new(Counts { entries: 0, hits: 0, misses: 0 }) };
}
// `loom`'s `thread_local!` takes no `const` initialiser (`loom` 0.7.2
// `src/lib.rs:395-410`).
#[cfg(loom)]
thread_local! {
    static COUNTS: Cell<Counts> = Cell::new(Counts { entries: 0, hits: 0, misses: 0 });
}

/// The current thread's counts.
pub(crate) fn current() -> Counts {
    COUNTS.with(Cell::get)
}

fn bump(f: impl FnOnce(&mut Counts)) {
    COUNTS.with(|c| {
        let mut v = c.get();
        f(&mut v);
        c.set(v);
    });
}

/// Adds `c` to the current thread's counts: the reads a parallel scan's
/// workers made for a statement, folded into the statement's thread as
/// their entries are delivered to it (rmp #219, `crate::tx::parscan`).
pub(crate) fn add(c: Counts) {
    bump(|x| {
        x.entries += c.entries;
        x.hits += c.hits;
        x.misses += c.misses;
    });
}

impl Counts {
    /// The counts made since `before`, both of this thread.
    pub(crate) fn since(self, before: Counts) -> Counts {
        Counts {
            entries: self.entries.wrapping_sub(before.entries),
            hits: self.hits.wrapping_sub(before.hits),
            misses: self.misses.wrapping_sub(before.misses),
        }
    }
}

/// Counts one B+tree entry returned.
pub(crate) fn entry() {
    bump(|c| c.entries += 1);
}

/// Counts `n` B+tree entries returned.
pub(crate) fn entries(n: u64) {
    bump(|c| c.entries += n);
}

/// Counts one buffer pool hit.
pub(crate) fn hit() {
    bump(|c| c.hits += 1);
}

/// Counts one buffer pool miss.
pub(crate) fn miss() {
    bump(|c| c.misses += 1);
}

/// The statement of no statement: reads outside a statement (bulk loads,
/// commits, the integrity check, direct storage calls).
pub(crate) const NO_STATEMENT: u64 = 0;

/// The next statement identifier. `std` directly, not `crate::sync`: an
/// identifier generator is not a protocol a model checker explores, and a
/// `static` needs a `const` constructor.
static NEXT_STATEMENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[cfg(not(loom))]
thread_local! {
    static STATEMENT: Cell<u64> = const { Cell::new(NO_STATEMENT) };
}
#[cfg(loom)]
thread_local! {
    static STATEMENT: Cell<u64> = Cell::new(NO_STATEMENT);
}

/// The statement the current thread runs, or [`NO_STATEMENT`] (TS-08
/// Reuse accounting, rmp #197).
pub(crate) fn statement() -> u64 {
    STATEMENT.with(Cell::get)
}

/// The statement the current thread runs, or a new identifier if it runs
/// none: a statement run by another statement (a procedure's) is part of
/// its caller.
pub(crate) fn statement_or_new() -> u64 {
    match statement() {
        NO_STATEMENT => NEXT_STATEMENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        s => s,
    }
}

/// Marks the current thread as running statement `id` until the returned
/// guard drops, which restores the previous mark. A statement runs on one
/// thread at a time (NFR-PERF-007), but its batches may run on different
/// threads, so the mark is set around each batch.
#[must_use = "the mark lasts as long as the guard"]
pub(crate) fn enter_statement(id: u64) -> StatementGuard {
    StatementGuard {
        previous: STATEMENT.with(|c| c.replace(id)),
    }
}

/// The guard of [`enter_statement`].
pub(crate) struct StatementGuard {
    previous: u64,
}

impl Drop for StatementGuard {
    fn drop(&mut self) {
        STATEMENT.with(|c| c.set(self.previous));
    }
}
