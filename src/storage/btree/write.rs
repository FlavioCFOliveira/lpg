//! The writer: applies a batch of puts and deletes (TS-16 step 6),
//! splitting and freeing pages (TS-05, TS-06), and undoes a batch that
//! fails.
//!
//! **Undo** (TS-16 step 6, user decision 2026-10-02, option A). Pages are
//! changed in place. Before its first change in a batch, each existing page
//! is copied ([`PageWriter::mark`]); a page the batch takes needs no copy
//! when it is free before and after the batch. A taken page that the undo
//! makes live again is copied before it is taken:
//! a page this batch freed ([`PageWriter::create`]) and an emptied
//! free-list trunk ([`crate::storage::freelist::FreeList::allocate`]).
//! If anything fails, the copies are written back, newest first change
//! first, and the in-memory state the batch changed is restored: the free
//! list (from its journal), the next tree identifier, the data file's page
//! count and the open group's record stream. The pages the batch took
//! return to the free list or the reserve; the next batch that takes one of
//! them first waits for every tree read operation that started before the
//! undo. This is SQLite's rollback journal kept in memory (R-SQLITE
//! `src/pager.c`, `pagerAddPageToRollbackJournal` before a page's first
//! change, `pager_playback_one_page` on rollback) and the effect of LMDB's
//! abort, which discards changed copies (R-LMDB `libraries/liblmdb/mdb.c`,
//! `mdb_page_touch`, `mdb_txn_abort`).
//!
//! ENOSPC and memory-limit failures leave the database usable
//! (FR-REC-007, FR-LIM-005, FR-LIM-007); any other failure is undone the
//! same way and also sets the unusable latch (FR-REC-005, FR-REC-006).

use crate::sync::atomic::Ordering;
use std::collections::HashSet;

use super::bulk::{Install, build_key, encode_ranges};
use super::node::{
    self, Applied, Chain, Change, Edit, Found, MAX_INLINE, NONE, OVERFLOW_CAP, Place, Stamps, Value,
};
use super::{
    BatchLog, Cover, DIRECTORY, Keys, NewTree, PageWriter, Saved, Scratch, Step, Store, Tree, Undo,
    Write, WriteState,
};
use crate::storage::datafile::Header;
use crate::storage::error::{Error, Result};
use crate::storage::freelist::{FreeList, Readers, TRUNK_CAP};
use crate::storage::page::{self, PageType};
use crate::storage::pool::PinnedPage;
use crate::storage::wal::record::{self, Encoded};
use crate::storage::wal::{OpenGroup, Wal};

/// Page numbers one free-list trunk holds (TS-05: 8 KiB less a 48-byte
/// header, 8 bytes each).
const TRUNK_ENTRIES: u64 = TRUNK_CAP as u64;

/// The pages one internal batch frees from a dropped tree (TS-14 Freeing a
/// dropped tree, design D6).
pub(crate) const FREE_BATCH_PAGES: u64 = 1024;

/// The state of one step of the walk that frees a dropped tree
/// ([`Apply::free_walk`]).
struct Walk {
    /// Pages freed by this step.
    freed: u64,
    /// Inner pages the step may still free after its last leaf without
    /// another check: the levels above the leaves.
    reserve: u64,
    /// The upper bound of the last subtree the step freed whole; `None`
    /// before the first, or after the right-most.
    cursor: Option<Vec<u8>>,
}

