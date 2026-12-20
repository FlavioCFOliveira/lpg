//! The pull-based leaf scan under every tree scan (TS-05 Reuse, TS-06
//! Concurrent readers, TS-14 Cursors; design D9).
//!
//! A [`LeafScan`] holds the copied entries of one leaf, its position in
//! the key space and the right link it recorded, and returns one entry per
//! [`LeafScan::next`] call. It keeps a detached page-reuse registration
//! while it reads, and every [`REREGISTER_LEAVES`] leaves it withdraws
//! that registration, registers again and descends from its position
//! instead of following the right link, so a long scan does not hold the
//! reuse fence for its whole length (m7).
//!
//! References (pattern, no code copied):
//! - PostgreSQL's B-tree scan returns one item per `_bt_next` call from the
//!   items of one leaf copied under its lock, and steps to the recorded
//!   right link only when they are used up (R-PG @ `71e406c`
//!   `src/backend/access/nbtree/nbtsearch.c:1593-1622`;
//!   `src/backend/access/nbtree/README:88-101`). It drops its leaf pin
//!   between pages when it can, because a held pin blocks VACUUM for as
//!   long as the scan stays open (`README:450-455`); the periodic
//!   re-registration serves the same purpose.
//! - redb's range cursor is a lazy, pull-based state machine
//!   (`Uninitialized`, `Active`, `Exhausted`) that reads one page at a time
//!   (`/tmp/redb` @ `2007711` `src/tree_store/btree_cursor_range.rs:14-19,
//!   48, 255`), and Turso's B-tree cursor likewise returns one record per
//!   `get_next_record` call (`/tmp/turso` @ `1ce6968`
//!   `core/storage/btree.rs:1829`).

use super::node::{NONE, Value};
use super::{Copied, Pick, Stamps, Store, Tree, Visible, reported};
use crate::storage::error::Result;
use crate::storage::freelist::Detached;
use crate::storage::page::{self, PageType};
use crate::storage::pool::Ring;

/// An entry a scan returns: key, value and stamps, borrowed from the scan.
pub(crate) type Entry<'a> = (&'a [u8], &'a [u8], Stamps);

/// Leaves a scan reads under one page-reuse registration (TS-05 Reuse,
/// design D9).
pub(crate) const REREGISTER_LEAVES: u32 = 64;

/// Where a scan reads its next leaf.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// By descent from the position: the first leaf, and the first one
    /// after each new registration.
    Descend,
    /// By the right link recorded from the last leaf.
    Right(u64),
    /// Nowhere: the scan is done.
    Done,
}

/// The state of one pull-based scan of the keys with `prefix` at or above
/// a start key (module documentation). It borrows nothing: each call takes
/// the [`Store`], so a transaction cursor can own it. Its registration
/// must be withdrawn with [`LeafScan::release`]; [`Store::scan_from`] and
/// the transaction cursor do so when they end, also on unwinding.
pub(crate) struct LeafScan {
    tree: Tree,
    prefix: Vec<u8>,
    /// The position: every key below it has been passed.
    from: Vec<u8>,
    next: Next,
    copied: Copied,
    /// The index of the next copied entry to look at.
    at: usize,
    key_buf: Vec<u8>,
    /// The value of the last entry returned, when it is in an overflow
    /// chain.
    value: Vec<u8>,
    reg: Option<Detached>,
    /// Leaves read under the current registration.
    leaves: u32,
    /// Registrations taken (tests of the re-registration).
    registrations: u64,
    /// The ring of a bulk read ([`LeafScan::bulk_with`]).
    ring: Option<Ring>,
}

/// The heap buffers of a [`LeafScan`], kept by a transaction for its next
/// scan, so that a scan allocates nothing once its buffers have grown
/// (rmp #221).
#[derive(Default)]
pub(crate) struct ScanBufs {
    prefix: Vec<u8>,
    from: Vec<u8>,
    copied: Copied,
    key_buf: Vec<u8>,
    value: Vec<u8>,
}

impl ScanBufs {
    /// The bytes the buffers hold on the heap.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.prefix.capacity()
            + self.from.capacity()
            + self.copied.heap_bytes()
            + self.key_buf.capacity()
            + self.value.capacity()
    }
}

impl LeafScan {
    /// A scan of the keys of `tree` with `prefix` at or above `start`,
    /// which starts with `prefix`. It reads nothing until its first
    /// [`LeafScan::next`].
    pub(crate) fn new(tree: Tree, prefix: &[u8], start: &[u8]) -> LeafScan {
        LeafScan::with_bufs(tree, prefix, start, ScanBufs::default())
    }

