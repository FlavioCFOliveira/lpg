//! The commit protocol (TS-16).
//!
//! A transaction's commit ([`Engine::commit_transaction`]) runs every step:
//!
//! 1. **Read-only** (it wrote nothing): end the snapshot and return;
//!    nothing is validated, logged or published (FR-TX-010).
//! 2. **Reserve file space** outside the latch: the reserve of unused pages
//!    is made to cover the TS-05 estimate. ENOSPC fails the transaction
//!    before it takes the latch; reads continue (FR-REC-007).
//! 3. **Commit latch**, and the next commit timestamp. A commit that fails
//!    under the latch never stores its timestamp, so the next commit draws
//!    the same value and the published timestamps have no gap.
//! 4. **Serializable only:** validate the read set against the write keys
//!    of every commit after the snapshot, exact or summarised (TS-15); an
//!    overlap fails with [`Error::Serialization`] (GQLSTATUS 25N11).
//! 5. **Register the write-key set** (TS-15 Write keys), folded into
//!    summaries above Qw (TS-15 Summaries).
//! 6. **Apply** the batch built from the write set, every entry stamped
//!    with `commit_ts` (TS-06 Stamps). Each put over an existing entry
//!    first keeps that entry as a version entry in the same tree, then
//!    overwrites it (TS-06 Version entries, apply order), so a reader whose
//!    snapshot is older always finds a visible entry. A failure is undone
//!    ([`crate::storage::btree::Store::apply_batch`]): the version entries
//!    are page changes, restored with the pages; the undo also withdraws
//!    the write keys.
//! 7. **Join** the open WAL group, then release the latch.
//! 8. **Wait** until the group is durable (FR-TX-002).
//! 9. **Publish**: the WAL writer publishes each group's timestamps once the
//!    group is durable, in group order ([`crate::storage::wal::Progress`]).
//! 10. **Release the locks** (TS-15), then wake garbage collection.
//!
//! Step 6 also writes the garbage entries of the batch (TS-14 Garbage
//! tree): the B+tree writer adds one for each delete stamp it sets, a
//! version entry's included, and moves it with the stamp
//! (`src/storage/btree/write.rs`); the batch adds one for each tree the
//! transaction drops. Each is therefore logged and atomic with its stamp.
//!
//! Snapshot-isolation transactions run every step except 4.
//!
//! **Unknown outcome.** Once a commit's `COMMIT` record began to be written,
//! by step 8 or L4, a failure does not tell whether the next open finds the
//! commit, so it is [`Error::CommitUnknown`], which holds the failure. A
//! failure before that point is returned as it is, and the commit is never
//! stored ([`crate::storage::wal::Progress::begin_commit_frame`]). The commits
//! that are only a step of other work, such as those of tokens and of a bulk
//! build, return the bare failure: what they are a step of is not committed.
//!
//! Without the transaction layer, a commit's input is the whole batch, and
//! it runs steps 2, 3 and 6-9 only (TS-16 Batch): [`Engine::commit`], used
//! by the storage tests and the bulk build.

use std::collections::{BTreeMap, HashMap};

/// Stops a large commit at `$at` when a test asked for it
/// ([`crate::storage::engine::Core::large_crash`]); nothing outside tests.
macro_rules! crash {
    ($core:expr, $at:expr) => {{
        #[cfg(test)]
        let r = crash_point($core, $at);
        #[cfg(not(test))]
        let r = {
            let _ = $core;
            Ok::<(), Error>(())
        };
        r
    }};
}

use crate::sync::atomic::{AtomicU64, Ordering};

use super::conflict::{Interval, WriteKeys};
use super::{Isolation, Transaction, mvcc};
use crate::catalog::{CATALOG_TREE, Effects};
use crate::index::{Derived, PLACEHOLDER_TS};
use crate::obs::names::transactions::FAILED_COMMITS;
use crate::storage::btree::bulk::{Built, Install};
use crate::storage::btree::{
    CommitLatch, DIRECTORY, GARBAGE_PREFIX, Keys, LeafChanges, MAX_KEY, NewTree, Store, Tree,
    Write, WriteState, copy_cap, dropped_directory_entry, frame_cap, garbage_key,
};
use crate::storage::engine::Engine;
use crate::storage::error::{Error, Result};
use crate::storage::memory::Reservation;
use crate::storage::pool::SYSTEM_PINS;
use crate::storage::recovery::{LargeCommit, Logical};
use crate::storage::wal::record::{self, Encoded};
use crate::storage::wal::{Counters, OpenGroup, Wal};

/// Bytes of a page, for the large-path selection rule (TS-08: a frame per
/// page of the cap).
const PAGE_BYTES: u64 = crate::storage::page::PAGE_SIZE as u64;

/// High-water marks of the identifier counters a commit raises (TS-05):
/// each is the next value to hand out after the commit. A counter is never
/// lowered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ids {
    /// Next element identifier.
    pub(crate) next_element_id: u64,
    /// Next catalog object identifier.
    pub(crate) next_catalog_id: u64,
    /// Next token identifier.
    pub(crate) next_token_id: u64,
}

/// The upper bound of every identifier counter (TS-07: kept below 2⁶³).
pub(crate) const ID_LIMIT: u64 = 1 << 63;

/// The in-memory identifier counters of an open database (TS-07
/// Drawing): element, catalog-object and token identifiers are drawn when
/// the write that needs them enters the write set. An identifier drawn by a
/// transaction that aborts is skipped; the counters never decrease while
/// the database is open. Each commit records their current values as its
/// high-water marks ([`IdCounters::current`]), and open restarts them from
/// the recovered marks.
#[derive(Debug, Default)]
pub(crate) struct IdCounters {
    element: AtomicU64,
    catalog: AtomicU64,
    token: AtomicU64,
}

impl IdCounters {
    /// Counters whose next values are `ids`.
    pub(crate) fn new(ids: Ids) -> IdCounters {
        IdCounters {
            element: AtomicU64::new(ids.next_element_id),
            catalog: AtomicU64::new(ids.next_catalog_id),
            token: AtomicU64::new(ids.next_token_id),
        }
    }

    fn draw(counter: &AtomicU64) -> Result<u64> {
        let id = counter.fetch_add(1, Ordering::Relaxed);
        if id >= ID_LIMIT {
            return Err(Error::InvalidArgument("identifier counter exhausted"));
        }
        Ok(id)
    }

    /// Draws an element identifier.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] once 2⁶³ identifiers are drawn.
    pub(crate) fn element(&self) -> Result<u64> {
        IdCounters::draw(&self.element)
    }

    /// Draws a catalog-object identifier.
    ///
    /// # Errors
    ///
    /// As [`IdCounters::element`].
    pub(crate) fn catalog(&self) -> Result<u64> {
        IdCounters::draw(&self.catalog)
    }

    /// Draws a token identifier.
    ///
    /// # Errors
    ///
    /// As [`IdCounters::element`].
    pub(crate) fn token(&self) -> Result<u64> {
        IdCounters::draw(&self.token)
    }

    /// The next value of each counter: the high-water marks a commit
    /// records, read under the commit latch.
    pub(crate) fn current(&self) -> Ids {
        let load = |c: &AtomicU64| c.load(Ordering::Relaxed).min(ID_LIMIT);
        Ids {
            next_element_id: load(&self.element),
            next_catalog_id: load(&self.catalog),
            next_token_id: load(&self.token),
        }
    }
}

/// The outcome of a successful commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Committed {
    /// The commit timestamp.
    pub(crate) commit_ts: u64,
    /// Trees the commit created, in order.
    pub(crate) trees: Vec<Tree>,
}