impl Store<'_> {
    /// Height of `tree`: the root's level + 1.
    fn height(&self, tree: Tree) -> Result<u64> {
        let pin = self.pool.fetch(tree.root)?;
        let g = pin.read()?;
        Ok(u64::from(node::level(&g)) + 1)
    }

    /// The TS-05 estimate E of the pages a batch takes, for a batch that
    /// first creates `new_trees` trees and then applies `batch`:
    ///
    /// E = 2 × (⌈B / 4 KiB⌉ + T) + Σ h + Σ over trees deleted from (h + 1)
    /// + ⌈d / 1 018⌉,
    ///
    /// with each new tree counted as one 16-byte directory entry and one
    /// root page. E is not a bound (TS-05); the apply meets an overrun.
    ///
    /// # Errors
    ///
    /// Errors of [`super::super::pool::Pool::fetch`] while reading tree
    /// heights.
    pub(crate) fn estimate(&self, batch: &[Write<'_>], new_trees: usize) -> Result<u64> {
        // A tree the batch creates is counted as a new tree: it has no
        // height yet ([`Tree::pending`]).
        let mut trees: Vec<Tree> = batch
            .iter()
            .map(|w| w.tree)
            .filter(|t| !t.is_pending())
            .collect();
        if new_trees > 0 {
            trees.push(DIRECTORY);
        }
        trees.sort_unstable_by_key(|t| t.id);
        trees.dedup();
        let mut deleted: Vec<Tree> = batch
            .iter()
            .filter(|w| w.value.is_none())
            .map(|w| w.tree)
            .collect();
        deleted.sort_unstable_by_key(|t| t.id);
        deleted.dedup();
        let bytes: u64 = batch
            .iter()
            .map(|w| (w.key.len() + w.value.map_or(0, <[u8]>::len)) as u64)
            .sum::<u64>()
            + 16 * new_trees as u64;
        // A stamped write can add a garbage entry (TS-14 Garbage tree): a
        // delete stamp's own, or a version entry's.
        let stamped = batch.iter().filter(|w| w.stamp != 0);
        let bytes = bytes
            + stamped
                .clone()
                .map(|w| (w.key.len() + 8 + super::GARBAGE_PREFIX) as u64)
                .sum::<u64>();
        if let Some(g) = self.trees.garbage()
            && stamped.count() > 0
            && !trees.contains(&g)
        {
            trees.push(g);
        }
        let deletes = batch.iter().filter(|w| w.value.is_none()).count() as u64;
        self.estimate_parts(&trees, &deleted, bytes, deletes, new_trees)
    }

    /// The TS-05 estimate E ([`Store::estimate`]) from its parts: the trees
    /// written, the trees deleted from, the key, value and garbage-entry
    /// bytes, the deletes and the trees created (the large path's L1, which
    /// streams a spilled write set, rmp #87).
    ///
    /// # Errors
    ///
    /// As [`Store::estimate`].
    pub(crate) fn estimate_parts(
        &self,
        trees: &[Tree],
        deleted: &[Tree],
        bytes: u64,
        deletes: u64,
        new_trees: usize,
    ) -> Result<u64> {
        let mut e = 2 * (bytes.div_ceil(4096) + trees.len() as u64) + new_trees as u64;
        for &t in trees {
            e += self.height(t)?;
        }
        for &t in deleted {
            e += self.height(t)? + 1;
        }
        Ok(e + deletes.div_ceil(TRUNK_ENTRIES))
    }

    /// Applies `batch` in order, as one write batch, without the WAL: the
    /// tree tests and the laboratory. Commits go through
    /// [`crate::tx::commit`].
    ///
    /// Before any page changes: every key is checked against the 1 024-byte
    /// limit (TS-05), and the reserve of unused pages is made to cover the
    /// estimate. A failure after the first change is undone.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key over 1 024 bytes, with nothing
    /// changed; ENOSPC or [`Error::MemoryLimit`], undone, with the database
    /// usable (FR-REC-007); any other error, undone, which also sets the
    /// unusable latch.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn apply(&self, batch: &[Write<'_>]) -> Result<()> {
        self.health.check()?;
        self.data.ensure(self.estimate(batch, 0)?)?;
        let mut st = self.lock();
        self.apply_batch(&mut st, None, batch, 0).map(drop)
    }

    /// Creates an empty tree with the next identifier and records its root
    /// in the directory (TS-05), without the WAL (tests).
    ///
    /// # Errors
    ///
    /// As [`Store::apply`].
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn create_tree(&self) -> Result<Tree> {
        self.health.check()?;
        self.data.ensure(self.estimate(&[], 1)?)?;
        let mut st = self.lock();
        let trees = self.apply_batch(&mut st, None, &[], 1)?;
        Ok(trees[0])
    }

    /// TS-16 step 6 of the install commit of a bulk build (TS-26 fast-load
    /// step 6, TS-18 step 4; [`super::bulk`]): records `install.root`, the
    /// root of tree `install.id` built in pages the build owns, in the
    /// directory, or, with `old`, the existing tree of that identifier,
    /// copies it into `old`'s root page, which `old` keeps
    /// ([`super::bulk::Built::install_replacing`]); writes the next tree
    /// identifier to page 0; and leaves in the build's record only its
    /// unused pages, `install.tail`. Any failure is undone.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`].
    pub(crate) fn install_tree(
        &self,
        st: &mut WriteState,
        wal: &Wal,
        install: &Install,
        old: Option<Tree>,
    ) -> Result<Tree> {
        self.health.check()?;
        self.run(st, Some(wal), |a| {
            match old {
                Some(old) => a.install_into(old, install.root)?,
                None => a.install(install.id, install.root)?,
            }
            a.set_build_record(install.id, &install.tail)
        })?;
        Ok(old.unwrap_or(Tree {
            id: install.id,
            root: install.root,
        }))
    }

    /// The batch of a bulk build's run ([`super::bulk`]): takes the next
    /// `n` reserved pages, consecutive, after the reuse fence of an undone
    /// batch, and records them in the build record of tree `owner`, which
    /// holds `ranges` before the batch. Returns the first page; on success
    /// `ranges` holds the record's new ranges. Any failure is undone.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if `ranges` is empty and the directory
    /// already holds a record for `owner`; as [`Store::apply_batch`].
    pub(crate) fn take_build_run(
        &self,
        st: &mut WriteState,
        wal: &Wal,
        owner: u64,
        n: u64,
        ranges: &mut Vec<(u64, u64)>,
    ) -> Result<u64> {
        self.health.check()?;
        if ranges.is_empty() && self.get(DIRECTORY, &build_key(owner), &mut Vec::new())? {
            return Err(Error::InvalidArgument(
                "a bulk build of this tree is running",
            ));
        }
        let mut next = ranges.clone();
        let mut first = 0;
        self.run(st, Some(wal), |a| {
            first = a.pw.allocate_run(n)?;
            a.pass_fence(|p| (first..first + n).contains(&p));
            match next.last_mut() {
                Some((f, l)) if *f + *l == first => *l += n,
                _ => next.push((first, n)),
            }
            a.set_build_record(owner, &next)
        })?;
        *ranges = next;
        Ok(first)
    }

    /// One batch of the release of the pages of the build record of tree
    /// `owner` ([`super::bulk`]), which holds `ranges`, not empty: if its
    /// last range ends at the page count, the page count is lowered to the
    /// range's first page, which returns the range to the reserve; else, if
    /// `freed` pages at the end of that range hold a written, synced image,
    /// they enter the free list. The record keeps the rest, or is removed.
    /// Any failure is undone.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`].
    pub(crate) fn release_build_step(
        &self,
        st: &mut WriteState,
        wal: &Wal,
        owner: u64,
        ranges: &[(u64, u64)],
        freed: Option<u64>,
    ) -> Result<()> {
        self.health.check()?;
        let mut rest = ranges.to_vec();
        let (f, l) = rest.pop().expect("a record holds a range");
        self.run(st, Some(wal), |a| {
            if f + l == a.store.data.page_count() {
                a.pw.return_to_reserve(f);
            } else if let Some(k) = freed {
                for p in f + l - k..f + l {
                    a.free_page(p)?;
                }
                if k < l {
                    rest.push((f, l - k));
                }
            } else {
                rest.push((f, l));
            }
            a.set_build_record(owner, &rest)
        })
    }

    /// An internal batch of garbage collection (TS-14, TS-09 Members) under
    /// the commit latch `st`: for each item, removes the entry it names, if
    /// any, then its garbage-tree entry (TS-14 Garbage tree), and
    /// ends before the next item once the batch has changed `budget` pages.
    /// It draws no commit timestamp; with `wal`, its pages take frame
    /// positions in the open group, which the caller then joins. Any
    /// failure, an item's included, is undone. Returns the items done and
    /// the pages changed.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`]; the error of an item.
    pub(crate) fn apply_internal<'k>(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        budget: usize,
        items: impl Iterator<Item = Result<Collected<'k>>>,
    ) -> Result<(usize, usize)> {
        self.health.check()?;
        let mut done = (0, 0);
        self.run(st, wal, |a| {
            for item in items {
                let (target, garbage) = item?;
                if let Some((tree, key)) = target {
                    a.delete(tree, key)?;
                }
                if let Some(g) = a.garbage {
                    a.delete(g, garbage)?;
                }
                done = (done.0 + 1, a.pw.undo.order.len());
                if done.1 >= budget {
                    break;
                }
            }
            Ok(())
        })?;
        Ok(done)
    }

    /// One internal batch of garbage collection that frees pages of
    /// `tree`, dropped at `dropped`, under the commit latch `st` (TS-14
    /// Freeing a dropped tree, design D6): a post-order walk from the root
    /// that skips the subtrees below `cursor`, already freed, and frees at
    /// most `budget` pages ([`FREE_BATCH_PAGES`]); a leaf whose own pages
    /// exceed the budget is freed whole when it is the step's first. Each
    /// leaf takes with it the garbage entries of its delete-stamped
    /// entries. If pages remain, the new cursor goes into the drop marker
    /// ([`super::freeing_directory_entry`]); the step that frees the root
    /// removes the directory entry and the tree's garbage entry. Returns
    /// whether the tree is freed and the pages this step freed. Any failure
    /// is undone.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`]; [`Error::Corruption`] for a page out of
    /// place.
    pub(crate) fn free_dropped_step(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        tree: Tree,
        dropped: u64,
        cursor: Option<&[u8]>,
        budget: u64,
    ) -> Result<(bool, u64)> {
        self.health.check()?;
        let mut out = (false, 0);
        self.run(st, wal, |a| {
            out = a.free_tree_step(tree, dropped, cursor, budget)?;
            Ok(())
        })?;
        Ok(out)
    }

    /// TS-16 step 6 under the commit latch `st`: creates `new_trees` empty
    /// trees, then applies `batch`, as one batch. With `wal`, every changed
    /// page takes its frame position in the open group, the segments the
    /// group will reach are made to exist, and the final page images join
    /// the group. Any failure is undone. Returns the trees created.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] for a key over 1 024 bytes, or a stamped
    /// key over 1 000 bytes ([`super::check_key_size`]), with nothing
    /// changed; ENOSPC or [`Error::MemoryLimit`], undone, with the database
    /// usable; any other error, undone, with the unusable latch set.
    pub(crate) fn apply_batch(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        batch: &[Write<'_>],
        new_trees: usize,
    ) -> Result<Vec<Tree>> {
        let new: Vec<NewTree> = (0..new_trees)
            .map(|_| NewTree {
                id: self.draw_tree_id(),
                keys: Keys::Prefix,
            })
            .collect();
        self.apply_batch_new(st, wal, batch, &new)
    }

    /// [`Store::apply_batch`] creating the trees `create`, with identifiers
    /// already drawn. A write whose tree is [`Tree::pending`] goes to the
    /// created tree of that identifier.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`]; [`Error::InvalidArgument`] for a write to
    /// a pending tree that `create` does not list, with nothing changed.
    pub(crate) fn apply_batch_new(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        batch: &[Write<'_>],
        create: &[NewTree],
    ) -> Result<Vec<Tree>> {
        self.apply_batch_installing(st, wal, batch, create, &[], &[])
    }

    /// [`Store::apply_batch_new`] that, first in the same batch, installs
    /// the bulk-built tree `install`, as [`Store::install_tree`] does: a constraint's owned index, committed
    /// with the constraint ([`crate::tx::Transaction::commit_installing`]).
    /// In a logged batch, `records`, records that change no page (the
    /// commit's `STATS_DELTA` records, TS-17), come first in the stream;
    /// an undo gives them back with the rest.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch_new`].
    pub(crate) fn apply_batch_installing(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        batch: &[Write<'_>],
        create: &[NewTree],
        installs: &[(Install, Option<Tree>)],
        records: &[Encoded<'_>],
    ) -> Result<Vec<Tree>> {
        self.health.check()?;
        batch.iter().try_for_each(super::check_key_size)?;
        if batch
            .iter()
            .any(|w| w.tree.is_pending() && !create.iter().any(|t| t.id == w.tree.id))
        {
            return Err(Error::InvalidArgument("a write to a tree not created"));
        }
        let mut created: Vec<Tree> = Vec::with_capacity(create.len());
        self.run(st, wal, |a| {
            for r in records {
                a.pw.log_record(r)?;
            }
            for (i, old) in installs {
                match old {
                    Some(old) => a.install_into(*old, i.root)?,
                    None => a.install(i.id, i.root)?,
                }
                a.set_build_record(i.id, &i.tail)?;
            }
            for &t in create {
                created.push(a.create_tree(t)?);
            }
            for w in batch {
                let tree = if w.tree.is_pending() {
                    *created
                        .iter()
                        .find(|t| t.id == w.tree.id)
                        .expect("checked above")
                } else {
                    w.tree
                };
                let w = Write { tree, ..*w };
                match (w.value, w.stamp) {
                    (Some(v), created) => {
                        a.put_stamped(w.tree, w.key, v, Stamps::new(created, 0))?;
                    }
                    (None, 0) => a.delete(w.tree, w.key)?,
                    (None, deleted) => a.restamp(w.tree, w.key, deleted)?,
                }
            }
            Ok(())
        })?;
        Ok(created)
    }

    /// One internal batch of a large commit at `ts` (TS-16 Large path, L5,
    /// and its re-apply at open), under the commit latch `st`: creates
    /// each tree of `create` that the directory does not list, then applies
    /// each write of `ops` whose effect is absent, decided by stamps, never
    /// by page LSN: a stamped put iff the current entry's `created_ts` is not
    /// `ts`, a stamped delete iff the entry exists and its `deleted_ts` is
    /// not `ts`; an unstamped put or delete always (it writes or removes a
    /// whole entry, so applying it twice leaves what once does). A write to
    /// a [`Tree::pending`] tree goes to the tree of that identifier that
    /// this batch or the directory holds. It draws no commit timestamp; with
    /// `wal`, its pages join the open group, which the caller then joins
    /// ([`super::super::wal::OpenGroup::join_batch`]). Any failure is undone.
    /// Returns the trees of `create`.
    ///
    /// # Errors
    ///
    /// As [`Store::apply_batch`].
    pub(crate) fn apply_logical(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        create: &[NewTree],
        ops: &[Write<'_>],
        ts: u64,
    ) -> Result<Vec<Tree>> {
        self.health.check()?;
        ops.iter().try_for_each(super::check_key_size)?;
        let mut created: Vec<Tree> = Vec::with_capacity(create.len());
        self.run(st, wal, |a| {
            for &t in create {
                created.push(match a.store.tree(t.id)? {
                    Some(have) => have,
                    None => a.create_tree(t)?,
                });
            }
            for w in ops {
                let tree = if w.tree.is_pending() {
                    match created.iter().find(|t| t.id == w.tree.id) {
                        Some(t) => *t,
                        None => a.store.tree(w.tree.id)?.ok_or_else(|| {
                            Error::Corruption(format!(
                                "a large commit writes tree {} that it did not create",
                                w.tree.id
                            ))
                        })?,
                    }
                } else {
                    w.tree
                };
                if w.stamp != 0 {
                    let cur = a.store.get_stamps(tree, w.key)?;
                    let done = match (w.value, cur) {
                        (Some(_), Some(s)) => s.created == w.stamp,
                        (None, Some(s)) => s.deleted == w.stamp,
                        (None, None) => true,
                        (Some(_), None) => false,
                    };
                    if done {
                        continue;
                    }
                }
                match (w.value, w.stamp) {
                    (Some(v), created) => {
                        a.put_stamped(tree, w.key, v, Stamps::new(created, 0))?;
                    }
                    (None, 0) => a.delete(tree, w.key)?,
                    (None, deleted) => a.restamp(tree, w.key, deleted)?,
                }
            }
            Ok(())
        })?;
        debug_assert!(ops.iter().all(|w| w.stamp == 0 || w.stamp == ts));
        Ok(created)
    }

    /// The proven bounds of one [`Store::apply_logical`] batch of `ops`
    /// creating `creates` trees (rmp #87, #130, #135; proofs in DECISIONs
    /// of #135, checked by property tests): the pages it takes, its page
    /// copies and the frames it holds at once.
    ///
    /// With m_t the leaf changes and r_t the removing deletes the batch
    /// makes in tree t ([`LeafChanges`]), h_t the height of t before the
    /// batch (1 for a tree the batch creates) and g_t =
    /// [`root_splits_cap`]`(h_t, m_t)` the root splits t can take in it:
    ///
    /// - **Pages** B = extra + Σ_t (m_t max(h_t − 1, 1) + ⌊m_t / 2⌋ +
    ///   2 g_t + r_t). A split takes one fresh page, a root split two. A leaf
    ///   change splits at most one page per level (one entry fits either
    ///   half, TS-05 Key size): at most m_t splits on each of the h_t − 1
    ///   levels below the root (on the leaf level too when the root is a
    ///   leaf). On the old root's level and each level above it, after its
    ///   one root split (2 pages), every page is fresh and needs 3
    ///   separator insertions per split ([`root_splits_cap`], (b)); the
    ///   insertions into the first such level are at most m_t, so it takes
    ///   at most ⌊m_t / 3⌋ more splits, the next ⌊m_t / 9⌋, and so on:
    ///   at most ⌊m_t / 2⌋ together. A removing delete frees at most 63
    ///   pages (a chain below the root; the writer refuses trees deeper than
    ///   64 levels), fewer than a trunk holds, so it adds at most one fresh
    ///   tail trunk. `extra`: overflow chains of new
    ///   values, two per unstamped write (the tail trunks of a freed chain,
    ///   the L1 condition of #87), two per creation (its root). Pages
    ///   reused from the free list only lower the count.
    /// - **Copies** C = 1 + Σ_t (1 + (m_t + 2 r_t)(h_t − 1)) + 2 +
    ///   ⌊B / TRUNK_CAP⌋. A page is copied once per batch, at its first
    ///   change, iff it existed before the batch; fresh pages are not
    ///   copied, and a page the batch freed is never taken again in it
    ///   ([`crate::storage::freelist::FreeList::allocate`]). A leaf change
    ///   rewrites its leaf, and an ancestor only when a child splits; so
    ///   it changes existing pages on its key's root-to-leaf path: the
    ///   shared root plus at most one page on each of the h_t − 1 other
    ///   levels that existed before the batch. A removing delete also
    ///   changes the left sibling of each page it frees (at most h_t − 1
    ///   existing ones) and passes the removed range to the left-most path
    ///   of the right sibling (at most h_t − 1 existing pages that later
    ///   changes may reach). Page 0 changes once; free-list trunks: at most
    ///   1 + ⌊B / TRUNK_CAP⌋ at the head (allocations) and 1 at the tail
    ///   (frees; the tail trunks they add are fresh).
    /// - **Frames** F = C + B + max_t (h_t + g_t) + `PINS`: every page the
    ///   batch changes or takes stays in the pool until its group is
    ///   durable (TS-08), and a split pins its whole path, at most the
    ///   height, besides at most `PINS` pages fetched at once elsewhere.
    ///
    /// # Errors
    ///
    /// Errors of [`super::super::pool::Pool::fetch`] while reading heights.
    pub(crate) fn batch_bounds(&self, ops: &[Write<'_>], creates: usize) -> Result<Bounds> {
        let lc = self.leaf_changes(ops, creates);
        let (mut pages, mut paths, mut top) = (lc.extra, 0, 1);
        for t in lc.trees.values() {
            let h = self.tree_height(t.tree)?;
            let g = root_splits_cap(h, t.changes);
            pages += t.changes * (h - 1).max(1) + t.changes / 2 + 2 * g + t.removals;
            paths += 1 + (t.changes + 2 * t.removals) * (h - 1);
            top = top.max(h + g);
        }
        let copies = 1 + paths + 2 + pages / TRUNK_ENTRIES;
        Ok(Bounds {
            pages,
            copies,
            frames: copies + pages + top + PINS,
        })
    }

    /// The pages one [`Store::apply_logical`] batch can take
    /// ([`Store::batch_bounds`]; TS-05 Reserve, the L1 bound of rmp #87).
    ///
    /// # Errors
    ///
    /// As [`Store::batch_bounds`].
    pub(crate) fn logical_bound(&self, ops: &[Write<'_>], creates: usize) -> Result<u64> {
        Ok(self.batch_bounds(ops, creates)?.pages)
    }

    /// The page copies one [`Store::apply_logical`] batch can take
    /// ([`Store::batch_bounds`]; the undo images of TS-16 step 6, rmp
    /// #130).
    ///
    /// # Errors
    ///
    /// As [`Store::batch_bounds`].
    pub(crate) fn copy_bound(&self, ops: &[Write<'_>], creates: usize) -> Result<u64> {
        Ok(self.batch_bounds(ops, creates)?.copies)
    }

    /// The height of `t` now: one leaf for a tree not created yet
    /// ([`Tree::is_pending`]).
    ///
    /// # Errors
    ///
    /// Errors of [`super::super::pool::Pool::fetch`].
    pub(crate) fn tree_height(&self, t: Tree) -> Result<u64> {
        if t.is_pending() {
            Ok(1)
        } else {
            self.height(t)
        }
    }

    /// The greatest height any tree of `changes` can reach while they are
    /// applied, from the heights measured now (rmp #135): max over trees t
    /// of h_t + [`root_splits_cap`]`(h_t, m_t)`, at least 1. Under the
    /// commit latch no other writer changes a height meanwhile.
    ///
    /// # Errors
    ///
    /// As [`Store::tree_height`].
    pub(crate) fn height_bound(&self, changes: &LeafChanges) -> Result<u64> {
        let mut top = 1;
        for t in changes.trees.values() {
            let h = self.tree_height(t.tree)?;
            top = top.max(h + root_splits_cap(h, t.changes));
        }
        Ok(top)
    }

    /// The leaf changes of a batch of `ops` creating `creates` trees.
    pub(crate) fn leaf_changes(&self, ops: &[Write<'_>], creates: usize) -> LeafChanges {
        let mut lc = LeafChanges::default();
        lc.add_creates(creates as u64);
        let garbage = self.trees.garbage();
        for w in ops {
            lc.add(w, garbage);
        }
        lc
    }

    /// Runs one write batch under the write latch `st`, undoing it on
    /// failure.
    fn run(
        &self,
        st: &mut WriteState,
        wal: Option<&Wal>,
        body: impl FnOnce(&mut Apply<'_>) -> Result<()>,
    ) -> Result<()> {
        let batch = self.trees.applied.load(Ordering::Relaxed) + 1;
        let saved_tree_id = st.next_tree_id;
        let saved_page_count = self.data.page_count();
        let group_mark = st.log.group.mark();
        let horizon = st.log.horizon;
        // Once durable, every commit that freed a page this batch can take
        // is durable (TS-16 step 6 undo, item 3).
        let freed_durable = if wal.is_some() {
            st.log.group.joined_durable_lsn()
        } else {
            0
        };
        st.free.begin();
        st.undo.clear();
        let WriteState {
            free,
            next_tree_id,
            undo,
            scratch,
            log,
            fence,
            freeze,
        } = st;
        let r = {
            let mut a = Apply {
                pw: PageWriter {
                    pool: self.pool,
                    data: self.data,
                    undo,
                    header: false,
                    log: wal.map(|w| BatchLog {
                        group: &mut log.group,
                        wal: w,
                        horizon,
                        fpi_rule: fpi_rule(w),
                    }),
                },
                free,
                next_tree_id,
                s: scratch,
                readers: &self.trees.readers,
                batch,
                store: *self,
                fence,
                freeze: *freeze,
                garbage: self.trees.garbage(),
            };
            body(&mut a).and_then(|()| a.finish())
        };
        #[cfg(test)]
        let r = r.and_then(|()| wal.map_or(Ok(()), |w| w.points.run_batch(undo.freed.len())));
        // The full-page images close the batch's records. The segments this
        // group will reach then exist before the commit joins it, so that
        // ENOSPC there fails only this commit (TS-09). Then the latch is
        // checked again: a failure elsewhere while this batch ran (another
        // thread's checksum or I/O error) fails it (TS-12) before it joins.
        let r = r
            .and_then(|()| wal.map_or(Ok(()), |w| self.log_images(undo, &mut log.group, w)))
            .and_then(|()| wal.map_or(Ok(()), |w| w.ensure_through(log.group.end())))
            .and_then(|()| self.health.check());
        match r {
            Ok(()) => {
                log.group.end_batch();
                undo.clear();
                // Readers that start from now on see this batch applied.
                self.trees.applied.store(batch, Ordering::SeqCst);
                Ok(())
            }
            Err(e) => {
                // Every error exit undoes the whole step before the latch is
                // released, so the open group never keeps a position of this
                // batch: the writer, which closes the group under the same
                // latch, can only see committed images. PostgreSQL gets the
                // same guarantee from its critical section, where any error
                // is a PANIC because "the shared buffers will contain
                // unlogged changes" (R-PG `src/backend/access/transam/README:441-446`).
                //
                // Pages first: an I/O or checksum failure also sets the
                // unusable latch, but only after the pages are restored
                // (TS-16 step 6). The caller sees the failure that caused
                // the undo, not the latch, as SQLite's `pager_error` returns
                // the original code after entering its error state (R-SQLITE
                // `src/pager.c:1996-2010`). A page that cannot be restored
                // leaves the database unusable.
                let restored = self.undo(undo, wal.is_some(), freed_durable);
                let e = if restored.is_ok()
                    && (e.is_no_space() || matches!(e, Error::MemoryLimit { .. }))
                {
                    e
                } else {
                    self.health.fail(e)
                };
                free.rollback();
                *next_tree_id = saved_tree_id;
                self.data.rollback_page_count(saved_page_count);
                log.group.rollback(group_mark);
                extend_fence(fence, batch, &undo.taken);
                undo.clear();
                // The fence's batch number: readers registered from now on
                // started after the undo.
                self.trees.applied.store(batch, Ordering::SeqCst);
                if let Some(w) = wal {
                    w.note_undo();
                }
                Err(e)
            }
        }
    }

    /// Ends the records of a logged batch (TS-09 Records, TS-10): logs a
    /// full-page image of the final image of every page the batch covers
    /// by one ([`Cover::Image`]), in first-change order, and sets its page
    /// LSN to the image's end; gives a page the batch latched but did not
    /// change ([`Cover::Fresh`]) its page LSN back. The pages are dirty with
    /// a page LSN above the durable LSN, so they are still in the pool.
    /// Each image is a separate record; a failure leaves earlier ones in
    /// the stream, which the undo of the batch gives back.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] if a changed page is no longer in the pool;
    /// [`Error::Unusable`]; errors of [`Wal::make_room`].
    fn log_images(&self, undo: &Undo, group: &mut OpenGroup, wal: &Wal) -> Result<()> {
        for &p in &undo.order {
            let cover = undo.touched[&p].cover;
            if cover == Cover::Logged {
                continue;
            }
            if cover == Cover::Image {
                wal.make_room(group, record::FPI_LEN)?;
            }
            let (pin, _) = self.pool.resident(p).ok_or_else(|| {
                Error::Corruption(format!("page {p} changed by the batch left the pool"))
            })?;
            let mut g = pin.write()?;
            match cover {
                Cover::Fresh(before) => page::set_lsn(&mut g, before),
                _ => {
                    let end = group.append(&Encoded::fpi(p, &g));
                    page::set_lsn(&mut g, end);
                }
            }
        }
        Ok(())
    }

    /// Puts every changed page back, newest first change first: a copied
    /// page gets its image and dirty state from before the batch; a taken
    /// page that is free before and after the batch keeps the image the
    /// batch wrote, which
    /// reaches the data file once every commit that freed the page is
    /// durable, `freed_durable` (see [`PageWriter::create`] and
    /// [`crate::storage::pool::PinnedPage::undo_keep`]). No page LSN is
    /// lowered below its value before the batch.
    ///
    /// A changed page of a logged batch is still in the pool: its page LSN
    /// is above the durable LSN, so eviction cannot take it. It is restored
    /// there even when the failure being undone has already set the
    /// unusable latch (a failed read of another page). A page of an
    /// unlogged batch (tests) may have been evicted and is read back.
    ///
    /// # Errors
    ///
    /// The first page that cannot be restored; the restore continues with
    /// the other pages, and the caller sets the unusable latch.
    fn undo(&self, undo: &Undo, logged: bool, freed_durable: u64) -> Result<()> {
        let mut first = Ok(());
        for &p in undo.order.iter().rev() {
            let restore = || -> Result<()> {
                match undo.touched[&p].saved {
                    Saved::Copy(i) => {
                        let pin = match self.pool.resident(p) {
                            Some((pin, _)) => pin,
                            None if logged => {
                                return Err(Error::Corruption(format!(
                                    "page {p} changed by the batch left the pool"
                                )));
                            }
                            None => self.pool.fetch(p)?,
                        };
                        let (image, dirty) = &undo.copies[i];
                        pin.undo_restore(image, *dirty)
                    }
                    // Not in the pool: an unlogged batch's page, which
                    // eviction wrote with the batch's image (page LSN 0).
                    Saved::Free => match self.pool.resident(p) {
                        Some((pin, _)) => pin.undo_keep(freed_durable),
                        None => Ok(()),
                    },
                }
            };
            if let Err(e) = restore()
                && first.is_ok()
            {
                first = Err(e);
            }
        }
        first
    }
}

/// Whether the full-page rule applies to batches logged in `wal` (TS-10):
/// always, except in the ablation tests ([`crate::storage::wal::TestPoints::no_fpi`]).
#[cfg(test)]
fn fpi_rule(wal: &Wal) -> bool {
    !wal.points.no_fpi.load(Ordering::Relaxed)
}

/// Whether the full-page rule applies to batches logged in `_wal` (TS-10):
/// always.
#[cfg(not(test))]
fn fpi_rule(_wal: &Wal) -> bool {
    true
}

/// After an undo, the pages the undone batch took join the reuse fence
/// (TS-16 step 6 undo, item 3). An earlier fence still in force is kept:
/// its pages stay fenced, and the fence waits for readers that started
/// before the later undo, the higher batch number, which covers both.
pub(crate) fn extend_fence(fence: &mut Option<(u64, HashSet<u64>)>, batch: u64, taken: &[u64]) {
    if taken.is_empty() {
        return;
    }
    match fence {
        Some((b, pages)) => {
            *b = (*b).max(batch);
            pages.extend(taken.iter().copied());
        }
        None => *fence = Some((batch, taken.iter().copied().collect())),
    }
}

/// Whether [`Apply::change_leaf`] drops frozen stamps at every change of a
/// leaf, not only when the leaf is full: the reference its entries are
/// tested against (test `keeping_frozen_stamps_changes_no_entry_and_no_split`).
#[cfg(test)]
fn eager_freeze() -> bool {
    EAGER_FREEZE.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    /// The switch of [`eager_freeze`], per thread.
    static EAGER_FREEZE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The full leaves this thread's batches rewrote in place without their
    /// frozen stamps, which spared them a split.
    pub(crate) static SPARED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Runs `f`, whose batches on this thread drop frozen stamps at every change
/// of a leaf if `eager` ([`eager_freeze`]), as every batch did before rmp
/// #500: the WAL then holds the leaf records of such a version.
#[cfg(test)]
pub(crate) fn with_eager_freeze<R>(eager: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            EAGER_FREEZE.with(|c| c.set(self.0));
        }
    }
    let _reset = Reset(EAGER_FREEZE.with(|c| c.replace(eager)));
    f()
}

/// One write batch in progress.
pub(super) struct Apply<'a> {
    pub(super) pw: PageWriter<'a>,
    free: &'a mut FreeList,
    next_tree_id: &'a mut u64,
    s: &'a mut Scratch,
    readers: &'a Readers,
    /// This batch's number: the tag of the pages it frees.
    batch: u64,
    store: Store<'a>,
    fence: &'a mut Option<(u64, HashSet<u64>)>,
    /// A leaf this batch rewrites drops every `created_ts` at or below it
    /// ([`super::WriteState::freeze`]).
    freeze: u64,
    /// The garbage tree, which receives an entry for each delete stamp this
    /// batch sets and loses it with the stamp (TS-14 Garbage tree).
    garbage: Option<Tree>,
}

impl<'a> Apply<'a> {
    fn corrupt(&self, p: u64, what: &str) -> Error {
        Error::Corruption(format!("page {p}: {what}"))
    }

    /// Writes the fields of page 0 if this batch changed them, logging an
    /// `HDR_SET` record for each field whose value changed (TS-09 Records).
    fn finish(&mut self) -> Result<()> {
        if self.pw.header {
            self.pw
                .make_room(usize::from(record::HDR_COUNT) * record::HDR_LEN)?;
            let pin = self.pw.change_logged(0)?;
            let mut g = pin.write()?;
            let mut h = Header::decode(&g)?;
            let before = header_fields(&h);
            self.free.set_header(&mut h);
            h.next_tree_id = *self.next_tree_id;
            h.page_count = self.store.data.page_count();
            h.write_fields(&mut g);
            for (i, (old, new)) in before.into_iter().zip(header_fields(&h)).enumerate() {
                if old != new {
                    let field = u8::try_from(i).expect("five fields");
                    self.pw.log(0, &mut g, &Encoded::hdr_set(field, new));
                }
            }
        }
        Ok(())
    }

    /// Records `root`, the root of tree `id` built in pages its build owns,
    /// in the directory, and writes the next tree identifier to page 0
    /// (TS-26 step 6).
    fn install(&mut self, id: u64, root: u64) -> Result<()> {
        self.put(DIRECTORY, &id.to_be_bytes(), &root.to_le_bytes())?;
        *self.next_tree_id = (*self.next_tree_id).max(id + 1);
        self.pw.header_changed();
        Ok(())
    }

    /// Makes `tree` hold the tree built under its identifier in pages its
    /// build owns, rooted at `built`, keeping its root page (TS-05: a root
    /// never moves): frees every other page of `tree`, copies page `built`
    /// into the root and frees page `built`.
    fn install_into(&mut self, tree: Tree, built: u64) -> Result<()> {
        self.free_pages(tree, true)?;
        let image = {
            let pin = self.pw.fetch(built)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(built, "built root of another tree"));
            }
            g.to_vec()
        };
        {
            let pin = self.pw.change(tree.root)?;
            let mut g = pin.write()?;
            // The header's checksum and page LSN stay the root's own.
            g[page::TREE_START..].copy_from_slice(&image[page::TREE_START..]);
        }
        self.free_page(built)?;
        self.pw.header_changed();
        Ok(())
    }

    /// Creates the empty tree `t` and records its root in the directory
    /// (TS-05); the header's next tree identifier is raised above it.
    fn create_tree(&mut self, t: NewTree) -> Result<Tree> {
        let root = self.allocate()?;
        {
            let pin = self.pw.create(root)?;
            node::init_empty_leaf(&mut pin.write()?, t.id, t.keys);
        }
        self.put(DIRECTORY, &t.id.to_be_bytes(), &root.to_le_bytes())?;
        *self.next_tree_id = (*self.next_tree_id).max(t.id + 1);
        self.pw.header_changed();
        Ok(Tree { id: t.id, root })
    }

    /// Takes a page for this batch (TS-05: free pages first). A page that
    /// an undone batch had taken is used only once every tree read
    /// operation that started before the undo has ended.
    pub(super) fn allocate(&mut self) -> Result<u64> {
        let horizon = self.readers.horizon();
        let p = self.free.allocate(horizon, &mut self.pw)?;
        self.pass_fence(|q| q == p);
        self.pw.undo.taken.push(p);
        Ok(p)
    }

    /// Records the build record of tree `owner` with `ranges`, or removes it
    /// if `ranges` is empty ([`super::bulk`]).
    fn set_build_record(&mut self, owner: u64, ranges: &[(u64, u64)]) -> Result<()> {
        if ranges.is_empty() {
            self.delete(DIRECTORY, &build_key(owner))
        } else {
            self.put(DIRECTORY, &build_key(owner), &encode_ranges(ranges))
        }
    }

    /// Before this batch uses a page for which `taken` holds: if the page
    /// is one an undone batch had taken, waits until every tree read
    /// operation that started before the undo has ended (TS-16 step 6
    /// undo, item 3).
    fn pass_fence(&mut self, taken: impl Fn(u64) -> bool) {
        if let Some((batch, pages)) = self.fence.as_ref()
            && pages.iter().any(|&p| taken(p))
        {
            let batch = *batch;
            let mut spins = 0u32;
            #[cfg(test)]
            if self.readers.horizon() < batch {
                self.store.trees.fence_waits.fetch_add(1, Ordering::SeqCst);
            }
            while self.readers.horizon() < batch {
                spins += 1;
                if spins < 64 {
                    crate::sync::thread::yield_now();
                } else {
                    crate::sync::thread::pause(std::time::Duration::from_micros(50));
                }
            }
            *self.fence = None;
        }
    }

    /// Adds the garbage entry of the entry `key` of `tree` delete-stamped at
    /// `deleted` (TS-14 Garbage tree). Nothing for the garbage tree itself,
    /// which is unstamped, or before the garbage tree is known.
    fn garbage_put(&mut self, deleted: u64, tree: Tree, key: &[u8]) -> Result<()> {
        match self.garbage {
            Some(g) if g != tree => self.put(g, &super::garbage_key(deleted, tree.id, key), &[]),
            _ => Ok(()),
        }
    }

    /// Removes the garbage entry of the entry `key` of tree `tree`
    /// delete-stamped at `deleted`, if present.
    fn garbage_delete(&mut self, deleted: u64, tree: u64, key: &[u8]) -> Result<()> {
        match self.garbage {
            Some(g) if g.id != tree => self.delete(g, &super::garbage_key(deleted, tree, key)),
            _ => Ok(()),
        }
    }

    /// The step of [`Store::free_dropped_step`] inside its batch.
    fn free_tree_step(
        &mut self,
        tree: Tree,
        dropped: u64,
        cursor: Option<&[u8]>,
        budget: u64,
    ) -> Result<(bool, u64)> {
        let height = {
            let pin = self.pw.fetch(tree.root)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(tree.root, "root of another tree"));
            }
            u64::from(node::level(&g)) + 1
        };
        let mut w = Walk {
            freed: 0,
            reserve: height - 1,
            cursor: None,
        };
        let id = tree.id.to_be_bytes();
        if self.free_walk(tree, tree.root, None, cursor, budget, &mut w)? {
            self.delete(DIRECTORY, &id)?;
            self.garbage_delete(dropped, DIRECTORY.id, &id)?;
            return Ok((true, w.freed));
        }
        let Some(c) = w.cursor else {
            return Err(self.corrupt(tree.root, "a free step stopped before any subtree"));
        };
        self.put(
            DIRECTORY,
            &id,
            &super::freeing_directory_entry(tree.root, dropped, &c),
        )?;
        Ok((false, w.freed))
    }

    /// Frees the subtree of `tree` rooted at page `p`, whose keys lie below
    /// `upper` (`None`: no bound), in post order, skipping the subtrees
    /// whose upper bound is at or below `cursor`, which earlier steps
    /// freed. A leaf is freed with its overflow chains and the garbage
    /// entries of its delete-stamped entries only if the step's pages stay
    /// within `budget`, the levels above it included (`w.reserve`), or if
    /// it is the step's first. An inner page is freed right after its last
    /// child. Returns whether the subtree is freed whole.
    ///
    /// LMDB frees a dropped tree by the same cursor walk, leaves before
    /// their parents (R-LMDB `libraries/liblmdb/mdb.c:12462-12540`,
    /// `mdb_drop0`), but in one transaction; here the walk stops at the
    /// budget and resumes from its cursor. The first leaf is always taken,
    /// as PostgreSQL VACUUM stores at least one page's dead items however
    /// low its memory bound (R-PG @ `71e406c`
    /// `src/backend/access/heap/vacuumlazy.c:1348-1357`), so every step
    /// progresses.
    fn free_walk(
        &mut self,
        tree: Tree,
        p: u64,
        upper: Option<&[u8]>,
        cursor: Option<&[u8]>,
        budget: u64,
        w: &mut Walk,
    ) -> Result<bool> {
        let mut children: Vec<(u64, Option<Vec<u8>>)> = Vec::new();
        let mut chains: Vec<Chain> = Vec::new();
        let mut stamped: Vec<(u64, Vec<u8>)> = Vec::new();
        let leaf = {
            let pin = self.pw.fetch(p)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(p, "page of another tree"));
            }
            match page::page_type(&g) {
                Some(PageType::Inner) => {
                    let mut kids = vec![node::leftmost(&g)];
                    let mut seps: Vec<Vec<u8>> = Vec::new();
                    node::inner_entries(&g, |k, c| {
                        seps.push(k.to_vec());
                        kids.push(c);
                    })
                    .map_err(|e| self.corrupt(p, &e))?;
                    let mut seps = seps.into_iter();
                    children = kids
                        .into_iter()
                        .map(|c| (c, seps.next().or_else(|| upper.map(<[u8]>::to_vec))))
                        .collect();
                    false
                }
                Some(PageType::Leaf) => {
                    node::leaf_entries(&g, |_, e| {
                        chains.extend(node::chain_of(e.value));
                        if e.stamps.deleted != 0 {
                            stamped.push((e.stamps.deleted, e.key.to_vec()));
                        }
                    })
                    .map_err(|e| self.corrupt(p, &e))?;
                    true
                }
                _ => return Err(self.corrupt(p, "not a tree page")),
            }
        };
        if leaf {
            let pages = 1 + chains.iter().map(|c| c.pages()).sum::<u64>();
            if w.freed > 0 && w.freed + pages + w.reserve > budget {
                return Ok(false);
            }
            for (deleted, key) in stamped {
                self.garbage_delete(deleted, tree.id, &key)?;
            }
            for c in chains {
                self.free_overflow(c)?;
            }
            self.free_page(p)?;
            w.freed += pages;
            return Ok(true);
        }
        for (c, u) in children {
            if let (Some(k), Some(u)) = (cursor, u.as_deref())
                && u <= k
            {
                continue;
            }
            if !self.free_walk(tree, c, u.as_deref(), cursor, budget, w)? {
                return Ok(false);
            }
            w.cursor = u;
        }
        self.free_page(p)?;
        w.freed += 1;
        Ok(true)
    }

    /// Frees every page of `tree`, its root too unless `keep_root`, with
    /// the garbage entries of its delete-stamped entries.
    fn free_pages(&mut self, tree: Tree, keep_root: bool) -> Result<()> {
        let mut stack = vec![tree.root];
        let mut pages = Vec::new();
        while let Some(p) = stack.pop() {
            if pages.len() as u64 > self.store.data.page_count() {
                return Err(self.corrupt(tree.root, "tree has more pages than the file"));
            }
            let pin = self.pw.fetch(p)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(p, "page of another tree"));
            }
            match page::page_type(&g) {
                Some(PageType::Inner) => {
                    stack.push(node::leftmost(&g));
                    node::inner_entries(&g, |_, c| stack.push(c))
                        .map_err(|e| self.corrupt(p, &e))?;
                }
                Some(PageType::Leaf) => {
                    let mut chains = Vec::new();
                    let mut stamped = Vec::new();
                    node::leaf_entries(&g, |_, e| {
                        chains.extend(node::chain_of(e.value));
                        if e.stamps.deleted != 0 {
                            stamped.push((e.stamps.deleted, e.key.to_vec()));
                        }
                    })
                    .map_err(|e| self.corrupt(p, &e))?;
                    drop(g);
                    drop(pin);
                    for (deleted, key) in stamped {
                        self.garbage_delete(deleted, tree.id, &key)?;
                    }
                    for c in chains {
                        self.free_overflow(c)?;
                    }
                }
                _ => return Err(self.corrupt(p, "not a tree page")),
            }
            if !(keep_root && p == tree.root) {
                pages.push(p);
            }
        }
        for p in pages {
            self.free_page(p)?;
        }
        Ok(())
    }

    /// Frees page `p`, which this batch has unlinked.
    fn free_page(&mut self, p: u64) -> Result<()> {
        self.pw.undo.freed.insert(p);
        self.free.free(p, self.batch, &mut self.pw)
    }

    /// Writes `value` to a new overflow chain and returns its first page.
    fn write_overflow(&mut self, tree: Tree, value: &[u8]) -> Result<u64> {
        let pages: Vec<u64> = (0..value.len().div_ceil(OVERFLOW_CAP))
            .map(|_| self.allocate())
            .collect::<Result<_>>()?;
        for (i, chunk) in value.chunks(OVERFLOW_CAP).enumerate() {
            let next = pages.get(i + 1).copied().unwrap_or(NONE);
            let pin = self.pw.create(pages[i])?;
            node::write_overflow(&mut pin.write()?, tree.id, next, chunk);
        }
        Ok(pages[0])
    }

    /// Frees the overflow chain `c`. It has exactly the pages its value's
    /// length needs, each once: a chain that ends early, goes on, or comes
    /// back to a page this batch has freed is corrupt, so a damaged link
    /// cannot make the walk run on (SQLite's `clearCellOverflow` counts the
    /// pages from the payload size too, R-SQLITE @ `7e4e637`
    /// `src/btree.c:7044-7110`).
    fn free_overflow(&mut self, c: Chain) -> Result<()> {
        let mut p = c.first;
        for _ in 0..c.pages() {
            if p == NONE {
                return Err(self.corrupt(c.first, "overflow chain ends early"));
            }
            if self.pw.undo.freed.contains(&p) {
                return Err(self.corrupt(p, "overflow page freed twice"));
            }
            let next = {
                let pin = self.pw.fetch(p)?;
                let g = pin.read()?;
                if page::page_type(&g) != Some(PageType::Overflow) {
                    return Err(self.corrupt(p, "not an overflow page"));
                }
                node::overflow(&g)
                    .ok_or_else(|| self.corrupt(p, "malformed overflow page"))?
                    .0
            };
            self.free_page(p)?;
            p = next;
        }
        if p != NONE {
            return Err(self.corrupt(c.first, "overflow chain longer than its value"));
        }
        Ok(())
    }

    /// Descends `tree` to the leaf for `key`, recording the path in
    /// `self.s.path`. The writer is alone, so no page on the way can have
    /// split or been deleted since its parent was read.
    fn descend(&mut self, tree: Tree, key: &[u8]) -> Result<()> {
        self.s.path.clear();
        let mut step = Step {
            page: tree.root,
            idx: 0,
        };
        loop {
            self.s.path.push(step);
            if self.s.path.len() > 64 {
                return Err(self.corrupt(tree.root, "tree deeper than 64 levels"));
            }
            let pin = self.pw.fetch(step.page)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id || node::is_deleted(&g) || node::beyond_high_key(&g, key) {
                return Err(self.corrupt(step.page, "page out of place on the writer's path"));
            }
            match page::page_type(&g) {
                Some(PageType::Leaf) => return Ok(()),
                Some(PageType::Inner) => {
                    let (idx, child) = node::inner_child(&g, key)
                        .ok_or_else(|| self.corrupt(step.page, "malformed inner page"))?;
                    step = Step { page: child, idx };
                }
                _ => return Err(self.corrupt(step.page, "not a tree page")),
            }
        }
    }

    /// Puts `value` under `key` in `tree`, unstamped.
    pub(super) fn put(&mut self, tree: Tree, key: &[u8], value: &[u8]) -> Result<()> {
        self.put_stamped(tree, key, value, Stamps::NONE)
    }

    /// Applies `change` for `key` to the leaf at the end of the path, in
    /// place while the leaf has room; when it has none, the leaf is
    /// rewritten without the `created_ts` at or below the batch's freeze
    /// horizon (TS-14: stamps are frozen when a page is next rewritten;
    /// [`node::leaf_change`]), and only a leaf that is then still full is
    /// split. A change made is logged as its leaf record, with every input
    /// of [`node::leaf_change`], the horizon it ran with included (0: in
    /// place), so that redo repeats it (TS-09 Determinism). Returns the
    /// outcome and whether the leaf is now empty.
    ///
    /// PERF (rmp #500): a stamp at or below the horizon reads as none, so
    /// it costs only its bytes until the leaf needs them. Dropping it at
    /// the leaf's next change rewrote the whole leaf in nearly every small
    /// commit, since the horizon passes a commit's stamps as soon as the
    /// next one runs: 38 % of the CPU of the LDBC SNB updates. PostgreSQL
    /// likewise leaves old tuples unfrozen, and freezes them with a prune
    /// that writes the page anyway (R-PG @ `0fd30e2`
    /// `src/backend/access/heap/pruneheap.c:754`, `heap_page_will_freeze`).
    fn change_leaf(&mut self, key: &[u8], change: Change<'_>) -> Result<(Applied, bool)> {
        let leaf = self.s.path.last().expect("path holds the leaf").page;
        // The record's length does not depend on the horizon.
        let mut rec = Encoded::leaf(leaf, 0, key, change);
        self.pw.make_room(rec.len())?;
        let pin = self.pw.change_logged(leaf)?;
        let mut g = pin.write()?;
        #[cfg(test)]
        if eager_freeze() && self.freeze != 0 {
            let (es, enc) = (&mut self.s.es, &mut self.s.enc);
            let dropped = node::leaf_change(&mut g, key, change, es, enc, self.freeze)
                .ok_or_else(|| self.corrupt(leaf, "malformed leaf"))?;
            if matches!(dropped, Applied::Done(_)) {
                rec = Encoded::leaf(leaf, self.freeze, key, change);
                self.pw.log(leaf, &mut g, &rec);
            }
            measured::count(page::tree(&g), 1, 0);
            return Ok((dropped, node::count(&g) == 0));
        }
        let mut applied = node::leaf_apply(&mut g, key, change, &mut self.s.enc);
        if applied == Some(Applied::Full) && self.freeze != 0 {
            let (es, enc) = (&mut self.s.es, &mut self.s.enc);
            rec = Encoded::leaf(leaf, self.freeze, key, change);
            applied = node::leaf_change(&mut g, key, change, es, enc, self.freeze);
            #[cfg(test)]
            if matches!(applied, Some(Applied::Done(_))) {
                SPARED.with(|c| c.set(c.get() + 1));
            }
        }
        let applied = applied.ok_or_else(|| self.corrupt(leaf, "malformed leaf"))?;
        if matches!(applied, Applied::Done(_)) {
            self.pw.log(leaf, &mut g, &rec);
        }
        #[cfg(test)]
        if !matches!(applied, Applied::NotFound) {
            measured::count(page::tree(&g), 1, 0);
        }
        Ok((applied, node::count(&g) == 0))
    }

    /// Puts `value` under `key` in `tree` with `stamps`.
    ///
    /// A stamped put, whose `created_ts` is the commit timestamp `c`, over
    /// an existing entry keeps that entry as a version entry (TS-06
    /// Version entries, design D1), in this order: it reads the current
    /// entry, inserts the version entry, then overwrites the current entry
    /// ([`Apply::keep_version`]). The version entry takes over the replaced
    /// value's overflow chain, which is therefore not freed here.
    pub(super) fn put_stamped(
        &mut self,
        tree: Tree,
        key: &[u8],
        value: &[u8],
        stamps: Stamps,
    ) -> Result<()> {
        let first = if value.len() > MAX_INLINE {
            Some(self.write_overflow(tree, value)?)
        } else {
            None
        };
        let stored = match first {
            Some(first) => Value::Overflow {
                len: value.len() as u64,
                first,
            },
            None => Value::Inline(value),
        };
        let kept = if stamps.created != 0 {
            self.keep_version(tree, key, stamps.created)?
        } else {
            None
        };
        #[cfg(test)]
        if kept.is_some()
            && let Some(hook) = self
                .store
                .trees
                .after_version
                .lock()
                .unwrap_or_else(crate::sync::PoisonError::into_inner)
                .as_ref()
        {
            hook(&self.store, tree, key);
        }
        self.descend(tree, key)?;
        let leaf = self.s.path.last().expect("path holds the leaf").page;
        let (applied, _) = self.change_leaf(key, Change::Put(stored, stamps))?;
        let freed = match applied {
            Applied::Done(freed) => freed,
            Applied::Full => self.split_apply(tree, key, Change::Put(stored, stamps))?,
            Applied::NotFound => return Err(self.corrupt(leaf, "a put found nothing to apply")),
        };
        match kept {
            // The version entry owns the chain now.
            Some(chain) if chain == freed => {}
            Some(_) => {
                return Err(self.corrupt(leaf, "the replaced entry changed under the latch"));
            }
            None => {
                if let Some(f) = freed {
                    self.free_overflow(f)?;
                }
            }
        }
        Ok(())
    }

    /// Steps 1 and 2 of the apply order of a stamped put of `key` in
    /// `tree` by the commit at `c` (TS-06 Version entries): reads the
    /// current entry and, if there is one, inserts its version entry, key
    /// `key ‖ BE64(u64::MAX − c)`, with its value or overflow reference
    /// and stamps `(created, deleted)`: its own delete stamp if it has one,
    /// else `c`. A concurrent reader with a snapshot below `c` finds a
    /// visible entry at every point: the current entry until step 3
    /// overwrites it, the version entry after (PostgreSQL likewise
    /// inserts the new tuple before it sets the old one's `xmax`, R-PG
    /// `src/backend/access/heap/heapam.c:4234-4242`, `heap_update`).
    /// Returns `None` if `key` has no entry, else `Some` of the overflow
    /// chain the version entry took over.
    fn keep_version(&mut self, tree: Tree, key: &[u8], c: u64) -> Result<Option<Option<Chain>>> {
        self.descend(tree, key)?;
        let leaf = self.s.path.last().expect("path holds the leaf").page;
        let (chain, stamps) = {
            let pin = self.pw.fetch(leaf)?;
            let g = pin.read()?;
            let Some(found) = node::leaf_get(&g, key, &mut self.s.key) else {
                return Err(self.corrupt(leaf, "malformed leaf"));
            };
            match found {
                Found::Miss => return Ok(None),
                Found::Hit(Value::Inline(v), st) => {
                    self.s.old.clear();
                    self.s.old.extend_from_slice(v);
                    (None, st)
                }
                Found::Hit(v @ Value::Overflow { .. }, st) => (node::chain_of(v), st),
            }
        };
        if stamps.version {
            return Err(self.corrupt(leaf, "a version entry under a base key"));
        }
        let vst = Stamps {
            // The current entry may keep a stamp that its leaf's next
            // rewrite drops ([`Self::change_leaf`]); a new entry starts
            // without it, so that it takes no room in a leaf that splits.
            created: if stamps.created <= self.freeze {
                0
            } else {
                stamps.created
            },
            deleted: if stamps.deleted != 0 {
                stamps.deleted
            } else {
                c
            },
            version: true,
        };
        let vkey = super::version_key(key, c);
        let old = std::mem::take(&mut self.s.old);
        let value = match chain {
            Some(Chain { first, len }) => Value::Overflow { len, first },
            None => Value::Inline(&old),
        };
        let r = self.insert_new(tree, &vkey, value, vst);
        self.s.old = old;
        r?;
        // The delete stamp moves with the entry: so does its garbage entry
        // (TS-14 Garbage tree).
        if stamps.deleted != 0 {
            self.garbage_delete(stamps.deleted, tree.id, key)?;
        }
        self.garbage_put(vst.deleted, tree, &vkey)?;
        Ok(Some(chain))
    }

    /// Inserts `key`, absent from `tree`, with `value` and `stamps`.
    fn insert_new(
        &mut self,
        tree: Tree,
        key: &[u8],
        value: Value<'_>,
        stamps: Stamps,
    ) -> Result<()> {
        self.descend(tree, key)?;
        let leaf = self.s.path.last().expect("path holds the leaf").page;
        let (applied, _) = self.change_leaf(key, Change::Put(value, stamps))?;
        let freed = match applied {
            Applied::Done(freed) => freed,
            Applied::Full => self.split_apply(tree, key, Change::Put(value, stamps))?,
            Applied::NotFound => return Err(self.corrupt(leaf, "a put found nothing to apply")),
        };
        if freed.is_some() {
            return Err(self.corrupt(leaf, "a version entry existed already"));
        }
        Ok(())
    }

    /// Removes `key` from `tree`, if present, and frees its leaf if that
    /// leaves it empty and TS-05 allows it.
    pub(super) fn delete(&mut self, tree: Tree, key: &[u8]) -> Result<()> {
        self.remove(tree, key).map(drop)
    }

    /// As [`Apply::delete`]; returns whether `key` was present.
    fn remove(&mut self, tree: Tree, key: &[u8]) -> Result<bool> {
        self.descend(tree, key)?;
        let (applied, empty) = self.change_leaf(key, Change::Delete)?;
        let freed = match applied {
            Applied::Done(freed) => freed,
            Applied::NotFound => return Ok(false),
            // Restart points moved and the leaf grew: split it (see
            // `node::leaf_decode_with`).
            Applied::Full => self.split_apply(tree, key, Change::Delete)?,
        };
        if let Some(f) = freed {
            self.free_overflow(f)?;
        }
        if empty {
            self.free_empty_leaf(tree)?;
        }
        Ok(true)
    }

    /// Sets the delete stamp of `key` in `tree` to `deleted`, keeping the
    /// entry (TS-14); nothing if `key` is absent. The garbage entry of the
    /// stamp is added, and that of a delete stamp it replaces removed
    /// (TS-14 Garbage tree).
    pub(super) fn restamp(&mut self, tree: Tree, key: &[u8], deleted: u64) -> Result<()> {
        self.descend(tree, key)?;
        let before = {
            let leaf = self.s.path.last().expect("path holds the leaf").page;
            let pin = self.pw.fetch(leaf)?;
            let g = pin.read()?;
            match node::leaf_get(&g, key, &mut self.s.key)
                .ok_or_else(|| self.corrupt(leaf, "malformed leaf"))?
            {
                Found::Miss => None,
                Found::Hit(_, st) => Some(st.deleted),
            }
        };
        let (applied, _) = self.change_leaf(key, Change::Restamp(deleted))?;
        match applied {
            Applied::Done(_) | Applied::NotFound => {}
            // The encoding of an entry grew, or restart points moved under
            // a frozen rewrite: split it.
            Applied::Full => {
                self.split_apply(tree, key, Change::Restamp(deleted))?;
            }
        }
        match before {
            Some(old) if old != deleted => {
                if old != 0 {
                    self.garbage_delete(old, tree.id, key)?;
                }
                self.garbage_put(deleted, tree, key)
            }
            _ => Ok(()),
        }
    }

    /// Splits the leaf at the end of `self.s.path`, which cannot take
    /// `change` for `key`, and inserts the separator above. Returns the
    /// overflow chain of a replaced or removed value.
    fn split_apply(&mut self, tree: Tree, key: &[u8], change: Change<'_>) -> Result<Option<Chain>> {
        let path = std::mem::take(&mut self.s.path);
        let r = self.split_apply_on(tree, &path, key, change);
        self.s.path = path;
        r
    }

    fn split_apply_on(
        &mut self,
        tree: Tree,
        path: &[Step],
        key: &[u8],
        change: Change<'_>,
    ) -> Result<Option<Chain>> {
        // Pin the whole path first (TS-16 step 6), so the latches below are
        // taken on pages already in the pool.
        let pins: Vec<PinnedPage<'a>> = path
            .iter()
            .map(|s| self.pw.fetch(s.page))
            .collect::<Result<_>>()?;
        let k = path.len() - 1;
        let leaf = path[k].page;
        self.pw.mark(leaf)?;
        let mut g = pins[k].write()?;
        let freed = match node::leaf_decode_with(&g, key, change, &mut self.s.es, self.freeze)
            .ok_or_else(|| self.corrupt(leaf, "malformed leaf"))?
        {
            Edit::Done(freed) => freed,
            Edit::NotFound => return Err(self.corrupt(leaf, "a split found nothing to apply")),
        };
        let hk = node::high_key(&g).map(<[u8]>::to_vec);
        let right = node::right(&g);
        let n = self.s.es.len();
        let s = node::leaf_split_point(&self.s.es, right == NONE, hk.as_ref().map_or(0, Vec::len))
            .ok_or_else(|| self.corrupt(leaf, "no split point fits"))?;
        let sep = node::separator(self.s.es.key(s - 1), self.s.es.key(s)).to_vec();
        let place = |high_key, right| Place {
            tree: tree.id,
            level: 0,
            high_key,
            right,
        };
        if k == 0 {
            // Root leaf: its entries move to two new pages; the root stays.
            let (a, b) = (self.allocate()?, self.allocate()?);
            self.fill_leaf(a, place(Some(&sep), b), 0..s)?;
            self.fill_leaf(b, place(None, NONE), s..n)?;
            self.s.pv.reset(a);
            self.s.pv.push(&sep, b);
            let root = Place {
                level: 1,
                ..place(None, NONE)
            };
            let ok = node::write_inner(&mut g, root, a, &self.s.pv, 0..1);
            debug_assert!(ok);
            return Ok(freed);
        }
        // Fill the new right page and link it, then rewrite the left page.
        let r = self.allocate()?;
        self.fill_leaf(r, place(hk.as_deref(), right), s..n)?;
        let ok = node::write_leaf(
            &mut g,
            place(Some(&sep), r),
            &self.s.es,
            0..s,
            &mut self.s.enc,
        );
        debug_assert!(ok, "split point checked to fit");
        self.insert_pivot(tree, path, &pins, k - 1, g, sep, r)?;
        Ok(freed)
    }

    /// Writes entries `range` of the scratch entries to the new leaf `p`.
    fn fill_leaf(&mut self, p: u64, at: Place<'_>, range: std::ops::Range<usize>) -> Result<()> {
        let pin = self.pw.create(p)?;
        let mut g = pin.write()?;
        let ok = node::write_leaf(&mut g, at, &self.s.es, range, &mut self.s.enc);
        debug_assert!(ok, "split point checked to fit");
        Ok(())
    }

    /// Inserts `(sep, new_child)` after the child at `path[k + 1]` in the
    /// inner page `path[k]`, splitting upwards as needed. `child` is the
    /// exclusive latch of the page that split; it is released only once the
    /// parent's latch is held (TS-06).
    #[expect(
        clippy::too_many_arguments,
        reason = "the split state: path, its pins, level, held latch and pivot"
    )]
    fn insert_pivot<'p>(
        &mut self,
        tree: Tree,
        path: &[Step],
        pins: &'p [PinnedPage<'a>],
        mut k: usize,
        child: crate::sync::RwLockWriteGuard<'p, Box<[u8]>>,
        mut sep: Vec<u8>,
        mut new_child: u64,
    ) -> Result<()> {
        let mut child = child;
        loop {
            let parent = path[k].page;
            let pos = path[k + 1].idx;
            self.pw.mark(parent)?;
            let mut pg = pins[k].write()?;
            drop(child);
            node::inner_decode(&pg, &mut self.s.pv)
                .ok_or_else(|| self.corrupt(parent, "malformed inner page"))?;
            self.s.pv.insert_after_child(pos, &sep, new_child);
            let level = node::level(&pg);
            let hk = node::high_key(&pg).map(<[u8]>::to_vec);
            let right = node::right(&pg);
            let place = |high_key, right| Place {
                tree: tree.id,
                level,
                high_key,
                right,
            };
            let n = self.s.pv.len();
            let leftmost = self.s.pv.child(0);
            if node::write_inner(
                &mut pg,
                place(hk.as_deref(), right),
                leftmost,
                &self.s.pv,
                0..n,
            ) {
                return Ok(());
            }
            let m = node::inner_split_point(&self.s.pv, hk.as_ref().map_or(0, Vec::len))
                .ok_or_else(|| self.corrupt(parent, "no inner split point fits"))?;
            let up = self.s.pv.key(m).to_vec();
            let right_leftmost = self.s.pv.child(m + 1);
            if k == 0 {
                // Root: both halves move to new pages; the root stays.
                let (a, b) = (self.allocate()?, self.allocate()?);
                self.fill_inner(a, place(Some(&up), b), leftmost, 0..m)?;
                self.fill_inner(b, place(None, NONE), right_leftmost, m + 1..n)?;
                self.s.pv2.reset(a);
                self.s.pv2.push(&up, b);
                let root = Place {
                    level: level + 1,
                    ..place(None, NONE)
                };
                let ok = node::write_inner(&mut pg, root, a, &self.s.pv2, 0..1);
                debug_assert!(ok);
                return Ok(());
            }
            let r = self.allocate()?;
            self.fill_inner(r, place(hk.as_deref(), right), right_leftmost, m + 1..n)?;
            let ok = node::write_inner(&mut pg, place(Some(&up), r), leftmost, &self.s.pv, 0..m);
            debug_assert!(ok, "split point checked to fit");
            child = pg;
            sep = up;
            new_child = r;
            k -= 1;
        }
    }

    /// Writes keys `range` of the scratch pivots to the new inner page `p`.
    fn fill_inner(
        &mut self,
        p: u64,
        at: Place<'_>,
        leftmost: u64,
        range: std::ops::Range<usize>,
    ) -> Result<()> {
        let pin = self.pw.create(p)?;
        let mut g = pin.write()?;
        let ok = node::write_inner(&mut g, at, leftmost, &self.s.pv, range);
        debug_assert!(ok, "split point checked to fit");
        Ok(())
    }

    /// The left sibling of the page at `path[j]`: the right-most page at
    /// its level of the subtree just left of it, or `None` if it is the
    /// left-most page of its level.
    fn left_sibling(&self, path: &[Step], j: usize) -> Result<Option<u64>> {
        let Some(a) = (1..=j).rev().find(|&i| path[i].idx > 0) else {
            return Ok(None);
        };
        // Child `idx - 1` of `path[a - 1]`, then right-most children down.
        let mut p = {
            let pin = self.pw.fetch(path[a - 1].page)?;
            let g = pin.read()?;
            let idx = path[a].idx - 1;
            if idx == 0 {
                node::leftmost(&g)
            } else {
                let mut child = None;
                let mut i = 0;
                node::inner_entries(&g, |_, c| {
                    i += 1;
                    if i == idx {
                        child = Some(c);
                    }
                })
                .map_err(|e| self.corrupt(path[a - 1].page, &e))?;
                child.ok_or_else(|| self.corrupt(path[a - 1].page, "child index out of range"))?
            }
        };
        for _ in a..j {
            let pin = self.pw.fetch(p)?;
            let g = pin.read()?;
            let mut last = node::leftmost(&g);
            node::inner_entries(&g, |_, c| last = c).map_err(|e| self.corrupt(p, &e))?;
            p = last;
        }
        Ok(Some(p))
    }

    /// Frees the empty leaf at the end of `self.s.path`, with the chain of
    /// inner pages above it left without children (TS-05 Underflow): the
    /// top of that chain is removed from its parent, which gives its key
    /// range to its right sibling; each page is unlinked from its left
    /// sibling, keeps its right link and is marked deleted. As in
    /// PostgreSQL, the last child of a parent is kept unless it is the only
    /// one, so neither the root nor the right-most page of a level is ever
    /// freed (R-PG `src/backend/access/nbtree/README`, "Deleting entire
    /// pages").
    fn free_empty_leaf(&mut self, tree: Tree) -> Result<()> {
        let path = std::mem::take(&mut self.s.path);
        let r = self.free_empty_leaf_on(tree, &path);
        self.s.path = path;
        r
    }

    fn free_empty_leaf_on(&mut self, tree: Tree, path: &[Step]) -> Result<()> {
        if path.len() < 2 {
            return Ok(());
        }
        // The top of the chain to free.
        let mut t = path.len() - 1;
        loop {
            let keys = {
                let pin = self.pw.fetch(path[t - 1].page)?;
                let g = pin.read()?;
                node::count(&g)
            };
            if keys == 0 {
                if t == 1 {
                    return Ok(()); // the root keeps its only child
                }
                t -= 1;
                continue;
            }
            if path[t].idx == keys {
                return Ok(()); // the last child of its parent stays
            }
            break;
        }
        #[cfg(test)]
        measured::count(tree.id, 0, 1);
        let lefts: Vec<Option<u64>> = (t..path.len())
            .map(|j| self.left_sibling(path, j))
            .collect::<Result<_>>()?;
        // Remove the top from its parent: its range passes to the right.
        let parent = path[t - 1].page;
        {
            let pin = self.pw.change(parent)?;
            let mut g = pin.write()?;
            node::inner_decode(&g, &mut self.s.pv)
                .ok_or_else(|| self.corrupt(parent, "malformed inner page"))?;
            self.s.pv.remove_child_into_right(path[t].idx);
            let (level, right) = (node::level(&g), node::right(&g));
            let hk = node::high_key(&g).map(<[u8]>::to_vec);
            let n = self.s.pv.len();
            let leftmost = self.s.pv.child(0);
            let at = Place {
                tree: tree.id,
                level,
                high_key: hk.as_deref(),
                right,
            };
            let ok = node::write_inner(&mut g, at, leftmost, &self.s.pv, 0..n);
            debug_assert!(ok, "removing a key always fits");
        }
        for (j, left) in (t..path.len()).zip(lefts) {
            let p = path[j].page;
            let right = {
                let pin = self.pw.change(p)?;
                let mut g = pin.write()?;
                node::mark_deleted(&mut g);
                node::right(&g)
            };
            if let Some(l) = left {
                let pin = self.pw.change(l)?;
                let mut g = pin.write()?;
                if node::right(&g) != p {
                    return Err(self.corrupt(l, "left sibling does not link to the freed page"));
                }
                node::set_right(&mut g, right);
            }
            self.free_page(p)?;
        }
        Ok(())
    }
}