    /// [`LeafScan::new`] in the buffers of an earlier scan
    /// ([`LeafScan::into_bufs`]).
    pub(crate) fn with_bufs(tree: Tree, prefix: &[u8], start: &[u8], b: ScanBufs) -> LeafScan {
        debug_assert!(start.starts_with(prefix));
        let ScanBufs {
            prefix: mut prefix_buf,
            mut from,
            mut copied,
            key_buf,
            value,
        } = b;
        prefix_buf.clear();
        prefix_buf.extend_from_slice(prefix);
        from.clear();
        from.extend_from_slice(start);
        copied.clear();
        LeafScan {
            tree,
            prefix: prefix_buf,
            from,
            next: Next::Descend,
            copied,
            at: 0,
            key_buf,
            value,
            reg: None,
            leaves: 0,
            registrations: 0,
            ring: None,
        }
    }

    /// The scan's buffers, for a later scan ([`LeafScan::with_bufs`]).
    /// The scan must have been released ([`LeafScan::release`]).
    pub(crate) fn into_bufs(mut self) -> ScanBufs {
        debug_assert!(self.reg.is_none(), "a scan released first");
        ScanBufs {
            prefix: std::mem::take(&mut self.prefix),
            from: std::mem::take(&mut self.from),
            copied: std::mem::take(&mut self.copied),
            key_buf: std::mem::take(&mut self.key_buf),
            value: std::mem::take(&mut self.value),
        }
    }

    /// Makes the scan a bulk read: it reads every page through a ring of
    /// the buffer pool (TS-08 Ring, [`crate::storage::pool::Pool::fetch_in`]),
    /// so a scan larger than the pool does not evict the pages others use.
    /// The ring continues `ring`, the ring of an earlier part of the same
    /// read (rmp #229): a whole-tree read is a cursor per
    /// chunk of 4 096 entries, about 20 pages, and a parallel scan a
    /// range of a few chunks, so a ring made per part never filled its 32
    /// frames and was never reused.
    pub(crate) fn bulk_with(mut self, ring: Option<Ring>) -> LeafScan {
        self.ring = Some(ring.unwrap_or_default());
        self
    }

    /// The scan's ring, for the next part of the same read
    /// ([`LeafScan::bulk_with`]).
    pub(crate) fn take_ring(&mut self) -> Option<Ring> {
        self.ring.take()
    }

    /// The next entry that `pick` takes, as `(key, value, stamps)`, or
    /// `None` when the scan is done or `pick` stopped it. `pick` decides
    /// from an entry's key and stamps, before its value is read, so a
    /// skipped value in an overflow chain is never read.
    ///
    /// # Errors
    ///
    /// As [`Store::get`]. The scan is not usable after an error.
    pub(crate) fn next(
        &mut self,
        store: &Store<'_>,
        pick: &mut impl FnMut(&[u8], Stamps) -> Pick,
    ) -> Result<Option<Entry<'_>>> {
        let i = loop {
            if self.at < self.copied.len() {
                let i = self.at;
                self.at += 1;
                let (k, _, st) = self.copied.get(i);
                match pick(k, st) {
                    Pick::Take => break i,
                    Pick::Skip => {}
                    Pick::Stop => {
                        self.finish(store);
                        return Ok(None);
                    }
                }
            } else if !self.fetch(store)? {
                return Ok(None);
            }
        };
        let (k, v, st) = self.copied.get(i);
        let v = match v {
            Value::Inline(v) => v,
            Value::Overflow { len, first } => {
                self.value.clear();
                store.read_overflow_in(
                    self.tree,
                    len,
                    first,
                    &mut self.value,
                    self.ring.as_mut(),
                )?;
                &self.value[..]
            }
        };
        Ok(Some((k, v, st)))
    }

    /// Reads the next leaf into the copy: by its right link, or by descent
    /// from the position after a new registration. Returns `false` when the
    /// scan is done.
    fn fetch(&mut self, store: &Store<'_>) -> Result<bool> {
        let right = match self.next {
            Next::Done => return Ok(false),
            Next::Right(p) if self.reg.is_some() && self.leaves < REREGISTER_LEAVES => Some(p),
            Next::Right(_) | Next::Descend => None,
        };
        self.at = 0;
        let next = match right {
            Some(page_no) => {
                let pin = store.pool.fetch_in(page_no, self.ring.as_mut())?;
                let g = pin.read()?;
                if page::page_type(&g) != Some(PageType::Leaf) || page::tree(&g) != self.tree.id {
                    return Err(store.corrupt(
                        page_no,
                        "right link to a page that is not a leaf of this tree",
                    ));
                }
                self.copied
                    .take(&g, &mut self.from, &self.prefix, &mut self.key_buf)
                    .ok_or_else(|| store.corrupt(page_no, "malformed leaf"))?
            }
            None => {
                // Every entry of the leaves read so far has been used: the
                // old registration protects nothing any more.
                self.release(store);
                let pool = store.pool;
                self.reg = Some(
                    store
                        .trees
                        .readers
                        .enter_detached(&store.trees.applied, Some(&|b| pool.reserve(b)))?,
                );
                self.registrations += 1;
                self.leaves = 0;
                let (copied, from, prefix, key_buf) = (
                    &mut self.copied,
                    &mut self.from,
                    &self.prefix,
                    &mut self.key_buf,
                );
                let start = from.clone();
                store.at_leaf_in(self.tree, &start, self.ring.as_mut(), |p, page_no| {
                    copied
                        .take(p, from, prefix, key_buf)
                        .ok_or_else(|| store.corrupt(page_no, "malformed leaf"))
                })?
            }
        };
        self.leaves += 1;
        self.next = match next {
            Some(p) if p != NONE => Next::Right(p),
            _ => Next::Done,
        };
        // A done leaf still holds entries to return.
        Ok(true)
    }

    /// Ends the scan: no more entries, and the registration is withdrawn.
    fn finish(&mut self, store: &Store<'_>) {
        self.next = Next::Done;
        self.at = self.copied.len();
        self.release(store);
    }

    /// Withdraws the page-reuse registration, if one is held. The next
    /// leaf, if any, is then read by descent from the position under a new
    /// registration.
    pub(crate) fn release(&mut self, store: &Store<'_>) {
        if let Some(r) = self.reg.take() {
            store.trees.readers.leave(r);
        }
    }

    /// The bytes the scan holds on the heap: its leaf copy and its value
    /// and key buffers (TS-14 Cursors, charged by the transaction cursor).
    pub(crate) fn heap_bytes(&self) -> u64 {
        (self.copied.heap_bytes()
            + self.key_buf.capacity()
            + self.value.capacity()
            + self.from.capacity()
            + self.prefix.capacity()) as u64
            + self.ring.as_ref().map_or(0, Ring::heap_bytes)
    }

    /// The registrations this scan has taken.
    pub(crate) fn registrations(&self) -> u64 {
        self.registrations
    }
}

