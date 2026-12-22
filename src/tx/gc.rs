//! Garbage collection (TS-14) on the thread `lpg-gc` (TS-02), which also
//! runs the distinct-key recounts that are due after each pass (TS-17,
//! [`crate::index::refresh_distinct`]), as PostgreSQL's autovacuum workers
//! run ANALYZE beside VACUUM (R-PG @ `71e406c`
//! `src/backend/postmaster/autovacuum.c:2143-2147`).
//!
//! A pass runs when the thread starts after an open that recovered from a
//! crash, after commits (they notify the thread) and every `gc_interval`
//! (30 seconds by default, [`crate::storage::engine::Tuning`]), never on an
//! unusable database.
//! With the horizon H, the oldest snapshot ([`super::mvcc::horizon`]), it:
//! - frees the write-key sets of commits at or below the oldest snapshot of
//!   any running serializable transaction, and the summaries whose
//!   `max_ts` is at or below it ([`super::conflict`], TS-15 Retention);
//! - consumes the garbage tree (TS-14 Garbage tree, design D6) in key
//!   order up to H, one chunk of at most [`CHUNK`] entries at a time: the
//!   chunk is read outside the commit latch, with the leaves of its
//!   targets, then, under the latch, each target that still carries its
//!   delete stamp is removed with its overflow chain, version entries
//!   (TS-06) among them, and its garbage entry go, in internal batches of
//!   a bounded number of pages ([`batch_pages`]) that join the open WAL
//!   group without a commit timestamp (TS-09 Members); the pass waits for
//!   the group, without the latch, once as many pages are not durable;
//!   leaves a batch rewrites drop their frozen `created_ts` (TS-06);
//! - frees the pages of each dropped tree of the chunk in internal batches
//!   of at most [`FREE_BATCH_PAGES`] pages, releasing the latch between
//!   them ([`Store::free_dropped_step`]).
//!
//! **Why no queue and no scan.** Every delete stamp and every tree drop
//! has its garbage entry, written by the batch that sets the stamp
//! (`src/storage/btree/write.rs`; [`crate::tx::commit`]), so the work
//! survives a crash with the stamps, and a garbage batch lost with its
//! WAL group leaves both its targets and its garbage entries for a later
//! pass. Open scans nothing: after recovery H is the highest commit, and
//! the thread's first pass drains the garbage by range reads. The work is
//! a horizon-gated queue kept in a logged tree, the pattern of redb's
//! pending-free tree, keyed by the freeing transaction and consumed below
//! the oldest reader (R-REDB @ `2007711` `src/transactions.rs:150-205,
//! 2311-2378`), and of LMDB's free tree, read from the oldest record while
//! its transaction is below the oldest reader (R-LMDB
//! `libraries/liblmdb/mdb.c:2789-2835`). The bounded chunk is PostgreSQL
//! VACUUM's: its dead-item store is bounded by `maintenance_work_mem`, and
//! when it fills, the collected items are removed before the heap scan
//! goes on (R-PG @ `71e406c`
//! `src/backend/access/heap/vacuumlazy.c:1348-1373`).
//!
//! **Dropped trees.** A target in a tree whose free is in progress is left
//! to the free walk, which removes the garbage entries of the leaves it
//! frees; a target in a tree already freed has no entry left to remove.
//!
//! Memgraph collects garbage from the oldest active start timestamp,
//! every 30 s by default (R-MG `src/storage/v2/inmemory/storage.cpp:3044,
//! 3115`; `src/flags/general.cpp:105`). PostgreSQL logs pruning as its own
//! WAL record outside any commit (R-PG `src/backend/access/heap/pruneheap.c:1354-1359`).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::mvcc;
use crate::obs::names::transactions::{GC_FAILURES, OLDEST_SNAPSHOT_AGE, VERSIONS_KEPT};
use crate::storage::btree::{CommitLatch, FREE_BATCH_PAGES, Store, Tree, decode_garbage_key};
use crate::storage::engine::Core;
use crate::storage::error::Result;
use crate::storage::page::PAGE_SIZE;

