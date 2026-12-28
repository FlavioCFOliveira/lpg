//! Transactions (TS-14, TS-15, TS-16).
//!
//! A `Transaction` reads one committed snapshot and keeps its writes in a
//! private write set until it commits (FR-TX-001, FR-TX-006). This is the
//! crate-internal API over trees: `Engine::begin`, `Transaction::get`,
//! `Transaction::scan_prefix`, `Transaction::put`,
//! `Transaction::delete`, `Transaction::drop_tree`,
//! `Transaction::commit` and `Transaction::abort`. The public API is
//! Sprint 3's.
//!
//! - **Snapshot.** At begin, the highest published commit timestamp,
//!   registered with the protocol of `mvcc` (TS-14 Snapshot registry).
//! - **Reads** merge the write set over the snapshot. A page entry is
//!   visible when its `created_ts` is at or below the snapshot and its
//!   `deleted_ts` is absent or above it. Of the entries of one key, the
//!   current entry and then its version entries from newest to oldest,
//!   the first visible one is read (TS-06 Version entries, TS-14 Old
//!   versions; `Store::get_visible`, `Store::scan_range_visible`).
//! - **Writes** take an X lock on the key and an S lock on its tree (TS-15
//!   Lock table), waiting while another transaction holds a conflicting
//!   lock (FR-TX-005). Once the lock is held, an entry changed after the
//!   snapshot fails the write with `Error::Serialization` (TS-15
//!   Write-write rule). Each write reserves its write key and its lock
//!   entries from the memory accountant (TS-14); a refused reservation
//!   fails the operation with `Error::MemoryLimit`. The write itself goes
//!   to the private write set (`writeset`), in memory up to
//!   Q = min(64 MiB, cap / 8), then frozen to private spill files when the
//!   quota, the memory cap or the transaction's memory limit refuses more
//!   (FR-LIM-007, TS-14 Private write sets). The old version a write
//!   replaces is kept on disk, as a version entry, and reserves nothing
//!   (FR-LIM-005).
//! - **Lock escalation** (TS-15 Escalation). When the write set first
//!   spills, the transaction takes the graph lock X of every graph it
//!   writes and releases its key, existence and unique-value locks on that
//!   graph; later writes of an escalated graph take none. The write
//!   keys charged so far are released too: a spilled transaction commits
//!   on the large path, which registers its write keys as summaries.
//! - **Failures** of an operation with `Error::Serialization`,
//!   `Error::Deadlock` or `Error::MemoryLimit` abort the transaction:
//!   its locks are released at once, and every later operation fails with
//!   `Error::Aborted`. Nothing is retried (BR-TX-001).
//! - **Serializable** transactions (the default, FR-TX-003) record their
//!   reads as intervals (`conflict`) and are validated at commit; under
//!   **snapshot isolation** (FR-TX-004) they are not.
//! - A transaction dropped without commit or abort is aborted.
//! - **Trees it creates** (`Transaction::create_tree`) get their
//!   identifier at once, drawn as TS-07 draws element identifiers, and a
//!   root page only when the commit applies them (TS-16 step 6): a graph
//!   created in a transaction and the data written into it commit or roll
//!   back together (FR-CAT-004). PostgreSQL likewise assigns a new
//!   relation's file number from its OID counter, outside transaction
//!   control, when the relation is created (`GetNewRelFileNumber`, R-PG @
//!   `1f22453` `src/backend/catalog/catalog.c:584`, called at
//!   `src/backend/catalog/heap.c:1285`); it creates the file at once and
//!   deletes it if the transaction aborts (`RelationCreateStorage`,
//!   `src/backend/catalog/storage.c:122, 168`), while lpg creates the tree
//!   at commit, so an abort leaves nothing.

pub(crate) mod bulk_latch;
pub(crate) mod commit;
pub(crate) mod conflict;
pub(crate) mod cursor;
pub(crate) mod gc;
pub(crate) mod lock;
pub(crate) mod mvcc;
pub(crate) mod parscan;
pub(crate) mod status;
pub(crate) mod writeset;

#[cfg(test)]
pub(crate) mod tests;

use std::collections::HashSet;

use conflict::{Interval, ReadSet, WriteKeys};
use lock::{Granted, Mode, Resource, TxId};

use crate::storage::btree::{DIRECTORY, Keys, MAX_KEY, Nearby, NewTree, Tree};
use crate::storage::engine::Engine;
use crate::storage::error::{Error, Result};
use crate::storage::freelist::Detached;
use crate::storage::memory::Reservation;
use crate::storage::pool::GROUP;
use crate::storage::spill::Budget;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};
use writeset::WriteSet;

/// The isolation level of a transaction (FR-TX-003, FR-TX-004).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Isolation {
    /// Serializable: the default.
    #[default]
    Serializable,
    /// Snapshot isolation: no read-set validation.
    Snapshot,
}

/// The access mode of a transaction (GT02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessMode {
    /// Reads and writes: the default (ID006).
    #[default]
    ReadWrite,
    /// Reads only: a statement that modifies data or the catalog fails with
    /// 25G03 and aborts the transaction.
    ReadOnly,
}

/// Bytes a derived batch entry or a tree drop is charged with beyond its
/// key and value (TS-16 Batch).
const WRITE_OVERHEAD: u64 = 64;

/// The kind of a write set's spill files (TS-05 Names).
pub(crate) const WS_KIND: &str = "ws";

/// The largest in-memory write set, 64 MiB (TS-08 Quotas, design D2:
/// PostgreSQL's `logical_decoding_work_mem` default, R-PG @ `71e406c`
/// `src/backend/utils/misc/postgresql.conf.sample:151`).
const WS_QUOTA_MAX: u64 = 64 << 20;

/// The most a transaction holds whose end a thread that must not wait does
/// itself ([`Transaction::ends_quickly`]). Chosen, not measured: some hundred
/// keys and locks.
const SMALL_END: u64 = 64 << 10;

#[cfg(test)]
thread_local! {
    /// Tests only: the write-set quota of the transactions that write on
    /// this thread while it is set, in place of min(64 MiB, cap / 8).
    pub(crate) static FORCED_WS_QUOTA: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// The write-set quota Q for memory cap `cap`: min(64 MiB, cap / 8)
/// (TS-08 Quotas; provisional, as the pool minimum).
pub(crate) fn ws_quota(cap: u64) -> u64 {
    #[cfg(test)]
    if let Some(q) = FORCED_WS_QUOTA.with(std::cell::Cell::get) {
        return q;
    }
    WS_QUOTA_MAX.min(cap / 8)
}

/// The budget of a write set (TS-08 Quotas): it grants bytes, reserved
/// from the pool and held in the transaction's charge, while the write set
/// with the key locks and write keys its first spill releases holds at
/// most its quota, the cap admits them and the transaction stays within
/// its memory limit; a refusal makes the write set spill (FR-LIM-007: also
/// at the transaction's memory limit, 51N73).
struct WsBudget<'a> {
    pool: &'a crate::storage::pool::Pool,
    /// Merged when the pool refuses what a spill cannot do without.
    reads: &'a mut ReadSet,
    charge: &'a mut Option<Reservation>,
    granted: &'a mut u64,
    /// The charge of the key locks and write keys that the first spill
    /// releases ([`Transaction::ws_locks`], `wk_bytes`): inside the quota
    /// (rmp #130).
    outside: u64,
    limit: Option<u64>,
    operator_bytes: &'a AtomicU64,
    quota: u64,
}

impl WsBudget<'_> {
    fn over_limit(&self, bytes: u64) -> bool {
        let held = self.charge.as_ref().map_or(0, Reservation::bytes)
            + self.operator_bytes.load(Ordering::Relaxed);
        self.limit.is_some_and(|l| held.saturating_add(bytes) > l)
    }

    fn take(&mut self, r: Reservation, bytes: u64) {
        match self.charge.as_mut() {
            Some(c) => c.absorb(r),
            None => *self.charge = Some(r),
        }
        *self.granted += bytes;
    }
}