/// The snapshot rule of a range scan (TS-06 Version entries): the keys
/// below `hi`, each base key reported once, with the first of its entries
/// that the snapshot sees ([`Visible`]); version entries report their base
/// key ([`SnapshotRule::reported`]).
pub(crate) struct SnapshotRule {
    vis: Visible,
    hi: Option<Vec<u8>>,
}

impl SnapshotRule {
    /// The rule of snapshot `s` for the keys below `hi` (`None`: no bound).
    pub(crate) fn new(s: u64, hi: Option<&[u8]>) -> SnapshotRule {
        SnapshotRule {
            vis: Visible::new(s),
            hi: hi.map(<[u8]>::to_vec),
        }
    }

    /// The decision for an entry with key `k` and stamps `st`. A current
    /// entry at or above `hi` stops the scan; each current entry passed
    /// counts as one entry read (PROFILE, rmp #45).
    pub(crate) fn pick(&mut self, k: &[u8], st: Stamps) -> Pick {
        // A version entry follows its base key, which was below `hi` if
        // the entry is taken.
        if !st.version {
            if self.hi.as_deref().is_some_and(|h| k >= h) {
                return Pick::Stop;
            }
            super::super::counters::entry();
        }
        self.vis.pick(k, st)
    }

    /// The current entries passed, visible or not.
    pub(crate) fn passed(&self) -> u64 {
        self.vis.passed
    }

    /// The key a snapshot scan reports for entry `k` it took.
    pub(crate) fn reported(k: &[u8], st: Stamps) -> &[u8] {
        reported(k, st)
    }
}

/// A [`LeafScan`] with the store it reads, which withdraws its
/// registration when dropped, also on unwinding: the guard of the
/// callback scans of [`Store`].
pub(crate) struct Scan<'s, 'e> {
    store: &'s Store<'e>,
    scan: LeafScan,
}

impl<'s, 'e> Scan<'s, 'e> {
    pub(crate) fn new(store: &'s Store<'e>, scan: LeafScan) -> Scan<'s, 'e> {
        Scan { store, scan }
    }

    /// [`LeafScan::next`].
    ///
    /// # Errors
    ///
    /// As [`LeafScan::next`].
    pub(crate) fn next(
        &mut self,
        pick: &mut impl FnMut(&[u8], Stamps) -> Pick,
    ) -> Result<Option<Entry<'_>>> {
        self.scan.next(self.store, pick)
    }

    /// The scan's ring, for the next part of the same read
    /// ([`LeafScan::bulk_with`]).
    pub(crate) fn take_ring(&mut self) -> Option<Ring> {
        self.scan.take_ring()
    }
}

impl Drop for Scan<'_, '_> {
    fn drop(&mut self) {
        self.scan.release(self.store);
    }
}