/// Garbage entries one chunk of a pass holds (TS-14 Pass, design D6).
pub(crate) const CHUNK: usize = 1024;

/// The bytes a chunk charges for each of its garbage entries, besides the
/// key's own bytes: its slots in the chunk and in the list of entries to
/// remove (56 bytes).
pub(crate) const ENTRY_OVERHEAD: u64 = 64;

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pass {
    /// The horizon used.
    pub(crate) horizon: u64,
    /// Committed write-key sets and summaries freed.
    pub(crate) write_keys: usize,
    /// Delete-stamped entries removed.
    pub(crate) removed: usize,
    /// Dropped trees whose pages were all freed.
    pub(crate) trees: usize,
    /// The WAL group the last internal batch joined, if one ran.
    pub(crate) group: Option<u64>,
}

/// The garbage-tree keys of one chunk and the charge of their bytes.
type Chunk = (Vec<Box<[u8]>>, Option<crate::storage::memory::Reservation>);

/// What the pass knows of a tree a garbage entry names.
#[derive(Debug, Clone)]
enum Target {
    /// Not in the directory: freed whole.
    Gone,
    /// Being freed by the walk of a dropped tree: its entries go with it.
    Freeing,
    /// Intact, live or dropped: its entries are removed one by one.
    Intact(Tree),
}

/// The pages one internal batch of a pass may change, and the pass may
/// leave not durable before it waits: a sixteenth of the memory cap. They
/// cannot be evicted until their group is durable, and a batch holds an
/// undo copy of each besides, so without a bound a pass takes every frame
/// of a small pool and other threads' reads are refused (rmp #378).
fn batch_pages(core: &Core) -> usize {
    let pages = core.accountant.cap() / PAGE_SIZE as u64 / 16;
    usize::try_from(pages).unwrap_or(usize::MAX).max(1)
}