impl Engine {
    /// Commits `batch` as one unit (TS-16 steps 2, 3, 6–9) and raises the
    /// identifier counters to `ids`. Returns once the commit's WAL group is
    /// on stable storage.
    ///
    /// # Errors
    ///
    /// [`crate::storage::error::Error::InvalidArgument`] for a key over
    /// 1 024 bytes; ENOSPC or
    /// [`crate::storage::error::Error::MemoryLimit`], with nothing applied
    /// and the database usable; any other error, with the database
    /// unusable: a failed apply (undone), or a failed write or sync of the
    /// commit's group.
    pub(crate) fn commit(&self, batch: &[Write<'_>], ids: Ids) -> Result<Committed> {
        self.commit_with(batch, 0, ids)
    }

    /// Commits the creation of `n` empty trees, as [`Engine::commit`].
    ///
    /// # Errors
    ///
    /// As [`Engine::commit`].
    #[cfg(test)]
    pub(crate) fn create_trees(&self, n: usize) -> Result<Vec<Tree>> {
        Ok(self.commit_with(&[], n, Ids::default())?.trees)
    }

    /// Commits a batch that first creates `new_trees` trees, then applies
    /// `batch`.
    ///
    /// # Errors
    ///
    /// As [`Engine::commit`].
    pub(crate) fn commit_with(
        &self,
        batch: &[Write<'_>],
        new_trees: usize,
        ids: Ids,
    ) -> Result<Committed> {
        let r = self.commit_steps(batch, new_trees, ids);
        self.note_commit_result(&r);
        r
    }

    fn commit_steps(&self, batch: &[Write<'_>], new_trees: usize, ids: Ids) -> Result<Committed> {
        let core = self.core();
        core.health.check()?;
        let store = core.store();
        // Step 2.
        self.reserve_space(&store, batch, new_trees)?;
        // Step 3.
        let st = store.lock();
        self.commit_latched(st, ids, |store, st, wal, _| {
            store.apply_batch(st, Some(wal), batch, new_trees)
        })
    }

    /// TS-16 step 2: makes the reserve of unused pages cover the TS-05
    /// estimate of `batch` (skipped by tests that need an overrun).
    fn reserve_space(
        &self,
        store: &Store<'_>,
        batch: &[Write<'_>],
        new_trees: usize,
    ) -> Result<()> {
        let core = self.core();
        #[cfg(test)]
        let reserve = !core
            .skip_reserve
            .load(crate::sync::atomic::Ordering::Relaxed);
        #[cfg(not(test))]
        let reserve = true;
        if reserve {
            core.data.ensure(store.estimate(batch, new_trees)?)?;
        }
        Ok(())
    }

    /// TS-16 steps 3 and 6-9 with the commit latch `st` already held:
    /// draws `commit_ts`, runs `apply` with it (steps 4 to 6, which must
    /// undo themselves on failure), joins the open group, releases the
    /// latch and waits until the group is durable. The bulk build calls it
    /// after building its pages under the latch (`storage::btree::bulk`).
    ///
    /// # Errors
    ///
    /// Errors of `apply`; the WAL writer's failure (step 8).
    pub(crate) fn commit_latched(
        &self,
        st: CommitLatch<'_>,
        ids: Ids,
        apply: impl FnOnce(&Store<'_>, &mut WriteState, &Wal, u64) -> Result<Vec<Tree>>,
    ) -> Result<Committed> {
        let (committed, seq) = self.join_latched(st, ids, apply)?;
        let wal = &self.core().wal;
        // Step 8.
        wal.wait_durable(seq)?;
        // Step 9.
        debug_assert!(wal.published() >= committed.commit_ts);
        Ok(committed)
    }

    /// [`Engine::commit_latched`] up to step 7, the release of the latch.
    /// Returns what is committed once the group, whose number it returns
    /// too, is durable.
    fn join_latched(
        &self,
        mut st: CommitLatch<'_>,
        ids: Ids,
        apply: impl FnOnce(&Store<'_>, &mut WriteState, &Wal, u64) -> Result<Vec<Tree>>,
    ) -> Result<(Committed, u64)> {
        let core = self.core();
        let store = core.store();
        // Step 3.
        let commit_ts = st.log_ref().counters.commit_ts + 1;
        // Steps 4 to 6.
        let trees = apply(&store, &mut st, &core.wal, commit_ts)?;
        #[cfg(test)]
        crate::storage::wal::TestPoints::run(&core.wal.points.after_apply);
        // Step 7.
        let log = st.log();
        log.counters = Counters {
            commit_ts,
            next_element_id: log.counters.next_element_id.max(ids.next_element_id),
            next_catalog_id: log.counters.next_catalog_id.max(ids.next_catalog_id),
            next_token_id: log.counters.next_token_id.max(ids.next_token_id),
        };
        let counters = log.counters;
        log.group.join(commit_ts, counters);
        let seq = log.group.seq();
        // Counted before the latch is released, so the writer's gather
        // window sees this commit in the group it closes.
        core.wal.note_join(seq);
        drop(st);
        Ok((Committed { commit_ts, trees }, seq))
    }

    /// Records the result of a finished commit attempt: a success counts
    /// towards the commit trigger of the checkpoints, a failure in
    /// `transaction.failed_commits`. `transaction.committed` and
    /// `transaction.commit_latency` are not recorded here: they describe
    /// user transactions, and the API records them (rmp #151, #153).
    pub(crate) fn note_commit_result<T>(&self, r: &Result<T>) {
        let core = self.core();
        match r {
            Ok(_) => core.checkpoints.note_commit(),
            Err(_) => core.sink.counter(FAILED_COMMITS, 1),
        }
    }

    /// Commits transaction `tx` (TS-16 steps 1 to 9; step 10, the release
    /// of its locks, is the caller's, after this returns). Returns its
    /// commit timestamp, or `None` for a read-only transaction.
    ///
    /// # Errors
    ///
    /// [`Error::Serialization`] (step 4); ENOSPC or [`Error::MemoryLimit`],
    /// with nothing applied and the database usable;
    /// [`Error::CommitUnknown`], with the database unusable, if the commit
    /// may be stored all the same; any other error with the database
    /// unusable and the commit not stored.
    pub(crate) fn commit_transaction(&self, tx: &mut Transaction) -> Result<Option<u64>> {
        self.commit_transaction_installing(tx, &[])
    }

    /// [`Engine::commit_transaction`] that also installs each bulk-built
    /// tree of `built` in step 6: a new tree, or, with `Some(old)`, into the
    /// existing tree `old` of the same identifier
    /// ([`Transaction::commit_installing`]; the fast initial load,
    /// [`crate::ops::bulk`]). With a tree to install, the caller holds an
    /// install step ([`Engine::install_step`]): this commit is not in a
    /// backup's WAL range (`storage::btree::bulk`).
    ///
    /// The commit takes the small path (TS-16) unless the write set spilled
    /// or the batch has more entries than one eighth of the pool's frames;
    /// then, and when the small path is refused memory again after a merge
    /// of the read set, it takes the large path ([`Engine::commit_large`]).
    ///
    /// # Errors
    ///
    /// As [`Engine::commit_transaction`]; [`Error::MemoryLimit`], with
    /// nothing applied, for a bulk install by a transaction whose write set
    /// spilled.
    pub(crate) fn commit_transaction_installing(
        &self,
        tx: &mut Transaction,
        built: &[(&Built<'_>, Option<Tree>)],
    ) -> Result<Option<u64>> {
        // Step 1.
        if tx.writes.is_empty() && tx.drops.is_empty() && tx.created.is_empty() && built.is_empty()
        {
            return Ok(None);
        }
        if tx.writes.spilled() && built.is_empty() {
            tx.release_write_set_memory()?;
        }
        let mut charge = tx
            .charge
            .take()
            .expect("an active transaction holds its charge");
        let r = if tx.writes.spilled() {
            if built.is_empty() {
                self.commit_large(tx)
            } else {
                // The commit that installs a tree applies its write set from
                // memory, which did not hold it.
                Err(Error::MemoryLimit {
                    requested: super::ws_quota(self.core().accountant.cap()),
                })
            }
        } else {
            let held = charge.bytes();
            let mut r = self.commit_small(tx, &mut charge, built);
            // A refusal left nothing applied: the read set merges its
            // intervals, the write set gets back what the attempt took of
            // its charge, and the small path runs once more (TS-15 Merging).
            if matches!(r, Err(Error::MemoryLimit { .. }))
                && !no_retry(self.core())
                && tx.merge_reads()
                && let Ok(c) = self.core().pool.reserve(held - charge.bytes())
            {
                charge.absorb(c);
                r = self.commit_small(tx, &mut charge, built);
            }
            match r {
                Ok(Some(ts)) => Ok(ts),
                Err(e @ Error::MemoryLimit { .. }) if no_retry(self.core()) => Err(e),
                Ok(None) | Err(Error::MemoryLimit { .. }) if built.is_empty() => {
                    self.commit_large(tx)
                }
                Ok(None) => unreachable!("the small path keeps a bulk install"),
                Err(e) => Err(e),
            }
        };
        tx.charge = Some(charge);
        self.note_commit_result(&r);
        r.map(Some)
    }

    /// The small path (TS-16 steps 2 to 9) with its pre-latch phase
    /// (TS-16 Pre-latch phase, design D8). Returns `None`, with nothing
    /// done, when the batch is too large for it and `built` is empty.
    fn commit_small(
        &self,
        tx: &Transaction,
        charge: &mut Reservation,
        built: &[(&Built<'_>, Option<Tree>)],
    ) -> Result<Option<u64>> {
        let core = self.core();
        core.health.check()?;
        let mvcc = &core.mvcc;
        // The pre-latch window: the write-key sets of every commit after
        // `p` stay registered until it ends (TS-15 Retention).
        let (window, p) = mvcc::begin_detached(
            &mvcc.serializable,
            core.wal.progress.published_ts(),
            Some(&|b| core.pool.reserve(b)),
        )?;
        let r = self.commit_small_from(tx, charge, built, p);
        mvcc.serializable.leave(window);
        r
    }

    fn commit_small_from(
        &self,
        tx: &Transaction,
        charge: &mut Reservation,
        built: &[(&Built<'_>, Option<Tree>)],
        p: u64,
    ) -> Result<Option<u64>> {
        let core = self.core();
        let store = core.store();
        let mvcc = &core.mvcc;
        let dir_keys: Vec<[u8; 8]> = tx.drops.iter().map(|t| t.id().to_be_bytes()).collect();
        // The pre-latch phase at read point `p`: index derivation, the
        // constraint checks, the statistics and degree changes. The reads
        // that no lock keeps stable, and every catalog and directory key
        // (the catalog version), are recorded for validation. A failure,
        // a constraint violation included, is left to the derivation under
        // the latch, which reads the latest committed state.
        // An ONLINE switch replays the side tree, whose records other commits
        // add without write keys: it is derived under the latch only.
        let pre = if tx.online.is_some() {
            None
        } else {
            let mut d = Derived::watched();
            d.watch(&core.pool, CATALOG_TREE, Interval::prefix(&[]))
                .and_then(|()| d.watch(&core.pool, DIRECTORY.id(), Interval::prefix(&[])))
                .and_then(|()| prepare(core, &store, tx, PLACEHOLDER_TS, d))
                .ok()
        };
        if let Some(pp) = &pre
            && built.is_empty()
            && tx.writes.len() + pp.derived.len() as u64 > core.accountant.cap() / PAGE_BYTES / 8
        {
            return Ok(None);
        }
        // Semantics-free: the leaves the batch changes are brought into
        // the pool before the latch (design D8 item 4).
        if let Some(pp) = &pre {
            prefetch(&store, tx, &pp.derived);
        }
        // Step 2, with placeholder stamps and drop entries: the estimate
        // counts key and value bytes only, and is not a bound (TS-05).
        let placeholder = vec![[0u8; 16]; tx.drops.len()];
        let garbage_placeholder: Vec<Vec<u8>> =
            dir_keys.iter().map(|k| garbage_key(1, 0, k)).collect();
        let mut estimate = batch_of(
            tx,
            1,
            &dir_keys,
            &placeholder,
            store.trees.garbage(),
            &garbage_placeholder,
        );
        if let Some(pp) = &pre {
            estimate.extend(pp.derived.writes.iter().map(|w| Write {
                tree: w.tree,
                key: &w.key,
                value: w.value.as_deref(),
                stamp: 1,
            }));
        }
        // A bulk build's pages stay owned by its record until this commit
        // installs the tree; if it fails, they are released when `built` is
        // dropped.
        let install: Vec<(Install, Option<Tree>)> = built
            .iter()
            .map(|(b, old)| (b.install_args(), *old))
            .collect();
        self.reserve_space(&store, &estimate, tx.created.len() + install.len())?;
        drop(estimate);
        #[cfg(test)]
        {
            let hook = core
                .prelatch_hook
                .lock()
                .unwrap_or_else(crate::sync::PoisonError::into_inner)
                .take();
            if let Some(h) = hook {
                h();
            }
        }
        // Step 3. The identifier counters are read under the latch: they
        // cover every identifier this transaction drew (TS-07). An ONLINE
        // switch draws none, and the build thread sets when it commits: if
        // it recorded the counters, identifiers that an aborted
        // transaction drew before it would be persisted or not depending on
        // the build's timing, and the identifiers drawn after a reopen with
        // them (rmp #243). It keeps the marks of the earlier commits.
        let st = store.lock();
        let ids = if tx.online.is_some() {
            Ids::default()
        } else {
            core.ids.current()
        };
        let mut pre = pre;
        let (committed, seq) = self.join_latched(st, ids, |store, st, wal, ts| {
            #[cfg(test)]
            let misses = crate::storage::counters::current().misses;
            // Step 4.
            if tx.isolation == Isolation::Serializable {
                mvcc.committed.validate(tx.snapshot, &tx.reads)?;
            }
            // The pre-latch reads, validated against the write keys of
            // every commit in `(p, ts)`: an overlap, a catalog or directory
            // key among them, makes the derivation run again here.
            let valid = pre.as_ref().is_some_and(|pp| {
                #[cfg(test)]
                if core
                    .skip_prelatch_validation
                    .load(crate::sync::atomic::Ordering::Relaxed)
                {
                    return true;
                }
                let watch = pp.derived.watch.as_ref().expect("a watched derivation");
                mvcc.committed.validate_watch(p, watch).is_ok()
            });
            let prepared = match pre.take() {
                Some(mut pp) if valid => {
                    pp.derived.restamp(ts);
                    pp
                }
                _ => {
                    #[cfg(test)]
                    core.rederived
                        .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
                    prepare(core, store, tx, ts, Derived::default())?
                }
            };
            // Under the latch, before the batch applies and `ts` is
            // published: the plan cache's catalog version (rmp #220).
            if prepared.effects.writes_catalog() {
                core.catalog.note_change(ts);
            }
            // TS-16 Batch: the derived entries join the batch, so their bytes
            // are reserved now, as a write-set entry's are when it is added,
            // and released when step 6 ends.
            let batch_bytes: u64 = prepared
                .derived
                .writes
                .iter()
                .map(|w| {
                    (w.key.len() + w.value.as_ref().map_or(0, Vec::len)) as u64
                        + super::WRITE_OVERHEAD
                })
                .sum();
            let _batch_charge = if batch_bytes > 0 {
                Some(core.pool.reserve(batch_bytes)?)
            } else {
                None
            };
            // Step 5.
            let mut keys: Vec<(u64, Box<[u8]>)> = tx
                .writes
                .mem_entries()
                .map(|(t, k, _)| (t.id(), k.into()))
                .collect();
            keys.extend(dir_keys.iter().map(|k| (DIRECTORY.id(), k[..].into())));
            // A bulk install changes its tree's directory entry: a write key,
            // so a pre-latch derivation that read the directory runs again.
            keys.extend(
                install
                    .iter()
                    .map(|(i, _)| (DIRECTORY.id(), i.id.to_be_bytes()[..].into())),
            );
            let own: u64 = keys.iter().map(|(_, k)| WriteKeys::charge_of(k)).sum();
            let more: u64 = prepared
                .derived
                .keys
                .iter()
                .map(|(_, k)| WriteKeys::charge_of(k))
                .sum();
            let mut key_charge = charge.split(own.min(charge.bytes()));
            if more > 0 {
                // Reserved now: the write set did not hold these keys. The
                // pool evicts before it refuses (TS-08), as for
                // `batch_bytes` above.
                let extra = core.pool.reserve(more)?;
                key_charge.absorb(extra);
            }
            keys.extend(prepared.derived.keys.iter().cloned());
            if tx.online.is_some() || tx.populating {
                // An index's ONLINE switch or POPULATING definition: checked
                // by pre-latch validation only (`Committed::register_switch`,
                // rmp #141, #161).
                mvcc.committed
                    .register_switch(ts, WriteKeys::new(keys), key_charge);
            } else {
                // The definition keys of dropped indexes: checked by
                // pre-latch validation only (rmp #169); every other key,
                // the dropped trees' directory keys included, as usual.
                let (dropped, keys): (Vec<_>, Vec<_>) = keys.into_iter().partition(|(t, k)| {
                    *t == CATALOG_TREE && tx.dropped_definitions.iter().any(|d| **d == **k)
                });
                if !dropped.is_empty() {
                    let c: u64 = dropped.iter().map(|(_, k)| WriteKeys::charge_of(k)).sum();
                    let c = key_charge.split(c.min(key_charge.bytes()));
                    mvcc.committed
                        .register_switch(ts, WriteKeys::new(dropped), c);
                }
                mvcc.committed.register(
                    ts,
                    WriteKeys::new(keys),
                    key_charge,
                    core.accountant.cap(),
                );
            }
            // Step 6.
            let r = self.apply_transaction(store, st, wal, tx, ts, &dir_keys, prepared, &install);
            if r.is_err() {
                mvcc.committed.withdraw(ts);
            }
            #[cfg(test)]
            core.latched_misses.store(
                crate::storage::counters::current().misses - misses,
                crate::sync::atomic::Ordering::Relaxed,
            );
            r.map(|()| Vec::new())
        })?;
        // Step 8.
        let wal = &core.wal;
        wal.wait_durable(seq).map_err(|e| wal.outcome(seq, e))?;
        // Step 9.
        debug_assert!(wal.published() >= committed.commit_ts);
        Ok(Some(committed.commit_ts))
    }

    /// TS-16 step 6 of transaction `tx` at `ts`, under the latch: applies
    /// the stamped batch, which keeps a version entry of each entry a put
    /// replaces (TS-06 Version entries) and writes the garbage entry of
    /// each delete stamp and dropped tree (TS-14 Garbage tree), then
    /// publishes the commit's catalog and statistics changes. Undone on
    /// failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "the latched state and the transaction's batch"
    )]
    fn apply_transaction(
        &self,
        store: &Store<'_>,
        st: &mut WriteState,
        wal: &Wal,
        tx: &Transaction,
        ts: u64,
        dir_keys: &[[u8; 8]],
        prepared: Prepared<'_>,
        install: &[(Install, Option<Tree>)],
    ) -> Result<()> {
        let core = self.core();
        let mvcc = &core.mvcc;
        let Prepared { derived, effects } = prepared;
        let garbage_keys: Vec<Vec<u8>> = dir_keys.iter().map(|k| garbage_key(ts, 0, k)).collect();
        let dir_values: Vec<[u8; 16]> = tx
            .drops
            .iter()
            .map(|t| dropped_directory_entry(t.root(), ts))
            .collect();
        // The `STATS_DELTA` records of the commit's statistics changes
        // (TS-17), which the batch logs before its page records, so that an
        // undo gives them back with it.
        let stats_items = effects.stats_records();
        let stats_records: Vec<Encoded<'_>> = stats_items
            .iter()
            .map(|items| Encoded::stats_delta(false, ts, items))
            .collect();
        // Leaves this batch rewrites drop the stamps every snapshot sees
        // (TS-14).
        let horizon = super::mvcc::horizon(&mvcc.snapshots, core.wal.progress.published_ts());
        st.set_freeze_horizon(horizon);
        let mut batch = batch_of(
            tx,
            ts,
            dir_keys,
            &dir_values,
            store.trees.garbage(),
            &garbage_keys,
        );
        batch.extend(derived.writes.iter().map(|w| Write {
            tree: w.tree,
            key: &w.key,
            value: w.value.as_deref(),
            stamp: w.stamp,
        }));
        // A fast initial load's trees are hidden from older snapshots before
        // the batch changes a page (TS-26 step 6, Catalog version;
        // `catalog::Loaded::mark`).
        let marks = core.catalog.loaded.mark(&tx.loaded_trees, ts);
        let r = store
            .apply_batch_installing(st, Some(wal), &batch, &tx.created, install, &stats_records)
            .map(drop);
        st.set_freeze_horizon(0);
        if let Err(e) = r {
            core.catalog.loaded.restore(marks);
            return Err(e);
        }
        effects.publish(core);
        Ok(())
    }

    /// The large path (TS-16 Large path, design D2) of transaction `tx`:
    ///
    /// - L1. Outside the latch, the reserve of unused pages is made to cover
    ///   the TS-05 estimate of the write set (not a bound; each internal
    ///   batch of L5 first ensures its proven bound,
    ///   [`Store::logical_bound`]).
    /// - L2. Commit latch, `commit_ts`, read-set validation.
    /// - L3. Derivation under the latch, into a spill map.
    /// - L4. The open group is made durable and empty; the commit's
    ///   `STATS_DELTA`, `L_TREE`, `L_PUT` and `L_DEL` records fill the next
    ///   group, whose `COMMIT` record is flagged large; its sync is the
    ///   commit point (FR-REC-001). Publication of its timestamp is held.
    /// - L5. Apply in key order, in internal batches of at most
    ///   [`LARGE_BATCH`] writes, each joining the open group, which is made
    ///   durable every [`GROUP_FLUSH`] bytes so the pages it dirtied become
    ///   evictable (TS-08 WAL before data).
    /// - L6. `L_DONE`; the write keys as one summary per tree; the catalog
    ///   and statistics changes; publication; release of the latch.
    ///
    /// Other writers wait for the whole commit; readers never wait. After
    /// L4's sync, any failure sets the unusable latch, and the next open
    /// applies the commit again from its logical records ([`reapply`]).
    ///
    /// # Errors
    ///
    /// Before its `COMMIT` record is written, as
    /// [`Engine::commit_transaction`], with nothing applied; from then on
    /// [`Error::CommitUnknown`], with the database unusable.
    fn commit_large(&self, tx: &mut Transaction) -> Result<u64> {
        let core = self.core();
        core.health.check()?;
        let store = core.store();
        // L1.
        let estimate = tx.merging(|tx| large_estimate(core, &store, tx))?;
        if reserving(core) {
            core.data.ensure(estimate)?;
        }
        // L2.
        let mut st = store.lock();
        let ts = st.log_ref().counters.commit_ts + 1;
        if tx.isolation == Isolation::Serializable {
            core.mvcc.committed.validate(tx.snapshot, &tx.reads)?;
        }
        // The read set is not used after its validation: its memory goes
        // back before the derivation and the apply's reserve (rmp #135).
        // Later committers validate their reads against this commit's
        // write keys, never against its reads (backward validation, Kung
        // and Robinson, ACM TODS 6(2), 1981); a failed commit ends the
        // transaction, so no later validation sees the emptied set.
        tx.reads = super::conflict::ReadSet::default();
        let tx = &*tx;
        // L3.
        let mut d = Derived::spilling(
            &core.pool,
            self.spill_dir(super::WS_KIND),
            super::ws_quota(core.accountant.cap()),
            ts,
        );
        prepare_into(core, &store, tx, ts, &mut d)?;
        let effects = Effects::of(core, tx, &d.stats)?;
        if effects.writes_catalog() {
            core.catalog.note_change(ts);
        }
        let mut ranges = d
            .spill
            .as_ref()
            .expect("a spilling derivation")
            .ranges
            .clone();
        // The summaries' charge, at most two keys per tree written, before
        // the commit point.
        let trees = tx.writes.written_trees().count() + ranges.len() + 2;
        let mut summary_charge = core
            .pool
            .reserve(trees as u64 * 2 * WriteKeys::charge_of(&[0u8; MAX_KEY + 8]))?;
        // The write set's and the derived writes' cursors, one at a time,
        // in L4 and L5: reserved before the commit point, since a refusal
        // after it would leave the database unusable (rmp #130).
        let derived = d.spill.as_ref().map_or(0, |s| s.cursor_bytes());
        let cursors = core.pool.reserve(tx.writes.cursor_bytes().max(derived))?;
        // The page copies and the frames of one internal batch of L5,
        // reserved before the commit point for the same reason
        // (`apply_reserve`).
        let reserved = apply_reserve(core, &store, tx, &d, ts)?;
        let limits = (reserved.copy_pages, reserved.frame_pages);
        // From here, other threads' pins never take the frames the apply
        // needs (rmp #137); pins they hold now are waited for, or the
        // commit fails here, before its commit point.
        core.pool
            .set_frame_credit(reserved.frames, reserved.frame_pages)?;
        st.set_copy_reserve(Some(reserved.copies));
        // L4.
        let logged = self.log_large(&mut st, tx, &d, ts, &effects, &mut ranges);
        if let Err(e) = logged {
            st.set_copy_reserve(None);
            core.pool.clear_frame_credit();
            return Err(e);
        }
        // L5 and `L_DONE`.
        let r = self
            .apply_large(&mut st, tx, &d, ts, limits)
            .and_then(|()| {
                crash!(core, LargeCrash::BeforeDone)?;
                append(&core.wal, &mut st.log().group, &Encoded::l_done(ts))?;
                st.log().group.join_batch();
                // The last internal batches' pages become evictable, and the
                // next open finds `L_DONE` (TS-08 WAL before data).
                core.wal.write_open_group(&mut st.log().group)
            });
        drop(cursors);
        st.set_copy_reserve(None);
        core.pool.clear_frame_credit();
        if let Err(e) = r {
            return Err(Error::CommitUnknown(Box::new(core.health.fail(e))));
        }
        // L6.
        let exact = super::conflict::Committed::ranges_charge(&ranges).min(summary_charge.bytes());
        let charge = summary_charge.split(exact);
        drop(summary_charge);
        core.mvcc.committed.register_ranges(ts, &ranges, charge);
        effects.publish(core);
        core.wal.progress.publish_held(ts);
        drop(st);
        #[cfg(test)]
        core.large_commits
            .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
        Ok(ts)
    }

    /// L4 of [`Engine::commit_large`]: logs the commit's records in a group
    /// of their own and makes it durable, widening `ranges` with the write
    /// set's and the drops' keys; its cursors use the memory the caller reserved.
    fn log_large(
        &self,
        st: &mut CommitLatch<'_>,
        tx: &Transaction,
        d: &Derived<'_>,
        ts: u64,
        effects: &Effects,
        ranges: &mut BTreeMap<u64, (Vec<u8>, Vec<u8>)>,
    ) -> Result<()> {
        let core = self.core();
        let wal = &core.wal;
        // Every earlier group durable and the open group empty: this
        // group holds this commit's records only, from its first frame.
        wal.write_open_group(&mut st.log().group)?;
        let mark = st.log().group.mark();
        let r = (|| -> Result<()> {
            let group = &mut st.log().group;
            for items in effects.stats_records() {
                append(wal, group, &Encoded::stats_delta(false, ts, &items))?;
            }
            for t in &tx.created {
                let keys = u8::from(t.keys == Keys::Fields);
                append(wal, group, &Encoded::l_tree(t.id, keys))?;
            }
            let mut c = tx.writes.cursor_all_uncharged()?;
            while let Some((tree, key, value)) = c.next()? {
                widen(ranges, tree, key);
                append_op(wal, group, tree, key, value, ts)?;
            }
            drop(c);
            let garbage = core.store().trees.garbage();
            for t in &tx.drops {
                let k = t.id().to_be_bytes();
                widen(ranges, DIRECTORY.id(), &k);
                let v = dropped_directory_entry(t.root(), ts);
                append_op(wal, group, DIRECTORY.id(), &k, Some(&v), 0)?;
                if let Some(g) = garbage {
                    append_op(wal, group, g.id(), &garbage_key(ts, 0, &k), Some(&[]), 0)?;
                }
            }
            let s = d.spill.as_ref().expect("a spilling derivation");
            let mut c = s.cursor_uncharged()?;
            while let Some((tree, key, value, stamp)) = c.next()? {
                append_op(wal, group, tree.id(), key, value, stamp)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            st.log().group.rollback(mark);
            return Err(e);
        }
        st.log().group.end_batch();
        let ids = core.ids.current();
        let log = st.log();
        log.counters = Counters {
            commit_ts: ts,
            next_element_id: log.counters.next_element_id.max(ids.next_element_id),
            next_catalog_id: log.counters.next_catalog_id.max(ids.next_catalog_id),
            next_token_id: log.counters.next_token_id.max(ids.next_token_id),
        };
        let counters = log.counters;
        log.group.join(ts, counters);
        log.group.mark_large();
        let seq = log.group.seq();
        // From here the group cannot be withdrawn: a failure leaves the
        // database unusable, so that no writer closes it.
        let r = crash!(core, LargeCrash::BeforeSync).and_then(|()| {
            wal.progress.hold(ts);
            wal.write_open_group(&mut st.log().group)
        });
        // The commit point (FR-REC-001).
        r.and_then(|()| crash!(core, LargeCrash::AfterSync))
            .map_err(|e| wal.outcome(seq, core.health.fail(e)))
    }

    /// L5 of [`Engine::commit_large`]: applies the write set, the drops and
    /// the derived writes in internal batches, with cursors whose memory the
    /// caller reserved.
    fn apply_large(
        &self,
        st: &mut CommitLatch<'_>,
        tx: &Transaction,
        d: &Derived<'_>,
        ts: u64,
        (copy_pages, frame_pages): (u64, u64),
    ) -> Result<()> {
        let core = self.core();
        let mut b = LogicalBatches::new(tx.created.clone(), ts);
        b.limits = Some((copy_pages, frame_pages));
        let mut c = tx.writes.cursor_all_uncharged()?;
        while let Some((id, key, value)) = c.next()? {
            let tree = tx
                .writes
                .tree(id)
                .ok_or_else(|| Error::Corruption("a write-set tree without a handle".into()))?;
            b.push(core, st, tree, key, value, ts)?;
        }
        drop(c);
        let garbage = core.store().trees.garbage();
        for t in &tx.drops {
            let k = t.id().to_be_bytes();
            b.push(
                core,
                st,
                DIRECTORY,
                &k,
                Some(&dropped_directory_entry(t.root(), ts)),
                0,
            )?;
            if let Some(g) = garbage {
                b.push(core, st, g, &garbage_key(ts, 0, &k), Some(&[]), 0)?;
            }
        }
        let s = d.spill.as_ref().expect("a spilling derivation");
        let mut c = s.cursor_uncharged()?;
        while let Some((tree, key, value, stamp)) = c.next()? {
            b.push(core, st, tree, key, value, stamp)?;
        }
        drop(c);
        b.flush(core, st)?;
        #[cfg(test)]
        core.large_batches
            .store(b.batches, crate::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// Writes of a large commit's internal batch (TS-16 Large path, L5): small
/// enough that the proven bound of the pages a batch takes stays a few
/// MiB ([`Store::logical_bound`]).
pub(crate) const LARGE_BATCH: usize = 16;

/// Record bytes after which a large commit makes the open group durable
/// (design D2: 1 MiB).
pub(crate) const GROUP_FLUSH: u64 = 1 << 20;

/// Tests only: where a large commit fails as a crash would stop it
/// ([`crate::storage::engine::Core::large_crash`]).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LargeCrash {
    /// After the logical records, before the commit group's sync.
    BeforeSync,
    /// After the commit group's sync, before any page changes.
    AfterSync,
    /// After this many internal batches of the apply.
    Apply(u64),
    /// After the apply, before `L_DONE`.
    BeforeDone,
}

#[cfg(test)]
thread_local! {
    /// Tests only: the re-apply at open fails, as a crash would stop it,
    /// after this many internal batches.
    pub(crate) static REAPPLY_CRASH: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

/// Fails with an injected I/O error, setting the unusable latch, when a
/// test asked a large commit to stop at `at`.
#[cfg(test)]
fn crash_point(core: &crate::storage::engine::Core, at: LargeCrash) -> Result<()> {
    let hit = *core
        .large_crash
        .lock()
        .unwrap_or_else(crate::sync::PoisonError::into_inner)
        == Some(at);
    if hit {
        return Err(core.health.fail(Error::Io(std::io::Error::other(
            "a crash injected into a large commit",
        ))));
    }
    Ok(())
}

/// Whether a test asked a small-path memory refusal not to be retried on
/// the large path ([`crate::storage::engine::Core::no_large_retry`]).
fn no_retry(core: &crate::storage::engine::Core) -> bool {
    #[cfg(test)]
    let r = core
        .no_large_retry
        .load(crate::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let r = {
        let _ = core;
        false
    };
    r
}

/// Whether commits make the reserve of unused pages cover their estimates
/// and bounds (always, except in tests that need an overrun).
fn reserving(core: &crate::storage::engine::Core) -> bool {
    #[cfg(test)]
    let r = !core
        .skip_reserve
        .load(crate::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let r = {
        let _ = core;
        true
    };
    r
}

/// Appends `rec` to the open group, making room first.
fn append(wal: &Wal, group: &mut OpenGroup, rec: &Encoded<'_>) -> Result<()> {
    wal.make_room(group, rec.len())?;
    group.append(rec);
    Ok(())
}

/// Appends the logical record of a put (`value` `Some`) or delete of `key`
/// in `tree` with `stamp`: a value longer than one record allows goes in
/// consecutive parts.
fn append_op(
    wal: &Wal,
    group: &mut OpenGroup,
    tree: u64,
    key: &[u8],
    value: Option<&[u8]>,
    stamp: u64,
) -> Result<()> {
    let Some(v) = value else {
        return append(wal, group, &Encoded::l_del(tree, stamp, key));
    };
    let total =
        u32::try_from(v.len()).map_err(|_| Error::InvalidArgument("a value of 4 GiB or more"))?;
    let room = record::MAX_RECORD - record::L_PUT_HEAD - key.len();
    if v.is_empty() {
        return append(wal, group, &Encoded::l_put(tree, stamp, key, 0, 0, &[]));
    }
    for (i, part) in v.chunks(room).enumerate() {
        let offset = (i * room) as u32;
        append(
            wal,
            group,
            &Encoded::l_put(tree, stamp, key, total, offset, part),
        )?;
    }
    Ok(())
}

/// Widens the key range of `tree` in `ranges` to `key`.
fn widen(ranges: &mut BTreeMap<u64, (Vec<u8>, Vec<u8>)>, tree: u64, key: &[u8]) {
    let r = ranges
        .entry(tree)
        .or_insert_with(|| (key.to_vec(), key.to_vec()));
    if key < r.0.as_slice() {
        r.0 = key.to_vec();
    }
    if key > r.1.as_slice() {
        r.1 = key.to_vec();
    }
}

/// A write of a large commit's internal batch: tree, key, value (`None`
/// for a delete) and stamp.
type LogicalOp = (Tree, Vec<u8>, Option<Vec<u8>>, u64);

/// The internal batches of a large commit's apply, or of its re-apply at
/// open (TS-16 Large path, L5).
struct LogicalBatches {
    /// Trees still to create, by the first batch.
    creates: Vec<NewTree>,
    /// The trees created, by identifier.
    created: HashMap<u64, Tree>,
    ops: Vec<LogicalOp>,
    ts: u64,
    batches: u64,
    /// The page copies and the frames reserved for one batch, if the
    /// caller reserved them ([`apply_reserve`]): a batch whose copy or
    /// frame bound passes them is split, down to one write, whose bounds
    /// never do (rmp #130, #135); a batch refused memory is tried once more
    /// after the open group is made durable.
    limits: Option<(u64, u64)>,
}

impl LogicalBatches {
    fn new(creates: Vec<NewTree>, ts: u64) -> LogicalBatches {
        LogicalBatches {
            creates,
            created: HashMap::new(),
            ops: Vec::with_capacity(LARGE_BATCH),
            ts,
            batches: 0,
            limits: None,
        }
    }

    fn push(
        &mut self,
        core: &crate::storage::engine::Core,
        st: &mut CommitLatch<'_>,
        tree: Tree,
        key: &[u8],
        value: Option<&[u8]>,
        stamp: u64,
    ) -> Result<()> {
        let tree = match self.created.get(&tree.id()) {
            Some(t) if tree.is_pending() => *t,
            _ => tree,
        };
        self.ops
            .push((tree, key.to_vec(), value.map(<[u8]>::to_vec), stamp));
        if self.ops.len() >= LARGE_BATCH {
            self.flush(core, st)?;
        }
        Ok(())
    }

    /// Applies the writes gathered as internal batches: one, unless its
    /// page copies could pass the reserved ones.
    fn flush(
        &mut self,
        core: &crate::storage::engine::Core,
        st: &mut CommitLatch<'_>,
    ) -> Result<()> {
        if self.ops.is_empty() && self.creates.is_empty() {
            return Ok(());
        }
        let ops = std::mem::take(&mut self.ops);
        let creates = std::mem::take(&mut self.creates);
        self.apply(core, st, &ops, &creates)?;
        self.ops = ops;
        self.ops.clear();
        Ok(())
    }

    /// Applies `ops`, creating `creates` first, as one internal batch after
    /// making the reserve of unused pages cover its bound; or, if its copy
    /// or frame bound passes the reserved ones, as two halves, each the
    /// same way.
    fn apply(
        &mut self,
        core: &crate::storage::engine::Core,
        st: &mut CommitLatch<'_>,
        ops: &[LogicalOp],
        creates: &[NewTree],
    ) -> Result<()> {
        let store = core.store();
        let writes: Vec<Write<'_>> = ops
            .iter()
            .map(|(tree, key, value, stamp)| Write {
                tree: *tree,
                key,
                value: value.as_deref(),
                stamp: *stamp,
            })
            .collect();
        let reserved = self.limits.is_some();
        if let Some((copies, frames)) = self.limits
            && ops.len() > 1
        {
            let b = retrying(reserved, core, st, |_| {
                store.batch_bounds(&writes, creates.len())
            })?;
            if b.copies > copies || b.frames > frames {
                // Its page copies or frames could pass the reserved ones.
                drop(writes);
                let (first, second) = ops.split_at(ops.len() / 2);
                self.apply(core, st, first, creates)?;
                return self.apply(core, st, second, &[]);
            }
        }
        let ts = self.ts;
        let trees = retrying(reserved, core, st, |st| {
            if reserving(core) {
                core.data
                    .ensure(store.logical_bound(&writes, creates.len())?)?;
            }
            // Below `ts`, which a re-apply finds published: the stamps of
            // this commit's writes are how the next re-apply knows them
            // applied (`Store::apply_logical`), so none may be frozen
            // before `L_DONE` (rmp #378).
            let horizon =
                super::mvcc::horizon(&core.mvcc.snapshots, core.wal.progress.published_ts());
            st.set_freeze_horizon(horizon.min(ts - 1));
            let r = store.apply_logical(st, Some(&core.wal), creates, &writes, ts);
            st.set_freeze_horizon(0);
            r
        })?;
        drop(writes);
        for t in trees {
            self.created.insert(t.id(), t);
        }
        let log = st.log();
        log.group.join_batch();
        self.batches += 1;
        crash!(core, LargeCrash::Apply(self.batches))?;
        #[cfg(test)]
        if REAPPLY_CRASH.with(std::cell::Cell::get) == Some(self.batches) {
            return Err(core.health.fail(Error::Io(std::io::Error::other(
                "a crash injected into a re-apply",
            ))));
        }
        let log = st.log();
        if log.group.end() - log.group.start() >= GROUP_FLUSH {
            core.wal.write_open_group(&mut log.group)?;
        }
        Ok(())
    }
}

/// Runs `f`, a step of a large commit's apply that reads or changes pages
/// (its heights, or its batch, which an error undoes). If `reserved` and
/// the pool refuses it memory, the open group is made durable, so that
/// every frame the earlier batches dirtied becomes evictable, and `f` runs
/// once more; within the reserved frames it then cannot be refused for its
/// own pages (rmp #135). This is the WAL force of PostgreSQL's eviction of
/// a dirty buffer (`FlushBuffer`, R-PG @ `71e406c`
/// `src/backend/storage/buffer/bufmgr.c:4575-4593`), done by the commit
/// latch holder, who alone owns the open group.
///
/// # Errors
///
/// The error of the last run of `f`; errors of making the group durable.
fn retrying<T>(
    reserved: bool,
    core: &crate::storage::engine::Core,
    st: &mut CommitLatch<'_>,
    mut f: impl FnMut(&mut CommitLatch<'_>) -> Result<T>,
) -> Result<T> {
    match f(st) {
        Err(Error::MemoryLimit { .. }) if reserved => {
            #[cfg(test)]
            core.large_retries
                .fetch_add(1, crate::sync::atomic::Ordering::Relaxed);
            core.wal.write_open_group(&mut st.log().group)?;
            f(st)
        }
        r => r,
    }
}

/// What [`apply_reserve`] reserved.
struct Reserved {
    /// The page copies of one internal batch.
    copies: Reservation,
    copy_pages: u64,
    /// The frame credit: the frames of one internal batch and the pool's
    /// [`SYSTEM_PINS`] beyond the pool's floor.
    frames: Reservation,
    /// The frames of one internal batch.
    frame_pages: u64,
}

/// The page copies and frames one internal batch of a large commit's
/// apply may take, reserved from the pool before the commit point (rmp
/// #130, #135): [`copy_cap`] and [`frame_cap`] of one write, in trees no
/// higher than [`Store::height_bound`] of the whole commit's leaf changes
/// (heights measured now, under the commit latch, plus the root splits
/// those changes can make), with the transaction's tree creations and the
/// longest value it writes. The frames beyond the pool's floor, which the
/// pool always keeps, and the [`SYSTEM_PINS`] the pool's own threads may
/// hold meanwhile, form the committing thread's frame credit
/// ([`crate::storage::pool::Pool::set_frame_credit`]), beside which other
/// threads' pins are admitted only while they leave it whole (rmp #137).
/// A batch whose bounds pass them is split (`LogicalBatches::apply`), so
/// the apply never asks the pool for a copy, and never lacks a frame once
/// the earlier batches' frames are evictable ([`retrying`]).
///
/// PostgreSQL acquires what a critical section needs before it, because
/// any error inside is a PANIC (R-PG @ `71e406c`
/// `src/backend/access/transam/README:438-446`); InnoDB sizes the reserve
/// of a B-tree operation from the tree's current height
/// (`fsp_reserve_free_extents`, MySQL `storage/innobase/fsp/fsp0fsp.cc`,
/// GPL: studied, not copied).
///
/// # Errors
///
/// [`Error::MemoryLimit`] (51N72) when the pool cannot give them; errors
/// of the cursors and of the height reads.
fn apply_reserve(
    core: &crate::storage::engine::Core,
    store: &Store<'_>,
    tx: &Transaction,
    d: &Derived<'_>,
    ts: u64,
) -> Result<Reserved> {
    #[cfg(test)]
    let free = core.accountant.cap() - core.accountant.used();
    let garbage = store.trees.garbage();
    let mut changes = LeafChanges::default();
    changes.add_creates(tx.created.len() as u64);
    // The writes of L5, in the same form (`Engine::apply_large`).
    let mut c = tx.writes.cursor_all_uncharged()?;
    while let Some((id, key, value)) = c.next()? {
        let tree = tx
            .writes
            .tree(id)
            .ok_or_else(|| Error::Corruption("a write-set tree without a handle".into()))?;
        let w = Write {
            tree,
            key,
            value,
            stamp: ts,
        };
        changes.add(&w, garbage);
    }
    drop(c);
    for t in &tx.drops {
        let k = t.id().to_be_bytes();
        let v = dropped_directory_entry(t.root(), ts);
        let w = Write {
            tree: DIRECTORY,
            key: &k,
            value: Some(&v),
            stamp: 0,
        };
        changes.add(&w, garbage);
        if let Some(g) = garbage {
            let gk = garbage_key(ts, 0, &k);
            let w = Write {
                tree: g,
                key: &gk,
                value: Some(&[]),
                stamp: 0,
            };
            changes.add(&w, garbage);
        }
    }
    let s = d.spill.as_ref().expect("a spilling derivation");
    let mut c = s.cursor_uncharged()?;
    while let Some((tree, key, value, stamp)) = c.next()? {
        let w = Write {
            tree,
            key,
            value,
            stamp,
        };
        changes.add(&w, garbage);
    }
    drop(c);
    let height = store.height_bound(&changes)?;
    let longest = tx.writes.longest().max(s.longest());
    let creates = tx.created.len() as u64;
    let copy_pages = copy_cap(height, creates, longest);
    let frame_pages = frame_cap(height, creates, longest);
    let copies = core.pool.reserve(copy_pages * PAGE_BYTES)?;
    let credit = (frame_pages + SYSTEM_PINS).saturating_sub(core.pool.floor_frames());
    let frames = core.pool.reserve(credit * PAGE_BYTES)?;
    #[cfg(test)]
    {
        *core
            .last_reserve
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner) =
            Some((height, copy_pages, frame_pages, free));
    }
    Ok(Reserved {
        copies,
        copy_pages,
        frames,
        frame_pages,
    })
}

/// Re-applies the large commit `l` that a crash interrupted after its
/// commit point (TS-13, TS-16 Large path), at open, before the catalog is
/// read: its logical records, in log order, in internal batches, each
/// write only if its effect is absent ([`Store::apply_logical`]); then its
/// `L_DONE`, made durable. Applied twice, it changes nothing the second
/// time.
///
/// # Errors
///
/// As [`crate::storage::recovery::logical_records`]; errors of the apply,
/// which set the unusable latch.
pub(crate) fn reapply(core: &crate::storage::engine::Core, l: LargeCommit) -> Result<()> {
    let store = core.store();
    let mut st = store.lock();
    let mut b = LogicalBatches::new(Vec::new(), l.ts);
    let mut handles: HashMap<u64, Tree> = HashMap::new();
    let r = crate::storage::recovery::logical_records(core, l, |rec| match rec {
        Logical::Tree { id, keys } => {
            b.creates.push(NewTree {
                id,
                keys: if keys == 1 {
                    Keys::Fields
                } else {
                    Keys::Prefix
                },
            });
            Ok(())
        }
        Logical::Op {
            tree,
            key,
            value,
            stamp,
        } => {
            let t = match handles.get(&tree) {
                Some(t) => *t,
                None => {
                    let t = match store.tree(tree)? {
                        Some(t) => t,
                        // Created by this commit, not yet by the re-apply.
                        None => Tree::pending(tree),
                    };
                    if !t.is_pending() {
                        handles.insert(tree, t);
                    }
                    t
                }
            };
            b.push(core, &mut st, t, key, value, stamp)
        }
    })
    .and_then(|()| b.flush(core, &mut st))
    .and_then(|()| {
        #[cfg(test)]
        core.large_batches
            .store(b.batches, crate::sync::atomic::Ordering::Relaxed);
        // Tests only: `u64::MAX` stops a whole re-apply before its `L_DONE`,
        // so the next open applies the commit a second time.
        #[cfg(test)]
        if REAPPLY_CRASH.with(std::cell::Cell::get) == Some(u64::MAX) {
            return Err(Error::Io(std::io::Error::other(
                "a crash injected into a re-apply before L_DONE",
            )));
        }
        append(&core.wal, &mut st.log().group, &Encoded::l_done(l.ts))?;
        st.log().group.join_batch();
        core.wal.write_open_group(&mut st.log().group)
    });
    r.map_err(|e| core.health.fail(e))
}

/// The output of a commit's derivation (TS-16 Pre-latch phase): the
/// derived writes and the catalog and statistics changes.
struct Prepared<'p> {
    derived: Derived<'p>,
    effects: Effects,
}

/// Derives `tx`'s index, constraint, statistics and degree changes at `ts`
/// into `d`.
fn prepare_into(
    core: &crate::storage::engine::Core,
    store: &Store<'_>,
    tx: &Transaction,
    ts: u64,
    d: &mut Derived<'_>,
) -> Result<()> {
    crate::index::derive(core, store, tx, ts, d)?;
    crate::storage::graph::derive(core, store, tx, ts, d)
}

/// [`prepare_into`] and the effects of the commit.
fn prepare<'p>(
    core: &crate::storage::engine::Core,
    store: &Store<'_>,
    tx: &Transaction,
    ts: u64,
    mut d: Derived<'p>,
) -> Result<Prepared<'p>> {
    prepare_into(core, store, tx, ts, &mut d)?;
    let effects = Effects::of(core, tx, &d.stats)?;
    Ok(Prepared {
        derived: d,
        effects,
    })
}

/// Reads the leaf of every key the small path's batch changes, so that
/// the apply under the latch finds them in the pool (design D8 item 4).
/// Semantics-free: a failed read is met again by the apply.
fn prefetch(store: &Store<'_>, tx: &Transaction, d: &Derived<'_>) {
    for (t, k, _) in tx.writes.mem_entries() {
        if !t.is_pending() {
            let _ = store.get_stamps(t, k);
        }
    }
    for w in &d.writes {
        if !w.tree.is_pending() {
            let _ = store.get_stamps(w.tree, &w.key);
        }
    }
    // The garbage entries of the batch's delete stamps, version entries'
    // included, start with the commit timestamp, above every key the tree
    // holds: they go to its rightmost leaf.
    if let Some(g) = store.trees.garbage() {
        let _ = store.get_stamps(g, &garbage_key(PLACEHOLDER_TS, u64::MAX, &[0xFF; 8]));
    }
}

/// L1 of the large path: the TS-05 estimate of `tx`'s write set and tree
/// changes, from one pass over the write set.
fn large_estimate(
    core: &crate::storage::engine::Core,
    store: &Store<'_>,
    tx: &Transaction,
) -> Result<u64> {
    let mut trees: Vec<Tree> = Vec::new();
    let mut deleted: Vec<Tree> = Vec::new();
    let (mut bytes, mut deletes) = (0u64, 0u64);
    let mut c = tx.writes.cursor_all(&core.pool)?;
    while let Some((id, key, value)) = c.next()? {
        let Some(t) = tx.writes.tree(id) else {
            continue;
        };
        if !t.is_pending() && trees.last() != Some(&t) {
            trees.push(t);
        }
        // The garbage entry a stamped write can add (TS-14).
        bytes += (2 * key.len() + value.map_or(0, <[u8]>::len) + 8 + GARBAGE_PREFIX) as u64;
        if value.is_none() {
            deletes += 1;
            if deleted.last() != Some(&t) {
                deleted.push(t);
            }
        }
    }
    drop(c);
    if let Some(g) = store.trees.garbage() {
        trees.push(g);
    }
    if !tx.created.is_empty() || !tx.drops.is_empty() {
        trees.push(DIRECTORY);
    }
    bytes += 16 * (tx.created.len() + tx.drops.len()) as u64;
    trees.sort_unstable_by_key(|t| t.id());
    trees.dedup();
    deleted.retain(|t| !t.is_pending());
    store.estimate_parts(&trees, &deleted, bytes, deletes, tx.created.len())
}

/// The batch of transaction `tx` committing at `ts` (TS-16 Batch): every
/// pending write stamped with `ts`, then the directory entries `dir_values`
/// under `dir_keys` of the trees it drops and, in the garbage tree
/// `garbage`, their garbage entries `garbage_keys` (TS-14 Garbage tree).
/// The small path only: the write set has not spilled.
fn batch_of<'a>(
    tx: &'a Transaction,
    ts: u64,
    dir_keys: &'a [[u8; 8]],
    dir_values: &'a [[u8; 16]],
    garbage: Option<Tree>,
    garbage_keys: &'a [Vec<u8>],
) -> Vec<Write<'a>> {
    let mut batch: Vec<Write<'a>> = tx
        .writes
        .mem_entries()
        .map(|(tree, key, value)| Write {
            tree,
            key,
            value,
            stamp: ts,
        })
        .collect();
    for (k, v) in dir_keys.iter().zip(dir_values) {
        batch.push(Write {
            tree: DIRECTORY,
            key: k,
            value: Some(v),
            stamp: 0,
        });
    }
    if let Some(g) = garbage {
        batch.extend(garbage_keys.iter().map(|k| Write {
            tree: g,
            key: k,
            value: Some(&[]),
            stamp: 0,
        }));
    }
    batch
}

#[cfg(test)]
pub(crate) mod tests;