/// The fields of page 0 that `HDR_SET` sets, in field order (TS-09
/// Records; [`Header::write_fields`] offsets 40 to 72).
fn header_fields(h: &Header) -> [u64; 5] {
    [
        h.free_list_head,
        h.next_tree_id,
        h.page_count,
        h.free_list_tail,
        h.free_pages,
    ]
}

/// Tests only: the leaf changes and the removals of a child (a removing
/// delete that freed pages) the writer made, per tree, on this thread.
#[cfg(test)]
pub(crate) mod measured {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    thread_local! {
        static COUNTS: RefCell<BTreeMap<u64, (u64, u64)>> = const { RefCell::new(BTreeMap::new()) };
    }

    pub(super) fn count(tree: u64, changes: u64, removals: u64) {
        COUNTS.with(|c| {
            let mut c = c.borrow_mut();
            let e = c.entry(tree).or_default();
            e.0 += changes;
            e.1 += removals;
        });
    }

    thread_local! {
        static REUSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// Counts a page that a batch freed and then took again.
    pub(crate) fn reused() {
        REUSED.with(|r| r.set(r.get() + 1));
    }

    /// Takes the pages freed and taken again in one batch so far.
    pub(crate) fn take_reused() -> u64 {
        REUSED.with(|r| r.replace(0))
    }

    /// Takes the counts so far: tree → (leaf changes, removals).
    pub(crate) fn take() -> BTreeMap<u64, (u64, u64)> {
        COUNTS.with(|c| std::mem::take(&mut *c.borrow_mut()))
    }
}

/// Pages a batch fetches at once besides a split's path (rmp #135): the
/// page a split fills, the free-list trunk an allocation reads, the page a
/// first change copies, and a reader's step (directory or stamp lookup).
const PINS: u64 = 4;

/// What garbage collection removes for one garbage-tree entry: the entry it
/// names and the key of the garbage-tree entry itself.
pub(crate) type Collected<'k> = (Option<(Tree, &'k [u8])>, &'k [u8]);