impl Budget for WsBudget<'_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        let held = self.granted.saturating_add(self.outside);
        if held.saturating_add(bytes) > self.quota || self.over_limit(bytes) {
            return Ok(false);
        }
        match self.pool.reserve(bytes) {
            Ok(r) => {
                self.take(r, bytes);
                Ok(true)
            }
            Err(Error::MemoryLimit { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        if self.over_limit(bytes) {
            return Err(Error::TransactionMemoryLimit {
                limit: self.limit.unwrap_or(0),
            });
        }
        let r = reserve_merging(self.pool, self.reads, bytes)?;
        self.take(r, bytes);
        Ok(())
    }
}

/// Reserves `bytes` from `pool` for a holder that cannot do without them: a
/// refusal first merges the intervals of `reads` tree by tree, which frees
/// their memory and only widens them (TS-15 Merging).
///
/// # Errors
///
/// [`Error::MemoryLimit`] when the pool still refuses with every tree at one
/// interval; other errors of the pool.
fn reserve_merging(
    pool: &crate::storage::pool::Pool,
    reads: &mut ReadSet,
    bytes: u64,
) -> Result<Reservation> {
    loop {
        match pool.reserve(bytes) {
            Err(Error::MemoryLimit { .. }) if reads.merge_largest() => {
                #[cfg(test)]
                MERGES.with(|m| m.set(m.get() + 1));
            }
            r => return r,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The merges of read intervals that this thread made for a reservation
    /// other than a new interval's or a cursor's.
    pub(crate) static MERGES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// What a transaction knows of a tree it used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TreeUse {
    /// Readable at the snapshot.
    Read,
    /// Locked S for writing.
    Write,
}

/// The state of a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Active,
    Aborted,
}

/// A transaction (TS-14).
pub(crate) struct Transaction {
    /// A handle of the database: the transaction owns what it uses, so
    /// it can move to a request thread (TS-02 "Owned transactions").
    engine: Engine,
    id: TxId,
    pub(crate) isolation: Isolation,
    pub(crate) snapshot: u64,
    /// The snapshot registrations in `mvcc.snapshots` and, if
    /// serializable, `mvcc.serializable`; [`Transaction::end`] withdraws
    /// them.
    regs: Option<(Detached, Option<Detached>)>,
    /// The private write set, by `(tree, key)` (`writeset`).
    pub(crate) writes: WriteSet,
    /// Bytes of write keys reserved for the write set's keys while it has
    /// not spilled (TS-14).
    wk_bytes: u64,
    /// Bytes the write set's budget has granted ([`ws_quota`]).
    ws_granted: u64,
    /// Bytes of the locks this transaction took, while its write set had
    /// not spilled, that escalation releases at the first spill: key locks
    /// on the element and adjacency trees of a graph it writes and the
    /// existence locks of such a graph. Counted inside the write-set quota
    /// (rmp #130).
    ws_locks: u64,
    /// Graphs whose lock this transaction escalated to X (TS-15
    /// Escalation), and their node, edge and adjacency trees.
    pub(crate) escalated: Vec<u64>,
    escalated_trees: HashSet<u64>,
    /// Trees dropped by this transaction.
    pub(crate) drops: Vec<Tree>,
    /// Trees created by this transaction, created when it commits.
    pub(crate) created: Vec<NewTree>,
    /// The graphs this transaction wrote, for the statistics its commit
    /// applies (TS-17 Statistics).
    pub(crate) graphs: Vec<crate::storage::graph::Graph>,
    /// The graphs this transaction dropped, by catalog object identifier.
    pub(crate) dropped_graphs: Vec<u64>,
    /// The read set (serializable transactions).
    pub(crate) reads: ReadSet,
    /// Whether the transaction records no more reads because it can never
    /// write: an implicit transaction of a read statement
    /// ([`Transaction::skip_read_set`], FR-TX-010).
    reads_off: bool,
    /// Whether the transaction is the implicit transaction of one request,
    /// committed when its statement ends (set by the session, FR-GQL-005).
    pub(crate) auto_commit: bool,
    /// The ONLINE switch of an index build this transaction commits
    /// (TS-18 step 6, [`crate::index`]).
    pub(crate) online: Option<crate::index::Online>,
    /// Whether this transaction only commits an index definition
    /// POPULATING with its empty trees (TS-18 step 1,
    /// [`Engine::create_index`]): its write keys are registered with the
    /// ONLINE switches' (`Committed::register_switch`, rmp #161).
    pub(crate) populating: bool,
    /// The catalog keys of the index definitions this transaction drops
    /// ([`Transaction::drop_schema`]): registered with the ONLINE
    /// switches' keys, which serializable read sets do not check
    /// (`Committed::register_switch`, rmp #169).
    pub(crate) dropped_definitions: Vec<Box<[u8]>>,
    /// Keys whose committed entry, created after the snapshot, this
    /// transaction accepted ([`Transaction::lock_key_accepting`]): the
    /// write-write rule passes them (rmp #160).
    accepted: Vec<(u64, Box<[u8]>)>,
    /// Statistics this transaction's commit adds: the counts of an index
    /// it makes ONLINE or creates built (TS-17).
    pub(crate) schema_stats: crate::catalog::stats::Delta,
    /// The trees a fast initial load installs with this transaction's
    /// commit: snapshots older than the commit read them empty (TS-26
    /// step 6, [`crate::catalog::Loaded`]).
    pub(crate) loaded_trees: Vec<u64>,
    /// The memory of the write set, write keys and lock
    /// entries (TS-14).
    pub(crate) charge: Option<Reservation>,
    /// The trees it used, sorted by identifier.
    ///
    /// PERF: every read looks its tree up here. A hash map costs a short
    /// transaction more even with a cheap hasher, since each one builds it
    /// for a few trees; a search from the first tree on grows with their
    /// number, which has no bound (rmp #683).
    trees: Vec<(u64, TreeUse)>,
    state: State,
    /// B+tree entries this transaction's reads received (PROFILE's
    /// independent check, rmp #45).
    pub(crate) entries_read: u64,
    /// The transaction's memory limit in bytes (FR-API-007, rmp #49), `None`
    /// for none: what it holds from the accountant, its write set charge
    /// and its statements' operator reservations together.
    pub(crate) memory_limit: Option<u64>,
    /// Bytes its statements' blocking operators hold (`query::exec::Held`),
    /// counted against [`Transaction::memory_limit`].
    pub(crate) operator_bytes: Arc<AtomicU64>,
    /// While a statement is compiled for the plan cache, every read
    /// interval it records, whatever the isolation, in order
    /// ([`Transaction::replay_reads`]; rmp #220).
    pub(crate) read_log: Option<Vec<(Tree, Interval)>>,
    /// The buffers of ended cursors, for the next ones (rmp #221).
    pub(crate) cursor_bufs: Vec<cursor::CursorBufs>,
    /// The ring of the last bulk cursor, which the next one continues
    /// (rmp #229): a whole-tree read is a cursor per chunk.
    pub(crate) bulk_ring: Option<crate::storage::pool::Ring>,
    /// The leaves its point and one-leaf reads found last (rmp #501).
    near: Nearby,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("id", &self.id)
            .field("isolation", &self.isolation)
            .field("snapshot", &self.snapshot)
            .field("writes", &self.writes.len())
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Begins a transaction at `isolation` (TS-14 Begin).
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`].
    pub(crate) fn begin(&self, isolation: Isolation) -> Result<Transaction> {
        let core = self.core();
        core.health.check()?;
        let mvcc = &core.mvcc;
        let published = core.wal.progress.published_ts();
        let reserve = |b| core.pool.reserve(b);
        let (reg, snapshot) = mvcc::begin_detached(&mvcc.snapshots, published, Some(&reserve))?;
        // A serializable transaction also registers in the second registry
        // before its snapshot is read: the load below follows both
        // registrations' fences, so both registered values are at most the
        // snapshot.
        let (ser, snapshot) = if isolation == Isolation::Serializable {
            let (r, s) = match mvcc::begin_detached(&mvcc.serializable, published, Some(&reserve)) {
                Ok(x) => x,
                Err(e) => {
                    mvcc.snapshots.leave(reg);
                    return Err(e);
                }
            };
            (Some(r), s)
        } else {
            (None, snapshot)
        };
        Ok(Transaction {
            engine: self.share(),
            id: mvcc.next_tx(),
            isolation,
            snapshot,
            regs: Some((reg, ser)),
            writes: WriteSet::new(self.spill_dir(WS_KIND)),
            wk_bytes: 0,
            ws_granted: 0,
            ws_locks: 0,
            escalated: Vec::new(),
            escalated_trees: HashSet::new(),
            drops: Vec::new(),
            created: Vec::new(),
            graphs: Vec::new(),
            dropped_graphs: Vec::new(),
            reads: ReadSet::default(),
            reads_off: false,
            auto_commit: false,
            online: None,
            populating: false,
            dropped_definitions: Vec::new(),
            accepted: Vec::new(),
            schema_stats: crate::catalog::stats::Delta::default(),
            loaded_trees: Vec::new(),
            charge: Some(
                core.accountant
                    .try_reserve(0)
                    .expect("zero bytes always fit"),
            ),
            trees: Vec::new(),
            state: State::Active,
            entries_read: 0,
            memory_limit: None,
            operator_bytes: Arc::new(AtomicU64::new(0)),
            read_log: None,
            cursor_bufs: Vec::new(),
            bulk_ring: None,
            near: Nearby::default(),
        })
    }
}

impl Transaction {
    /// Whether tree `id` was installed by a fast initial load that
    /// committed after this transaction's snapshot: the snapshot then reads
    /// it empty, its state before the load (TS-26 step 6, Catalog version;
    /// [`crate::catalog::Loaded`]).
    pub(crate) fn hidden(&self, id: u64) -> bool {
        self.engine.core().catalog.loaded.hides(id, self.snapshot)
    }

    /// The transaction's snapshot: the highest commit timestamp it reads.
    pub(crate) fn snapshot(&self) -> u64 {
        self.snapshot
    }

    /// The database the transaction runs on.
    pub(crate) fn engine(&self) -> &Engine {
        &self.engine
    }

    /// The status of the request that the transaction works for, if any.
    pub(crate) fn status(&self) -> Option<&status::Status> {
        self.engine.status().map(|s| &**s)
    }

    /// Aborts the transaction because of `e` and returns `e`, for the
    /// layers built on this API (catalog, graph) when a rule of TS-15 fails.
    pub(crate) fn abort_with(&mut self, e: Error) -> Error {
        self.fail(e)
    }

    /// Runs `f`, which reserves memory and changes nothing when it is
    /// refused. A refusal merges the intervals of the read set tree by tree,
    /// and `f` runs again (TS-15 Merging). It does not end the transaction.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] when `f` is still refused with every tree at
    /// one interval; other errors of `f`.
    pub(crate) fn merging<T>(&mut self, mut f: impl FnMut(&Self) -> Result<T>) -> Result<T> {
        loop {
            match f(self) {
                Err(Error::MemoryLimit { .. }) if self.reads.merge_largest() => {
                    #[cfg(test)]
                    MERGES.with(|m| m.set(m.get() + 1));
                }
                r => return r,
            }
        }
    }

    /// Merges the read intervals of every tree into one per tree, and
    /// returns whether that changed any (TS-15 Merging).
    pub(crate) fn merge_reads(&mut self) -> bool {
        let mut merged = false;
        while self.reads.merge_largest() {
            merged = true;
            #[cfg(test)]
            MERGES.with(|m| m.set(m.get() + 1));
        }
        merged
    }

    /// Aborts the transaction if it is active, leaving it in place: its
    /// locks, snapshot, memory and writes are given back at once and every
    /// later operation fails with [`Error::Aborted`].
    pub(crate) fn fail_active(&mut self) {
        if self.state == State::Active {
            self.end();
            self.state = State::Aborted;
        }
    }

    /// Whether ending the transaction takes little work: it holds no
    /// temporary file, and at most [`SMALL_END`] bytes of writes, locks and
    /// reads.
    pub(crate) fn ends_quickly(&self) -> bool {
        let held = self.charge.as_ref().map_or(0, Reservation::bytes) + self.reads.charged();
        !self.writes.spilled() && held <= SMALL_END
    }

    /// Whether the transaction is active: neither ended nor aborted.
    pub(crate) fn is_active(&self) -> bool {
        self.state == State::Active
    }

    /// Fails with [`Error::Aborted`] once the transaction is aborted, with
    /// [`Error::Stopped`] once its status is stopped, and with
    /// [`Error::Unusable`] on an unusable database.
    ///
    /// # Errors
    ///
    /// As above.
    pub(crate) fn check_active(&self) -> Result<()> {
        self.active()
    }

    fn active(&self) -> Result<()> {
        if self.state == State::Aborted {
            return Err(Error::Aborted);
        }
        self.engine.check_stopped()?;
        self.engine.core().health.check()
    }

    /// Aborts the transaction because of `e` and returns `e`: its locks are
    /// released at once and its writes discarded.
    fn fail(&mut self, e: Error) -> Error {
        self.end();
        self.state = State::Aborted;
        e
    }

    /// Ends the transaction: releases its locks, write set, memory and
    /// snapshot.
    fn end(&mut self) {
        let core = self.engine.core();
        core.mvcc.locks.release_all(self.id);
        // Dropping the old write set removes its spill files.
        self.writes = WriteSet::new(self.engine.spill_dir(WS_KIND));
        self.wk_bytes = 0;
        self.ws_granted = 0;
        self.ws_locks = 0;
        self.escalated.clear();
        self.escalated_trees.clear();
        self.drops.clear();
        self.created.clear();
        self.graphs.clear();
        self.dropped_graphs.clear();
        self.reads = ReadSet::default();
        self.online = None;
        self.schema_stats = crate::catalog::stats::Delta::default();
        self.charge = None;
        if let Some((all, ser)) = self.regs.take() {
            core.mvcc.snapshots.leave(all);
            if let Some(s) = ser {
                core.mvcc.serializable.leave(s);
            }
        }
    }

    /// The bytes the transaction holds: its charge and its operators'
    /// reservations (FR-API-007 memory limit).
    pub(crate) fn memory_held(&self) -> u64 {
        self.charge.as_ref().map_or(0, Reservation::bytes)
            + self.operator_bytes.load(Ordering::Relaxed)
    }

    /// Fails with [`Error::TransactionMemoryLimit`] if `bytes` more would
    /// make the transaction hold more than its memory limit. The caller
    /// fails the statement, which aborts the transaction.
    ///
    /// # Errors
    ///
    /// As above.
    pub(crate) fn check_memory(&self, bytes: u64) -> Result<()> {
        match self.memory_limit {
            Some(limit) if self.memory_held().saturating_add(bytes) > limit => {
                Err(Error::TransactionMemoryLimit { limit })
            }
            _ => Ok(()),
        }
    }

    /// Reserves `bytes` from the buffer pool, which evicts before it
    /// refuses, for a query operator that cannot proceed without them
    /// (rmp #156): a refusal first merges read intervals, which frees the
    /// read set's memory and only widens its intervals (TS-15 Merging), as
    /// the read set and the transaction cursor do for their own
    /// reservations, and the reservation is tried again until no tree has
    /// two intervals. The caller checks the memory limit and counts the
    /// bytes.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] when the pool still refuses with every tree
    /// at one interval; other errors of the pool.
    pub(crate) fn reserve_merging_reads(&mut self, bytes: u64) -> Result<Reservation> {
        reserve_merging(&self.engine.core().pool, &mut self.reads, bytes)
    }

    /// Reserves `bytes` for this transaction through the buffer pool,
    /// which evicts before it refuses (TS-14, TS-08); a refusal, once the
    /// read intervals are merged ([`Transaction::reserve_merging_reads`]), or
    /// a reservation beyond the transaction's memory limit, aborts it.
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        if let Err(e) = self.check_memory(bytes) {
            return Err(self.fail(e));
        }
        match self.reserve_merging_reads(bytes) {
            Ok(r) => {
                self.charge
                    .as_mut()
                    .expect("an active transaction holds its charge")
                    .absorb(r);
                Ok(())
            }
            Err(e) => Err(self.fail(e)),
        }
    }

    /// Whether reads are recorded in the read set: a serializable
    /// transaction that has not skipped it ([`Transaction::skip_read_set`]).
    pub(crate) fn records_reads(&self) -> bool {
        self.isolation == Isolation::Serializable && !self.reads_off
    }

    /// Stops recording reads and frees the read set, for a transaction that
    /// can never write: the implicit transaction of a read statement. It
    /// commits with an empty write set, which is never validated (TS-15
    /// "No validation for read-only transactions", FR-TX-010), so its read
    /// set would only cost memory, allocations and the pool frames its
    /// reservations evict (rmp #243, #244). Any later write fails and aborts
    /// the transaction ([`Transaction::use_tree`]), so a read set can never
    /// be missing from a validated commit. Returns whether the read set is
    /// off; it is not turned off for a transaction that has written.
    pub(crate) fn skip_read_set(&mut self) -> bool {
        if self.isolation != Isolation::Serializable
            || !self.writes.is_empty()
            || !self.drops.is_empty()
            || !self.created.is_empty()
        {
            return false;
        }
        self.reads_off = true;
        self.reads = ReadSet::default();
        true
    }

    /// The error of a write in a transaction whose read set is off.
    fn write_without_read_set(&mut self) -> Error {
        self.fail(Error::InvalidArgument(
            "a write in a transaction planned as read-only",
        ))
    }

    /// Records a read of `iv` in `tree` (serializable only, TS-15).
    fn record(&mut self, tree: Tree, iv: Interval) -> Result<()> {
        self.record_with(tree, || iv)
    }

    /// [`Transaction::record`] of the interval `make` builds, built only
    /// when it is logged or recorded.
    ///
    /// PERF: a point read of a transaction that records no reads allocates
    /// no interval (rmp #243).
    fn record_with(&mut self, tree: Tree, make: impl FnOnce() -> Interval) -> Result<()> {
        let records = self.records_reads();
        if self.read_log.is_none() && !records {
            return Ok(());
        }
        let iv = make();
        if let Some(log) = &mut self.read_log {
            log.push((tree, iv.clone()));
        }
        if !records {
            return Ok(());
        }
        let pool = &self.engine.core().pool;
        match self.reads.add(|b| pool.reserve(b), tree.id(), iv) {
            Ok(()) => Ok(()),
            Err(e) => Err(self.fail(e)),
        }
    }

    /// Makes the reads `log` recorded while a cached statement was compiled
    /// (`read_log`), as compiling it again would: each tree is used as a
    /// read, which records its directory entry on first use, and each
    /// interval of another tree is recorded (rmp #220). The directory
    /// entries of the log are left to the first use, as compiling does.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn replay_reads(&mut self, log: &[(Tree, Interval)]) -> Result<()> {
        self.active()?;
        for (tree, iv) in log {
            if tree.id() == DIRECTORY.id() {
                continue;
            }
            self.use_tree(*tree, false)?;
            self.record(*tree, iv.clone())?;
        }
        Ok(())
    }

    /// Whether this transaction wrote an entry of tree `id`.
    pub(crate) fn writes_tree(&self, id: u64) -> bool {
        self.trees
            .binary_search_by_key(&id, |t| t.0)
            .is_ok_and(|i| self.trees[i].1 == TreeUse::Write)
    }

    /// Checks that `tree` exists at the snapshot. For a write, first locks
    /// it S (TS-15: every writer of a tree), then applies the write-write
    /// rule to its drop. A serializable transaction records, on its first
    /// use of the tree, a read of the tree's directory entry, the key a
    /// drop writes (TS-15): a drop committed after its snapshot then fails
    /// its validation, as a write to a key it read.
    fn use_tree(&mut self, tree: Tree, write: bool) -> Result<()> {
        if write && self.reads_off {
            return Err(self.write_without_read_set());
        }
        if tree.is_pending() {
            // Created by this transaction, so visible to no other one.
            return if self.created.iter().any(|t| t.id == tree.id()) {
                Ok(())
            } else {
                Err(Error::TreeDropped(tree.id()))
            };
        }
        let at = self.trees.binary_search_by_key(&tree.id(), |t| t.0);
        let known = at.ok().map(|i| self.trees[i].1);
        if known == Some(TreeUse::Write) || (known == Some(TreeUse::Read) && !write) {
            return Ok(());
        }
        if known.is_none() {
            self.record_with(DIRECTORY, || Interval::point(&tree.id().to_be_bytes()))?;
        }
        if write {
            self.lock(Resource::Tree(tree.id()), Mode::S)?;
        }
        let status = match self.engine.store().tree_status(tree.id()) {
            Ok(s) => s,
            Err(e) => return Err(self.fail(e)),
        };
        if status.is_some() && tree.id() != DIRECTORY.id() {
            // The directory entry read (PROFILE's independent count).
            self.entries_read += 1;
        }
        match status {
            Some((t, dropped)) if t.root() == tree.root() => {
                if dropped != 0 && dropped <= self.snapshot {
                    return Err(Error::TreeDropped(tree.id()));
                }
                if dropped != 0 && write {
                    // Dropped after the snapshot: the write-write rule.
                    return Err(self.fail(Error::Serialization));
                }
            }
            _ => return Err(Error::TreeDropped(tree.id())),
        }
        let entry = (
            tree.id(),
            if write { TreeUse::Write } else { TreeUse::Read },
        );
        // The place still holds: neither the lock nor the status used a tree.
        match at {
            Ok(i) => self.trees[i] = entry,
            Err(i) => self.trees.insert(i, entry),
        }
        Ok(())
    }

    /// Creates a tree, whose leaves store keys as `keys`, when the
    /// transaction commits: the returned handle is [`Tree::pending`] until
    /// then, and only this transaction can read or write it (module
    /// documentation).
    ///
    /// # Errors
    ///
    /// [`Error::Aborted`]; [`Error::Unusable`].
    pub(crate) fn create_tree(&mut self, keys: Keys) -> Result<Tree> {
        self.active()?;
        if self.reads_off {
            return Err(self.write_without_read_set());
        }
        let id = self.engine.store().draw_tree_id();
        self.created.push(NewTree { id, keys });
        Ok(Tree::pending(id))
    }

    /// The handle of tree `id` as this transaction sees it: a tree it
    /// creates, else the directory's entry.
    ///
    /// # Errors
    ///
    /// [`Error::TreeDropped`] if the directory does not list it; storage
    /// errors.
    pub(crate) fn tree(&mut self, id: u64) -> Result<Tree> {
        if self.created.iter().any(|t| t.id == id) {
            return Ok(Tree::pending(id));
        }
        match self.engine.store().tree(id) {
            Ok(Some(t)) => {
                if id != DIRECTORY.id() {
                    self.entries_read += 1;
                }
                Ok(t)
            }
            Ok(None) => Err(Error::TreeDropped(id)),
            Err(e) => Err(self.fail(e)),
        }
    }

    /// Takes `res` in `mode`, reserving the lock entry (TS-14, TS-08), for
    /// the layers built on this API.
    ///
    /// # Errors
    ///
    /// [`Error::Deadlock`] and [`Error::MemoryLimit`], which abort;
    /// [`Error::Aborted`].
    pub(crate) fn lock_resource(&mut self, res: Resource, mode: Mode) -> Result<()> {
        self.active()?;
        self.lock(res, mode)
    }

    /// Locks `key` of `tree` in `mode` and applies the write-write rule to
    /// its entry (TS-15): an entry created or delete-stamped after the
    /// snapshot fails the transaction with [`Error::Serialization`]. The
    /// catalog takes X on a name it creates or drops and S on the name of
    /// the parent it creates in ([`crate::catalog`]).
    ///
    /// # Errors
    ///
    /// As [`Transaction::put`].
    pub(crate) fn lock_key(&mut self, tree: Tree, key: &[u8], mode: Mode) -> Result<()> {
        self.active()?;
        self.use_tree(tree, mode == Mode::X)?;
        if tree.is_pending() {
            return Ok(());
        }
        self.lock(
            Resource::Key {
                tree: tree.id(),
                key: key.into(),
            },
            mode,
        )?;
        self.unchanged(tree, key)
    }

    /// Locks `key` of `tree` X, as [`Transaction::lock_key`], for a write
    /// that does not depend on the entry's value: a committed entry created
    /// after the snapshot passes the write-write rule if `accept` returns
    /// `true` for its value, and later writes of the key in this
    /// transaction pass it too. Returns that value when it was accepted,
    /// else `None`. A delete-stamped entry, or a value `accept` refuses,
    /// fails the transaction as the rule does (TS-15).
    ///
    /// An index drop uses it for a definition that an index build switched
    /// to ONLINE after the drop's snapshot (rmp #160): PostgreSQL's
    /// `DROP INDEX` likewise acts on the catalog row as it is once its lock
    /// is granted, not as its snapshot saw it (`RemoveRelations` takes the
    /// lock in `RangeVarGetRelidExtended`, which accepts invalidation
    /// messages after locking, R-PG @ `71e406c`
    /// `src/backend/catalog/namespace.c:589-599`).
    ///
    /// # Errors
    ///
    /// As [`Transaction::lock_key`].
    pub(crate) fn lock_key_accepting(
        &mut self,
        tree: Tree,
        key: &[u8],
        accept: impl FnOnce(&[u8]) -> bool,
    ) -> Result<Option<Vec<u8>>> {
        self.active()?;
        self.use_tree(tree, true)?;
        if tree.is_pending() {
            return Ok(None);
        }
        self.lock(
            Resource::Key {
                tree: tree.id(),
                key: key.into(),
            },
            Mode::X,
        )?;
        let mut v = Vec::new();
        let stamps = match self.engine.store().get_stamped(tree, key, &mut v) {
            Ok(s) => s,
            Err(e) => return Err(self.fail(e)),
        };
        match stamps {
            Some(st) if st.deleted > self.snapshot => Err(self.fail(Error::Serialization)),
            Some(st) if st.created > self.snapshot => {
                if st.deleted == 0 && accept(&v) {
                    self.accepted.push((tree.id(), key.into()));
                    Ok(Some(v))
                } else {
                    Err(self.fail(Error::Serialization))
                }
            }
            _ => Ok(None),
        }
    }

    /// The write-write rule for `key` of `tree`, whose lock is held: fails
    /// the transaction with [`Error::Serialization`] if the committed entry
    /// was created or delete-stamped after the snapshot, unless this
    /// transaction accepted it ([`Transaction::lock_key_accepting`]).
    fn unchanged(&mut self, tree: Tree, key: &[u8]) -> Result<()> {
        if self
            .accepted
            .iter()
            .any(|(t, k)| *t == tree.id() && **k == *key)
        {
            return Ok(());
        }
        #[cfg(test)]
        if self
            .engine
            .core()
            .wal
            .points
            .no_write_write
            .load(crate::sync::atomic::Ordering::SeqCst)
        {
            return Ok(());
        }
        let mut v = Vec::new();
        let stamps = match self.engine.store().get_stamped(tree, key, &mut v) {
            Ok(s) => s,
            Err(e) => return Err(self.fail(e)),
        };
        if let Some(st) = stamps
            && (st.created > self.snapshot || st.deleted > self.snapshot)
        {
            return Err(self.fail(Error::Serialization));
        }
        Ok(())
    }

    /// Whether an escalated graph lock covers `res` (TS-15 Escalation):
    /// a key of one of the graph's element or adjacency trees, a node's
    /// existence, or a value of one of its constraints.
    fn escalation_covers(&self, res: &Resource) -> bool {
        if self.escalated.is_empty() {
            return false;
        }
        match res {
            Resource::Key { tree, .. } => self.escalated_trees.contains(tree),
            Resource::Existence { graph, .. } => self.escalated.contains(graph),
            Resource::Unique { constraint, .. } => self
                .engine
                .core()
                .catalog
                .schema()
                .get(constraint)
                .is_some_and(|d| self.escalated.contains(&d.graph)),
            _ => false,
        }
    }

    /// Escalates this transaction's lock on graph `g` to X (TS-15
    /// Escalation): takes `graph X`, which waits for the graph's other
    /// writers (every writer holds `graph S`) and may fail with
    /// [`Error::Deadlock`]; then releases the transaction's key locks on
    /// the graph's node, edge and adjacency trees, its existence locks and
    /// the unique-value locks of the graph's constraints, and their
    /// charges. Readers take no lock, so they never wait.
    ///
    /// # Errors
    ///
    /// The errors of [`Transaction::lock_resource`], which abort.
    pub(crate) fn escalate(&mut self, g: &crate::storage::graph::Graph) -> Result<()> {
        if self.escalated.contains(&g.id) {
            return Ok(());
        }
        self.lock(Resource::Graph(g.id), Mode::X)?;
        let trees = [g.nodes.id(), g.edges.id(), g.adj.id()];
        let core = self.engine.core();
        let constraints: HashSet<u64> = core
            .catalog
            .schema()
            .values()
            .filter(|d| d.graph == g.id)
            .map(|d| d.id)
            .collect();
        let released = core.mvcc.locks.release_where(self.id, |r| match r {
            Resource::Key { tree, .. } => trees.contains(tree),
            Resource::Existence { graph, .. } => *graph == g.id,
            Resource::Unique { constraint, .. } => constraints.contains(constraint),
            _ => false,
        });
        if let Some(c) = self.charge.as_mut() {
            c.shrink(released);
        }
        self.escalated.push(g.id);
        self.escalated_trees.extend(trees);
        #[cfg(test)]
        core.escalations.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// After the write set's first spill: releases the write keys reserved
    /// for it and escalates every graph written (TS-15 Escalation).
    fn on_spill(&mut self) -> Result<()> {
        if let Some(c) = self.charge.as_mut() {
            c.shrink(self.wk_bytes);
        }
        self.wk_bytes = 0;
        let graphs = self.graphs.clone();
        for g in &graphs {
            self.escalate(g)?;
        }
        // Escalation released every lock `ws_locks` counted.
        self.ws_locks = 0;
        Ok(())
    }

    /// Whether escalating the graphs this transaction writes would release
    /// `res` (TS-15 Escalation): a key of one of their element or
    /// adjacency trees, or a node's existence in one of them.
    fn released_by_escalation(&self, res: &Resource) -> bool {
        match res {
            Resource::Key { tree, .. } => self
                .graphs
                .iter()
                .any(|g| [g.nodes.id(), g.edges.id(), g.adj.id()].contains(tree)),
            Resource::Existence { graph, .. } => self.graphs.iter().any(|g| g.id == *graph),
            _ => false,
        }
    }

    /// Records `value` (`Some`) or a delete stamp (`None`) for `key` in
    /// the write set; `new` tells that the key held no write. A refused
    /// reservation or a failed spill aborts.
    fn write_entry(
        &mut self,
        tree: Tree,
        key: &[u8],
        value: Option<&[u8]>,
        new: bool,
    ) -> Result<()> {
        let was = self.writes.spilled();
        let core = self.engine.core();
        let mut b = WsBudget {
            pool: &core.pool,
            reads: &mut self.reads,
            charge: &mut self.charge,
            granted: &mut self.ws_granted,
            outside: self.ws_locks + self.wk_bytes,
            limit: self.memory_limit,
            operator_bytes: &self.operator_bytes,
            quota: ws_quota(core.accountant.cap()),
        };
        if let Err(e) = self.writes.insert(tree, key, value, new, &mut b) {
            return Err(self.fail(e));
        }
        if !was && self.writes.spilled() {
            self.on_spill()?;
        }
        Ok(())
    }

    /// Before a large commit (TS-16 Large path): freezes the spilled write
    /// set's entries still in memory and gives the grant they held back to
    /// the pool, so that the commit's workspace (run cursors, the derived
    /// writes' map) finds memory even when the write set took every byte
    /// the pool could give.
    ///
    /// # Errors
    ///
    /// Errors of writing the run.
    pub(crate) fn release_write_set_memory(&mut self) -> Result<()> {
        self.release_writes(false)
    }

    /// Writes the write set out and gives its grant back; with `goes_on`,
    /// less what it needs to take more writes.
    fn release_writes(&mut self, goes_on: bool) -> Result<()> {
        let core = self.engine.core();
        let mut b = WsBudget {
            pool: &core.pool,
            reads: &mut self.reads,
            charge: &mut self.charge,
            granted: &mut self.ws_granted,
            outside: self.ws_locks + self.wk_bytes,
            limit: self.memory_limit,
            operator_bytes: &self.operator_bytes,
            quota: ws_quota(core.accountant.cap()),
        };
        let freed = if goes_on {
            self.writes.release_spare(&mut b)?
        } else {
            self.writes.release(&mut b)?
        };
        if let Some(c) = self.charge.as_mut() {
            c.shrink(freed);
        }
        self.ws_granted = self.ws_granted.saturating_sub(freed);
        Ok(())
    }

    /// Writes the write set out if `bytes` more would pass the memory limit
    /// (FR-LIM-007): the write set is the only holder that can move to
    /// temporary storage at any moment, and it, its locks and its write
    /// keys can hold nearly the whole limit. The caller asks for the bytes
    /// afterwards, and is refused if they still do not fit.
    ///
    /// # Errors
    ///
    /// Those of a spill (TS-14), which abort.
    fn relieve(&mut self, bytes: u64) -> Result<()> {
        if self.ws_granted == 0 || self.check_memory(bytes).is_ok() {
            return Ok(());
        }
        let was = self.writes.spilled();
        if let Err(e) = self.release_writes(true) {
            return Err(self.fail(e));
        }
        if !was && self.writes.spilled() {
            self.on_spill()?;
        }
        Ok(())
    }

    /// [`Transaction::check_memory`] for a holder that cannot do without
    /// `bytes`: a refusal first writes the write set out
    /// ([`Transaction::relieve`]).
    ///
    /// # Errors
    ///
    /// As [`Transaction::check_memory`], when the bytes still do not fit;
    /// those of a spill, which abort.
    pub(crate) fn make_room(&mut self, bytes: u64) -> Result<()> {
        self.relieve(bytes)?;
        self.check_memory(bytes)
    }

    /// Removes the write of `key` in `tree`, which holds one.
    fn cancel_entry(&mut self, tree: Tree, key: &[u8]) -> Result<()> {
        let core = self.engine.core();
        let mut b = WsBudget {
            pool: &core.pool,
            reads: &mut self.reads,
            charge: &mut self.charge,
            granted: &mut self.ws_granted,
            outside: self.ws_locks + self.wk_bytes,
            limit: self.memory_limit,
            operator_bytes: &self.operator_bytes,
            quota: ws_quota(core.accountant.cap()),
        };
        if let Err(e) = self.writes.cancel(tree, key, &mut b) {
            return Err(self.fail(e));
        }
        Ok(())
    }

    /// The write set's write of `key` in `tree`; a failed run read aborts.
    fn own_write(&mut self, tree: Tree, key: &[u8]) -> Result<Option<Option<Vec<u8>>>> {
        match self.writes.get(tree.id(), key) {
            Ok(w) => Ok(w),
            Err(e) => Err(self.fail(e)),
        }
    }

    /// Takes `res` in `mode`, reserving the lock entry (TS-14, TS-08),
    /// unless an escalated graph lock covers it.
    fn lock(&mut self, res: Resource, mode: Mode) -> Result<()> {
        if self.escalation_covers(&res) {
            return Ok(());
        }
        // Before the lock is taken: a first spill releases locks with their
        // charge, and this one is not charged yet. It may cover `res`.
        let bytes = res.charge();
        self.relieve(bytes)?;
        if self.escalation_covers(&res) {
            return Ok(());
        }
        let core = self.engine.core();
        let status = self.engine.status();
        let stopped = || status.and_then(|s| s.reason());
        match core.mvcc.locks.lock_unless(self.id, &res, mode, stopped) {
            // An upgrade changes the mode of an entry already charged.
            Ok(Granted::Already | Granted::Upgraded) => Ok(()),
            Ok(Granted::Now | Granted::AfterWait) => {
                self.reserve(bytes)?;
                if !self.writes.spilled() && self.released_by_escalation(&res) {
                    self.ws_locks += bytes;
                }
                Ok(())
            }
            Err(e) => Err(self.fail(e)),
        }
    }

    /// The committed version of `key` in `tree` that the snapshot sees,
    /// without this transaction's writes and without recording a read.
    pub(crate) fn read_committed(&mut self, tree: Tree, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if tree.is_pending() || self.hidden(tree.id()) {
            return Ok(None);
        }
        let store = self.engine.store();
        let mut v = Vec::new();
        let stamps = match store.get_stamped_near(tree, key, &mut v, Some(&mut self.near)) {
            Ok(s) => s,
            Err(e) => return Err(self.fail(e)),
        };
        let Some(stamps) = stamps else {
            return Ok(None);
        };
        self.entries_read += 1;
        if stamps.created <= self.snapshot {
            return Ok(stamps.visible_at(self.snapshot).then_some(v));
        }
        // Created after the snapshot: the version entries that follow it.
        match store.get_visible(tree, key, self.snapshot, &mut v) {
            Ok(found) => Ok(found.map(|_| v)),
            Err(e) => Err(self.fail(e)),
        }
    }

    /// The reads so far that ended in another leaf than the read before them
    /// ([`Nearby::far`]).
    #[inline]
    pub(crate) fn far_reads(&self) -> u64 {
        self.near.far()
    }

    /// Tests only: the reads that used a leaf found ahead.
    #[cfg(test)]
    pub(crate) fn used_ahead(&self) -> u64 {
        self.near.used_ahead
    }

    /// Finds, for a batch whose row `i` reads keys of `tree` that start with
    /// the `i`th of `ids` and are at or above that identifier followed by
    /// `suffix`, the leaf each read goes to; whether it found any
    /// ([`crate::storage::btree::ahead`]). It reads no entry, so it records
    /// nothing in the read set, and it does not fail.
    pub(crate) fn find_ahead(
        &mut self,
        set: usize,
        tree: Tree,
        suffix: &[u8],
        ids: impl Iterator<Item = Option<u64>>,
    ) -> bool {
        if tree.is_pending() || self.hidden(tree.id()) {
            return false;
        }
        let places = &mut self.near.ahead_mut()[set];
        places.start(suffix, ids);
        self.engine.store().find_ahead(tree, places)
    }

    /// The reads that follow are those of row `i` of the batch of `set`.
    #[inline]
    pub(crate) fn at_row(&mut self, set: usize, i: usize) {
        let places = &mut self.near.ahead_mut()[set];
        places.go_to(i);
        if i.is_multiple_of(GROUP) {
            self.engine.store().touch_ahead(places);
        }
    }

    /// The value of `key` in `tree` at the snapshot, with this
    /// transaction's own writes applied.
    ///
    /// # Errors
    ///
    /// [`Error::Aborted`]; [`Error::TreeDropped`]; [`Error::MemoryLimit`]
    /// for the read set, which aborts; storage errors.
    pub(crate) fn get(&mut self, tree: Tree, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.active()?;
        self.use_tree(tree, false)?;
        self.record_with(tree, || Interval::point(key))?;
        if let Some(w) = self.own_write(tree, key)? {
            return Ok(w);
        }
        self.read_committed(tree, key)
    }

    /// [`Transaction::get`] that records no read (TS-15 Read sets), for a
    /// read whose result a lock the transaction holds keeps valid until it
    /// ends: an edge's endpoint, under its existence lock, which a label or
    /// property change of the endpoint must not fail (TS-15 Write-write
    /// rule).
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn get_locked(&mut self, tree: Tree, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.active()?;
        self.use_tree(tree, false)?;
        if let Some(w) = self.own_write(tree, key)? {
            return Ok(w);
        }
        self.read_committed(tree, key)
    }

    /// Records the read of the entries of `tree` whose keys start with
    /// `prefix`, for a caller that knows without reading them that none is
    /// what it looks for: a name without a token is in no element that the
    /// snapshot sees (rmp #625).
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn read_nothing(&mut self, tree: Tree, prefix: &[u8]) -> Result<()> {
        self.active()?;
        self.use_tree(tree, false)?;
        self.record_with(tree, || Interval::prefix(prefix))
    }

    /// Records the read of the keys `iv` of `tree`, for a caller that knows
    /// their entries from another read in the same snapshot.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn read_known(&mut self, tree: Tree, iv: Interval) -> Result<()> {
        self.active()?;
        self.use_tree(tree, false)?;
        self.record(tree, iv)
    }

    /// Calls `f(key, value)` for every entry of `tree` whose key starts with
    /// `prefix`, in key order, as the snapshot sees it with this
    /// transaction's writes applied, until `f` returns `false`.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn scan_prefix(
        &mut self,
        tree: Tree,
        prefix: &[u8],
        f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<()> {
        let iv = Interval::prefix(prefix);
        self.scan_range(tree, &iv.lo, iv.hi.as_deref(), f)
    }

    /// [`Transaction::scan_prefix`] over the keys `k` with `lo <= k` and,
    /// if `hi` is given, `k < hi`: the read of the interval `[lo, hi)`
    /// (TS-15 Read sets), an index range among them (TS-18).
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn scan_range(
        &mut self,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<()> {
        self.scan_chunk(tree, lo, hi, usize::MAX, f).map(drop)
    }

    /// [`Transaction::scan_range`] that stops after `limit` entries: the
    /// read of `[lo, k]`, `k` the last key it returned. Returns the key to
    /// resume from (the smallest key above `k`) when it returned `limit`
    /// entries, else `None`: the range is done, or `f` stopped it. A query
    /// scan reads in chunks this way, so it holds and reads only what one
    /// batch needs (rmp #45, FR-API-010). It reads through a cursor
    /// ([`Transaction::cursor`]), so it holds one leaf whatever `limit` is.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn scan_chunk(
        &mut self,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        limit: usize,
        f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<Option<Vec<u8>>> {
        self.scan_chunk_in(cursor::ScanMode::Normal, tree, lo, hi, limit, f)
    }

    /// [`Transaction::scan_chunk`] through a cursor of `mode`: a chunk of a
    /// whole-tree read (an export, a projection build) is read in
    /// [`cursor::ScanMode::Bulk`] (TS-14 Cursors).
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn scan_chunk_in(
        &mut self,
        mode: cursor::ScanMode,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        limit: usize,
        mut f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<Option<Vec<u8>>> {
        let mut c = self.cursor(tree, lo, hi, mode)?;
        let mut n = 0usize;
        while let Some((k, v)) = c.next()? {
            if !f(k, v) {
                return Ok(None);
            }
            n += 1;
            if n >= limit {
                let mut r = Vec::with_capacity(k.len() + 1);
                r.extend_from_slice(k);
                r.push(0);
                return Ok(Some(r));
            }
        }
        Ok(None)
    }

    /// Calls `f(key)` for every key of `tree` that starts with `prefix`
    /// and is below `hi`, `prefix`'s end, as the snapshot sees them, when
    /// they are fewer than `limit` and all in one leaf, and the transaction
    /// wrote nothing to the tree: one descent and an in-place read of that
    /// leaf ([`crate::storage::btree::Store::scan_leaf_visible`]), without
    /// a cursor. Records the read of `[prefix, hi)` and returns `true`;
    /// returns `false`, having called `f` on keys the caller must discard
    /// and recorded nothing, when the read needs a cursor
    /// ([`Transaction::scan_chunk`]) instead.
    ///
    /// # Errors
    ///
    /// As [`Transaction::get`].
    pub(crate) fn scan_prefix_in_leaf(
        &mut self,
        tree: Tree,
        prefix: &[u8],
        hi: Option<&[u8]>,
        limit: usize,
        mut f: impl FnMut(&[u8]),
    ) -> Result<bool> {
        self.active()?;
        if tree.is_pending()
            || self.read_log.is_some()
            || !self.writes.unwritten(tree.id())
            || self.hidden(tree.id())
        {
            return Ok(false);
        }
        self.use_tree(tree, false)?;
        let mut n = 0usize;
        let near = Some(&mut self.near);
        let r = self.engine.store().scan_leaf_visible(
            tree,
            prefix,
            prefix,
            hi,
            self.snapshot,
            near,
            |k| {
                // A cursor that returns `limit` entries reports a
                // resume key, which callers read as "the chunk is
                // full" ([`Transaction::scan_chunk`]): such a read
                // takes the cursor.
                n += 1;
                if n >= limit {
                    return false;
                }
                f(k);
                true
            },
        );
        let passed = match r {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(false),
            Err(e) => return Err(self.fail(e)),
        };
        self.entries_read += passed;
        if self.records_reads() {
            let pool = &self.engine.core().pool;
            let iv = Interval {
                lo: prefix.to_vec(),
                hi: hi.map(<[u8]>::to_vec),
            };
            if let Err(e) = self.reads.add(|b| pool.reserve(b), tree.id(), iv) {
                return Err(self.fail(e));
            }
        }
        Ok(true)
    }

    /// Prepares a write of `key` in `tree`: locks the tree S and the key X,
    /// applies the write-write rule and reserves the write key, the first
    /// time this transaction writes the key. Returns whether the key has a
    /// committed version at the snapshot, and whether this is its first
    /// write.
    fn prepare_write(&mut self, tree: Tree, key: &[u8]) -> Result<(bool, bool)> {
        self.active()?;
        if key.len() > MAX_KEY {
            return Err(Error::InvalidArgument("key longer than 1 024 bytes"));
        }
        self.use_tree(tree, true)?;
        let first = self.own_write(tree, key)?.is_none();
        if first && !tree.is_pending() {
            // A tree this transaction creates is visible to no other one,
            // and its entries replace none: no lock, no write-write rule.
            self.lock(
                Resource::Key {
                    tree: tree.id(),
                    key: key.into(),
                },
                Mode::X,
            )?;
            // The write-write rule (TS-15): with the lock held, no other
            // transaction can change the entry; one that changed it after
            // the snapshot has committed and published. Under an escalated
            // graph lock no other writer of the graph runs.
            self.unchanged(tree, key)?;
        }
        if first && !self.writes.spilled() {
            // Its write key (TS-14), which a spilled write set does not
            // need. The version entry the commit keeps of the replaced
            // entry is on disk and reserves nothing (TS-06 Version entries,
            // FR-LIM-005).
            let wk = WriteKeys::charge_of(key);
            self.relieve(wk)?;
            if !self.writes.spilled() {
                self.reserve(wk)?;
                self.wk_bytes += wk;
            }
        }
        // The committed version the snapshot sees: the value a delete
        // removes, and whether a put over a pending delete creates.
        Ok((self.read_committed(tree, key)?.is_some(), first))
    }

    /// Puts `value` under `key` in `tree`, in the write set.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key over 1 024 bytes, which does
    /// not abort; [`Error::Serialization`], [`Error::Deadlock`],
    /// [`Error::MemoryLimit`], [`Error::TransactionMemoryLimit`] (a write
    /// set that cannot spill), which abort; [`Error::TreeDropped`];
    /// [`Error::Aborted`]; storage errors, a failed spill included.
    pub(crate) fn put(&mut self, tree: Tree, key: &[u8], value: &[u8]) -> Result<()> {
        let (_, first) = self.prepare_write(tree, key)?;
        self.write_entry(tree, key, Some(value), first)
    }

    /// Deletes `key` from `tree`, in the write set. Returns whether the key
    /// was present. Deleting a key absent at the snapshot and not written
    /// by this transaction changes nothing and takes no lock; it is a read
    /// of its absence.
    ///
    /// # Errors
    ///
    /// As [`Transaction::put`].
    pub(crate) fn delete(&mut self, tree: Tree, key: &[u8]) -> Result<bool> {
        self.active()?;
        self.use_tree(tree, false)?;
        self.record_with(tree, || Interval::point(key))?;
        let own = self.own_write(tree, key)?.map(|w| w.is_some());
        if own.is_none() && self.read_committed(tree, key)?.is_none() {
            return Ok(false);
        }
        let was = own.unwrap_or(true);
        let (committed, first) = self.prepare_write(tree, key)?;
        if committed {
            self.write_entry(tree, key, None, first)?;
        } else {
            // Created by this transaction: the delete undoes the creation.
            self.cancel_entry(tree, key)?;
        }
        Ok(was)
    }

    /// Drops `tree`: at commit, its directory entry records the drop, and
    /// garbage collection frees its pages once no snapshot below the drop
    /// remains (TS-14). Takes an X lock on the tree, which waits for its
    /// writers.
    ///
    /// # Errors
    ///
    /// As [`Transaction::put`].
    pub(crate) fn drop_tree(&mut self, tree: Tree) -> Result<()> {
        self.active()?;
        if tree.is_pending() {
            // Created by this transaction: it is never created.
            if !self.created.iter().any(|t| t.id == tree.id()) {
                return Err(Error::TreeDropped(tree.id()));
            }
            self.created.retain(|t| t.id != tree.id());
            self.writes.void_tree(tree.id());
            return Ok(());
        }
        self.lock(Resource::Tree(tree.id()), Mode::X)?;
        self.use_tree(tree, true)?;
        let key = tree.id().to_be_bytes();
        self.reserve(WriteKeys::charge_of(&key) + WRITE_OVERHEAD + 16)?;
        if !self.drops.contains(&tree) {
            self.drops.push(tree);
        }
        Ok(())
    }

    /// Commits the transaction (TS-16) and ends it. Returns its commit
    /// timestamp, or `None` if it wrote nothing (read-only, FR-TX-010).
    ///
    /// # Errors
    ///
    /// [`Error::Serialization`] if validation fails (FR-TX-009);
    /// [`Error::Aborted`]; [`Error::Stopped`] if its status was stopped
    /// first; the errors of [`Engine::commit_transaction`]. The transaction is ended in every
    /// case; its writes are not visible unless it returned `Ok`.
    pub(crate) fn commit(mut self) -> Result<Option<u64>> {
        self.active()?;
        self.engine.begin_commit()?;
        let engine = Engine::handle(self.engine.core_arc());
        let r = engine.commit_transaction(&mut self);
        #[cfg(test)]
        if r.is_ok() {
            crate::storage::wal::TestPoints::run(&engine.core().wal.points.after_commit);
        }
        // Step 10: the locks are released after publication.
        self.end();
        self.state = State::Aborted;
        engine.core().mvcc.notify_gc();
        r
    }

    /// Commits the transaction, as [`Transaction::commit`], with the tree
    /// that `built` holds installed by the same commit: a constraint and its
    /// owned index commit together (TS-18 Constraints). Then, or on failure,
    /// the build's pages that the tree does not use are released
    /// ([`crate::storage::btree::bulk`]).
    ///
    /// # Errors
    ///
    /// As [`Transaction::commit`].
    pub(crate) fn commit_installing(
        mut self,
        built: crate::storage::btree::bulk::Built<'_>,
    ) -> Result<Option<u64>> {
        self.active()?;
        let engine = Engine::handle(self.engine.core_arc());
        // Before the commit begins, so that a stop ends the wait for a
        // running backup; not held by the release of the unused pages,
        // which takes it itself.
        let request = self.engine.share();
        let installs = request.install_step()?;
        self.engine.begin_commit()?;
        let r = engine.commit_transaction_installing(&mut self, &[(&built, None)]);
        #[cfg(test)]
        if r.is_ok() {
            crate::storage::wal::TestPoints::run(&engine.core().wal.points.after_commit);
        }
        drop(installs);
        drop(built);
        self.end();
        self.state = State::Aborted;
        engine.core().mvcc.notify_gc();
        r
    }

    /// Commits the transaction, as [`Transaction::commit`], with every
    /// tree of `built` installed by the same commit into the existing tree
    /// it is paired with: the install of a fast initial load (TS-26 step
    /// 6). Then, or on failure, the builds' unused pages are released.
    ///
    /// # Errors
    ///
    /// As [`Transaction::commit`].
    pub(crate) fn commit_installing_all(
        mut self,
        built: Vec<(crate::storage::btree::bulk::Built<'_>, Tree)>,
    ) -> Result<Option<u64>> {
        self.active()?;
        let engine = Engine::handle(self.engine.core_arc());
        // As in [`Transaction::commit_installing`]; the load's latch keeps
        // backups out, so this does not wait.
        let request = self.engine.share();
        let installs = request.install_step()?;
        self.engine.begin_commit()?;
        let pairs: Vec<(&crate::storage::btree::bulk::Built<'_>, Option<Tree>)> =
            built.iter().map(|(b, t)| (b, Some(*t))).collect();
        let r = engine.commit_transaction_installing(&mut self, &pairs);
        #[cfg(test)]
        if r.is_ok() {
            crate::storage::wal::TestPoints::run(&engine.core().wal.points.after_commit);
        }
        drop(installs);
        drop(pairs);
        drop(built);
        self.end();
        self.state = State::Aborted;
        engine.core().mvcc.notify_gc();
        r
    }

    /// Aborts the transaction: nothing it wrote becomes visible.
    pub(crate) fn abort(mut self) {
        self.end();
        self.state = State::Aborted;
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if self.state == State::Active {
            self.end();
        }
    }
}