/// Runs one garbage-collection pass (module documentation).
///
/// # Errors
///
/// [`crate::storage::error::Error::Unusable`]; storage errors of the reads
/// of a chunk, among them [`crate::storage::error::Error::MemoryLimit`],
/// and errors of an internal batch, which is undone. After any of them the
/// garbage entries not yet consumed stay for the next pass.
pub(crate) fn pass(core: &Core) -> Result<Pass> {
    core.health.check()?;
    let store = core.store();
    let mvcc = &core.mvcc;
    let published = core.wal.progress.published_ts();
    let horizon = mvcc::horizon(&mvcc.snapshots, published);
    let mut out = Pass {
        horizon,
        write_keys: mvcc
            .committed
            .collect(mvcc::horizon(&mvcc.serializable, published)),
        ..Pass::default()
    };
    let Some(garbage) = core.trees.garbage() else {
        return Ok(out);
    };
    #[cfg(test)]
    if mvcc
        .gc_fail_read
        .swap(false, crate::sync::atomic::Ordering::SeqCst)
    {
        return Err(crate::storage::error::Error::MemoryLimit { requested: 0 });
    }
    // The first key after the last chunk read.
    let mut from: Vec<u8> = Vec::new();
    let hi = horizon.saturating_add(1).to_be_bytes();
    let budget = batch_pages(core);
    // Pages changed since the pass last waited for its groups.
    let mut undurable = 0;
    loop {
        let (chunk, _charge) = read_chunk(core, &store, garbage, &from, &hi)?;
        let Some(last) = chunk.last() else {
            return Ok(out);
        };
        from.clear();
        from.extend_from_slice(last);
        from.push(0);
        // Trees named by the chunk, and their leaves read into the pool.
        let mut targets: HashMap<u64, Target> = HashMap::new();
        let mut drops: Vec<(u64, u64)> = Vec::new();
        // The garbage entries to remove, each with its target's tree unless
        // that tree was freed whole.
        let mut entries: Vec<(Option<Tree>, &[u8])> = Vec::with_capacity(chunk.len());
        for k in &chunk {
            let (deleted, tree, key) = decode_garbage_key(k).ok_or_else(|| malformed(core))?;
            if tree == 0 {
                drops.push((deleted, id_of(key).ok_or_else(|| malformed(core))?));
                continue;
            }
            match target(&store, &mut targets, tree)? {
                // The free walk removes this entry with its leaf.
                Target::Freeing => {}
                Target::Gone => entries.push((None, k)),
                Target::Intact(t) => {
                    store.get_stamps(t, key)?;
                    entries.push((Some(t), k));
                }
            }
        }
        // The batch's pages: the splits and page frees of a chunk of
        // deletes; the reserve is not a bound (TS-05), an overrun extends
        // the file under the latch.
        core.data.ensure(8 + chunk.len() as u64 / 64)?;
        // In internal batches of at most `budget` pages. A batch runs under
        // the commit latch, which is released between batches, and a
        // target's stamp is checked under it.
        let mut rest = &entries[..];
        while !rest.is_empty() {
            let mut st = store.lock();
            core.health.check()?;
            let mut removed = 0;
            let mut done = (0, 0);
            let items = rest.iter().map(|&(tree, garbage)| {
                let Some(t) = tree else {
                    return Ok((None, garbage));
                };
                let (deleted, _, key) =
                    decode_garbage_key(garbage).ok_or_else(|| malformed(core))?;
                // A garbage entry and its stamp move together, so the
                // target carries `deleted`; anything else is left.
                let stamped = store
                    .get_stamps(t, key)?
                    .is_some_and(|s| s.deleted == deleted);
                removed += usize::from(stamped);
                Ok((stamped.then_some((t, key)), garbage))
            });
            let seq = internal_batch(core, &store, &mut st, horizon, |store, st| {
                done = store.apply_internal(st, Some(&core.wal), budget, items)?;
                Ok(())
            })?;
            drop(st);
            rest = &rest[done.0..];
            out.removed += removed;
            out.group = Some(seq);
            // The pages of batches not durable yet cannot be evicted
            // (TS-08): past the budget, the pass waits for them.
            undurable += done.1;
            if undurable >= budget {
                core.wal.wait_durable(seq)?;
                undurable = 0;
            }
            #[cfg(test)]
            settle(core, seq)?;
            #[cfg(test)]
            core.mvcc.note_chunk_batch()?;
        }
        for (dropped, id) in drops {
            if let Some(seq) = free_dropped(core, &store, horizon, id, dropped, &mut out)? {
                out.group = Some(seq);
            }
        }
    }
}

/// Reads the next chunk of at most [`CHUNK`] garbage-tree keys at or above
/// `from` and below `hi`, without the commit latch, charging their bytes
/// to the accountant through the pool, which evicts before it refuses
/// (TS-08). Returns the keys and the charge, held until the chunk is done.
///
/// # Errors
///
/// [`crate::storage::error::Error::MemoryLimit`]; errors of the scan.
fn read_chunk(
    core: &Core,
    store: &Store<'_>,
    garbage: Tree,
    from: &[u8],
    hi: &[u8],
) -> Result<Chunk> {
    let mut chunk: Vec<Box<[u8]>> = Vec::new();
    let mut bytes = 0u64;
    store.scan_range_stamped(garbage, from, Some(hi), |k, _, _| {
        bytes += k.len() as u64 + ENTRY_OVERHEAD;
        chunk.push(k.into());
        chunk.len() < CHUNK
    })?;
    #[cfg(test)]
    core.mvcc.note_chunk(chunk.len(), bytes);
    let charge = if bytes > 0 {
        Some(core.pool.reserve(bytes)?)
    } else {
        None
    };
    Ok((chunk, charge))
}