/// The proven bounds of one write batch ([`Store::batch_bounds`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bounds {
    /// Pages the batch can take.
    pub(crate) pages: u64,
    /// Page copies the batch can take.
    pub(crate) copies: u64,
    /// Frames the batch can hold at once.
    pub(crate) frames: u64,
}

/// The leaf changes of one tree ([`LeafChanges`]).
#[derive(Debug, Clone, Copy)]
struct TreeChanges {
    tree: Tree,
    /// Leaf changes.
    changes: u64,
    /// Removing deletes: unstamped deletes, which may free the leaf they
    /// empty and the chain above it.
    removals: u64,
}

/// The leaf changes a set of writes makes, per tree, and the pages they
/// take besides splits (rmp #87, #130, #135). Per write:
///
/// - a stamped put: 2 in its tree (the version entry and the overwrite,
///   [`Apply::put_stamped`]); 2 in the garbage tree, one removing (the
///   garbage entry of a replaced entry's delete stamp goes, the version
///   entry's comes, [`Apply::keep_version`]);
/// - a stamped delete: 1 in its tree; 2 in the garbage tree, one removing
///   (the old delete stamp's entry goes, the new one's comes,
///   [`Apply::restamp`]);
/// - an unstamped put: 1; an unstamped delete: 1, removing;
/// - a tree creation: 1 in the directory.
///
/// Extra pages: the overflow chain of a new value longer than
/// [`node::MAX_INLINE`], two per unstamped write, two per creation.
#[derive(Debug, Default)]
pub(crate) struct LeafChanges {
    trees: std::collections::BTreeMap<u64, TreeChanges>,
    extra: u64,
}

impl LeafChanges {
    fn count(&mut self, tree: Tree, changes: u64, removals: u64) {
        let t = self.trees.entry(tree.id).or_insert(TreeChanges {
            tree,
            changes: 0,
            removals: 0,
        });
        t.changes += changes;
        t.removals += removals;
    }

    /// Counts write `w`; `garbage` is the garbage tree, if known.
    pub(crate) fn add(&mut self, w: &Write<'_>, garbage: Option<Tree>) {
        let garbage = garbage.filter(|g| g.id != w.tree.id);
        match (w.value, w.stamp) {
            (Some(v), s) => {
                if s == 0 {
                    self.count(w.tree, 1, 0);
                    self.extra += 2;
                } else {
                    self.count(w.tree, 2, 0);
                    if let Some(g) = garbage {
                        self.count(g, 2, 1);
                    }
                }
                if v.len() > node::MAX_INLINE {
                    self.extra += (v.len() as u64).div_ceil(node::OVERFLOW_CAP as u64);
                }
            }
            (None, 0) => {
                self.count(w.tree, 1, 1);
                self.extra += 2;
            }
            (None, _) => {
                self.count(w.tree, 1, 0);
                if let Some(g) = garbage {
                    self.count(g, 2, 1);
                }
            }
        }
    }

    /// Counts `n` tree creations.
    pub(crate) fn add_creates(&mut self, n: u64) {
        if n > 0 {
            self.count(super::DIRECTORY, n, 0);
            self.extra += 2 * n;
        }
    }