/// The state of tree `id`, read once per chunk.
///
/// # Errors
///
/// As [`Store::tree_drop_state`].
fn target(store: &Store<'_>, cache: &mut HashMap<u64, Target>, id: u64) -> Result<Target> {
    if let Some(t) = cache.get(&id) {
        return Ok(t.clone());
    }
    let t = match store.tree_drop_state(id)? {
        None => Target::Gone,
        Some((_, _, Some(_))) => Target::Freeing,
        Some((t, _, None)) => Target::Intact(t),
    };
    cache.insert(id, t.clone());
    Ok(t)
}

/// Frees the pages of tree `id`, dropped at `dropped`, in internal batches
/// of at most [`FREE_BATCH_PAGES`] pages, each under the commit latch and
/// joining the open group. A tree that an index build reads stays until
/// the build ends (`crate::index::build`); a tree already freed, or one
/// whose drop the directory does not record at `dropped`, is left.
/// Returns the WAL group of the last batch, if one ran.
///
/// # Errors
///
/// Storage errors; errors of a batch, which is undone: the walk resumes
/// from the cursor of the last batch that succeeded.
fn free_dropped(
    core: &Core,
    store: &Store<'_>,
    horizon: u64,
    id: u64,
    dropped: u64,
    out: &mut Pass,
) -> Result<Option<u64>> {
    let mut group = None;
    loop {
        // A free step's pages: one free-list trunk per 1 018 pages freed,
        // the directory leaf and garbage-tree leaves.
        core.data.ensure(8)?;
        let mut st = store.lock();
        core.health.check()?;
        let Some((tree, d, cursor)) = store.tree_drop_state(id)? else {
            return Ok(group);
        };
        if d != dropped || core.builds.uses(id) {
            return Ok(group);
        }
        let mut step = (false, 0);
        let seq = internal_batch(core, store, &mut st, horizon, |store, st| {
            step = store.free_dropped_step(
                st,
                Some(&core.wal),
                tree,
                dropped,
                cursor.as_deref(),
                FREE_BATCH_PAGES,
            )?;
            Ok(())
        })?;
        group = Some(seq);
        drop(st);
        #[cfg(test)]
        settle(core, seq)?;
        #[cfg(test)]
        core.mvcc.note_free_step(step.1)?;
        if step.0 {
            out.trees += 1;
            return Ok(group);
        }
    }
}

/// Runs `body`, one internal batch, under the commit latch `st` with the
/// freeze horizon `horizon` (TS-14), then joins it to the open WAL group
/// without a commit timestamp (TS-09 Members). Returns the group.
///
/// # Errors
///
/// Errors of `body`, whose batch is undone.
fn internal_batch(
    core: &Core,
    store: &Store<'_>,
    st: &mut CommitLatch<'_>,
    horizon: u64,
    body: impl FnOnce(&Store<'_>, &mut crate::storage::btree::WriteState) -> Result<()>,
) -> Result<u64> {
    st.set_freeze_horizon(horizon);
    let r = body(store, st);
    st.set_freeze_horizon(0);
    r?;
    let log = st.log();
    log.group.join_batch();
    let seq = log.group.seq();
    core.wal.note_member(seq);
    Ok(seq)
}

/// Tests only: with [`super::mvcc::GcTrace::settle`], waits, without the
/// commit latch, until group `seq`, which an internal batch of the pass
/// joined, is durable, so that each batch of a pass has a group of its
/// own. A pass is several internal batches with the latch released between
/// them, and the WAL writer closes a group as soon as a member has joined
/// it, so how the batches share groups, and with them the WAL writes and
/// syncs, depends on scheduling; a fault sweep that counts calls needs
/// them fixed (rmp #80 FINDING).
///
/// # Errors
///
/// The WAL writer's failure.
#[cfg(test)]
fn settle(core: &Core, seq: u64) -> Result<()> {
    if core.mvcc.gc_trace().settle {
        core.wal.wait_durable(seq)?;
    }
    Ok(())
}

/// The tree identifier of a dropped tree's garbage entry.
fn id_of(key: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(key.try_into().ok()?))
}

/// A garbage-tree key that does not decode: corruption, which makes the
/// database unusable (TS-12).
fn malformed(core: &Core) -> crate::storage::error::Error {
    core.health.fail(crate::storage::error::Error::Corruption(
        "malformed garbage-tree entry".into(),
    ))
}