    /// Leaf changes and removing deletes counted in tree `id` (tests).
    #[cfg(test)]
    pub(crate) fn of(&self, id: u64) -> (u64, u64) {
        self.trees
            .get(&id)
            .map_or((0, 0), |t| (t.changes, t.removals))
    }
}

/// The most root splits a tree of height `height` can take while
/// `changes` leaf changes are applied to it (rmp #135, DECISION on the
/// growth bound): 0 without changes, else 1 + the number of k ≥ 2 with
/// N(k) ≤ `changes`, where N(k) = 7·3^(k−1) for `height` ≥ 2 and
/// 7·3^(k−2) for a leaf root.
///
/// Proof. (a) A leaf change splits at most one page per level, so it
/// inserts at most one separator into each level. (b) An inner page is
/// split at a balanced point that always fits ([`node::inner_split_point`]:
/// with T the body bytes of the overfull page, T ≤ 8 142 − hk + 1 036 for
/// a high key of hk bytes and cells of at most 1 036 bytes, the first key
/// at which the running total reaches T/2 lies in 1..n−1, and both halves
/// fit), so each half keeps at most T/2 ≤ 4 589 body bytes; to overflow
/// again, with a high key of at most 1 024 bytes, it needs more than
/// 2 529 more bytes: at least 3 separator insertions. A root after a root
/// split holds one key and no high key, and needs more than 7 106 more
/// bytes: at least 7 insertions. Removals only take bytes away, and the
/// insertions of distinct splits are distinct. (c) After the first root
/// split every page on the old root's level L and above, except the root,
/// was created by a split during the changes (the old root's entries move
/// to two new pages). So the k-th root split (k ≥ 2) needs 7 insertions
/// into the root, which are 7 splits on the level below it; each needs 3
/// insertions, which are splits one level lower; down to level L, that
/// is 7·3^(k−2) splits on L. If L is an inner level (`height` ≥ 2), they
/// need 7·3^(k−1) insertions into L, splits on level L − 1, each from a
/// distinct leaf change by (a). If L is the leaf level, the 7·3^(k−2)
/// splits are leaf splits, each from a distinct leaf change. ∎
pub(crate) fn root_splits_cap(height: u64, changes: u64) -> u64 {
    if changes == 0 {
        return 0;
    }
    let mut splits = 1;
    let mut need: u64 = if height >= 2 { 21 } else { 7 };
    while need <= changes {
        splits += 1;
        need = need.saturating_mul(3);
    }
    splits
}

/// Leaf changes of one write and `creates` creations ([`LeafChanges`]):
/// a stamped put makes 4, in at most 3 trees (its own, the garbage tree,
/// the directory), with at most one removing delete.
fn write_changes(creates: u64) -> u64 {
    4 + creates
}

/// The most pages ([`Bounds::pages`]) of a batch of one write and
/// `creates` creations in trees of height at most `height` before the
/// batch, whose new value is at most `longest` bytes.
fn write_pages_cap(height: u64, creates: u64, longest: usize) -> u64 {
    let m = write_changes(creates);
    let overflow = if longest > node::MAX_INLINE {
        (longest as u64).div_ceil(node::OVERFLOW_CAP as u64)
    } else {
        0
    };
    // At most 3 trees, each with at most `root_splits_cap(1, m)` root
    // splits; at most one removing delete.
    m * (height.max(2) - 1) + m / 2 + 6 * root_splits_cap(1, m) + 1 + overflow + 2 + 2 * creates
}

/// The most page copies of a batch of one write and `creates` creations in
/// trees of height at most `height`, whose new value is at most `longest`
/// bytes: [`Store::copy_bound`] of such a batch is at most this (rmp #130,
/// #135). With Σ m_t ≤ M = 4 + `creates` in at most 3 trees and at most one
/// removing delete, Σ_t (1 + (m_t + 2 r_t)(h_t − 1)) ≤ 3 + (M + 2)(height
/// − 1), and B ≤ [`write_pages_cap`].
pub(crate) fn copy_cap(height: u64, creates: u64, longest: usize) -> u64 {
    let m = write_changes(creates);
    let pages = write_pages_cap(height, creates, longest);
    1 + 3 + (m + 2) * (height.max(1) - 1) + 2 + pages / TRUNK_ENTRIES
}

/// The most frames ([`Bounds::frames`]) a batch of one write and `creates`
/// creations in trees of height at most `height` holds at once, whose new
/// value is at most `longest` bytes (rmp #135).
pub(crate) fn frame_cap(height: u64, creates: u64, longest: usize) -> u64 {
    let m = write_changes(creates);
    copy_cap(height, creates, longest)
        + write_pages_cap(height, creates, longest)
        + height
        + root_splits_cap(1, m)
        + PINS
}