/// Tests only: locations whose collector starts paused (`Mvcc::gc_paused`),
/// so a test observes an open before any pass. Keyed by location, so
/// tests in one process do not interfere.
#[cfg(all(test, not(any(loom, shuttle))))]
pub(crate) static PAUSED_AT_START: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// Garbage entries [`report_snapshots`] counts between two looks at the
/// collector's stop flag.
const COUNT_CHECK: u64 = 1024;

/// Sets the gauges of what the oldest snapshot holds back (rmp #426). The
/// versions are counted by a scan of their garbage entries, so only once
/// every `interval`, `counted` being the last time, and only while a
/// snapshot is behind; a scan that fails, or that the collector's stop
/// ends, leaves the gauge as it was.
pub(super) fn report_snapshots(core: &Core, interval: Duration, counted: &mut Option<Instant>) {
    let published = core.wal.progress.published_ts();
    let latest = published.load(crate::sync::atomic::Ordering::SeqCst);
    let horizon = mvcc::horizon(&core.mvcc.snapshots, published);
    let age = latest.saturating_sub(horizon);
    core.sink.gauge(OLDEST_SNAPSHOT_AGE, age);
    if age == 0 {
        core.sink.gauge(VERSIONS_KEPT, 0);
        return;
    }
    if counted.is_some_and(|t| t.elapsed() < interval) {
        return;
    }
    let Some(garbage) = core.trees.garbage() else {
        return;
    };
    let lo = horizon.saturating_add(1).to_be_bytes();
    let mut kept = 0u64;
    let mut stopped = false;
    let scan = core
        .store()
        .scan_range_stamped(garbage, &lo, None, |_, _, _| {
            // `close` waits for this thread, and the garbage may be long.
            if kept.is_multiple_of(COUNT_CHECK) {
                stopped = core.mvcc.gc_stopped();
            }
            kept += 1;
            !stopped
        });
    if scan.is_ok() && !stopped {
        core.sink.gauge(VERSIONS_KEPT, kept);
        *counted = Some(Instant::now());
    }
}

/// The loop of thread `lpg-gc`: with `first`, after an open that
/// recovered from a crash, a first pass at once, which drains what the
/// crash left; then a pass after each notifying commit and every
/// `interval`, until the garbage collector is stopped. Once the database
/// is unusable, it only waits for the stop. After a clean close the last
/// pass has left nothing at or below any later horizon, unless it failed;
/// what a failed pass left waits for the first commit or interval.
pub(crate) fn run_thread(core: &crate::sync::Arc<Core>, interval: Duration, first: bool) {
    #[cfg(all(test, not(any(loom, shuttle))))]
    if PAUSED_AT_START
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&core.location)
    {
        *core
            .mvcc
            .gc_paused
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner) = true;
    }
    if first {
        core.mvcc.notify_gc();
    }
    let mut counted = None;
    while core.mvcc.wait_gc(interval) {
        if core.health.is_unusable() {
            continue;
        }
        report_snapshots(core, interval, &mut counted);
        // Held until the pass ends: a test that pauses the collector waits
        // for a pass in flight (`Mvcc::gc_paused`).
        #[cfg(test)]
        let paused = core
            .mvcc
            .gc_paused
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner);
        #[cfg(test)]
        if *paused {
            continue;
        }
        // A failed pass is undone and its garbage stays for the next one; a
        // failed recount leaves its counter: the next wake retries it.
        for r in [
            pass(core).map(drop),
            crate::index::refresh_distinct(core, false).map(drop),
        ] {
            if let Err(e) = r {
                core.sink.counter(GC_FAILURES, 1);
                tracing::error!(
                    target: "lpg::background",
                    thread = "lpg-gc",
                    error = %e,
                    unusable = core.health.is_unusable(),
                    "a garbage-collection pass failed"
                );
            }
        }
    }
}
