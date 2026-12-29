//! The generic B+tree (TS-05, TS-06): every structure keeps its data in
//! trees of this one kind.
//!
//! - **Pages.** Slotted inner pages and compressed leaves ([`node`]);
//!   values above 2 048 bytes in overflow chains.
//! - **Directory.** Tree 0, rooted at page 1, maps each tree identifier to
//!   its root page, and holds the record of the pages each bulk build owns
//!   ([`bulk`]). A root never moves: a root split moves the root's
//!   entries into two new pages and leaves the root in place (SQLite
//!   `balance_deeper`, R-SQLITE `src/btree.c`), so a [`Tree`] handle stays
//!   valid for the tree's life.
//! - **Readers** (Lehman and Yao). Every page has a high key and a right
//!   link. A reader holds one page latch at a time and moves right when its
//!   key is at or above a page's high key or the page is marked deleted. A
//!   prefix scan copies the matching entries of one leaf under its latch,
//!   records the right link, releases the latch and continues there
//!   (PostgreSQL, R-PG `src/backend/access/nbtree/README:17-29, 88-110`).
//! - **Writer.** One at a time, under the write latch ([`Trees`]), which is
//!   the commit latch (TS-16). A split fills the new right page, links it,
//!   and only then latches the parent, holding the child latch until it has
//!   the parent latch (TS-06). Deletes never merge: an empty page is freed
//!   only as PostgreSQL frees one (TS-05 Underflow).
//! - **Page changes.** Every change goes through [`PageWriter`]. Before the
//!   first change of an existing page in a batch, it copies the page into
//!   memory reserved from the accountant, and, when the batch is logged,
//!   gives the page a page LSN in the open WAL group in the same latched
//!   write (TS-09, TS-16 step 6). A leaf change that does not split and a
//!   change of page 0's fields are logged as operation records; every other
//!   change, and a page's first change after the redo point, is logged as a
//!   full-page image when the batch ends (TS-09 Records, TS-10). A failed
//!   batch is undone from the copies ([`write`](mod@write)).
//!
//! Keys are byte strings compared byte-wise, at most 1 024 bytes (TS-05).

pub(crate) mod ahead;
pub(crate) mod bulk;
mod near;
pub(crate) mod node;
pub(crate) mod redo;
pub(crate) mod scan;
#[cfg(test)]
pub(crate) mod scan_check;
mod write;

#[cfg(test)]
pub(crate) mod tests;

use crate::sync::atomic::AtomicU64;
use crate::sync::{Mutex, MutexGuard};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};

pub(crate) use near::Nearby;
use node::{Encoder, Entries, Found, NONE, Pivots, Value};

pub(crate) use node::{Keys, Stamps};
pub(crate) use write::{FREE_BATCH_PAGES, LeafChanges, copy_cap, frame_cap};
#[cfg(test)]
pub(crate) use write::{SPARED, measured, root_splits_cap, with_eager_freeze};

use super::datafile::{Datafile, Header};
use super::error::{Error, Health, Result};
use super::freelist::{Cursors, FreeList, Readers, Registered};
use super::memory::Reservation;
use super::page::{self, PageType};
use super::pool::{PinnedPage, Pool, Ring};
use super::wal::record::Encoded;
use super::wal::{Counters, OpenGroup, Wal};
use crate::tx::status::Status;

pub(crate) use node::MAX_KEY;

/// The bytes a garbage-tree key puts before the key of its target: the
/// delete stamp and the tree identifier, 8 bytes big-endian each (TS-14
/// Garbage tree, design D6).
pub(crate) const GARBAGE_PREFIX: usize = 16;

/// Upper bound of a stamped tree's base key, in bytes (TS-05 Key size,
/// format version 2): [`MAX_KEY`] less the 8 bytes a version entry appends
/// to its base key (TS-06 Version entries, design D1) and the
/// [`GARBAGE_PREFIX`] bytes its garbage entry puts before that key (TS-14
/// Garbage tree, design D6).
pub(crate) const MAX_STAMPED_KEY: usize = MAX_KEY - 8 - GARBAGE_PREFIX;

/// The key-size check of a batch write (TS-05 Key size): any key is at
/// most [`MAX_KEY`] bytes, and the key of a stamped write, a write of the
/// transaction layer to a stamped tree, at most [`MAX_STAMPED_KEY`].
///
/// # Errors
///
/// [`Error::InvalidArgument`] for a longer key.
pub(crate) fn check_key_size(w: &Write<'_>) -> Result<()> {
    if w.key.len() > MAX_KEY {
        return Err(Error::InvalidArgument("key longer than 1 024 bytes"));
    }
    if w.stamp != 0 && w.key.len() > MAX_STAMPED_KEY {
        return Err(Error::InvalidArgument(
            "stamped key longer than 1 000 bytes",
        ));
    }
    Ok(())
}

/// The key of the version entry of `base` replaced by the commit at `r`:
/// `base ‖ BE64(u64::MAX − r)`, so the newest version sorts first, right
/// after `base` (TS-06 Version entries, design D1).
pub(crate) fn version_key(base: &[u8], r: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(base.len() + 8);
    k.extend_from_slice(base);
    k.extend_from_slice(&(u64::MAX - r).to_be_bytes());
    k
}

/// The base key of the version entry `key`: `key` less its last 8 bytes;
/// `None` for a key shorter than 8 bytes, which no version entry has.
pub(crate) fn version_base(key: &[u8]) -> Option<&[u8]> {
    key.len().checked_sub(8).map(|n| &key[..n])
}

/// The key of the garbage-tree entry of the entry `key` of tree `tree`
/// delete-stamped at `deleted` (TS-14 Garbage tree, design D6): `deleted`
/// and `tree`, 8 bytes big-endian each, then `key`. The entry of a tree
/// dropped at `deleted` has tree 0 ([`DIRECTORY`]) and the dropped tree's
/// identifier, 8 bytes big-endian, as its key.
pub(crate) fn garbage_key(deleted: u64, tree: u64, key: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(GARBAGE_PREFIX + key.len());
    k.extend_from_slice(&deleted.to_be_bytes());
    k.extend_from_slice(&tree.to_be_bytes());
    k.extend_from_slice(key);
    k
}

/// The delete stamp, tree identifier and target key of the garbage-tree
/// key `k` ([`garbage_key`]); `None` for a key shorter than
/// [`GARBAGE_PREFIX`] bytes.
pub(crate) fn decode_garbage_key(k: &[u8]) -> Option<(u64, u64, &[u8])> {
    let deleted = u64::from_be_bytes(k.get(..8)?.try_into().ok()?);
    let tree = u64::from_be_bytes(k.get(8..GARBAGE_PREFIX)?.try_into().ok()?);
    Some((deleted, tree, &k[GARBAGE_PREFIX..]))
}

/// What a scan does with an entry, decided from its key and stamps before
/// its value is read, so that a skipped value in an overflow chain is
/// never read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pick {
    /// Read the value and pass the entry on.
    Take,
    /// Pass over the entry.
    Skip,
    /// End the scan.
    Stop,
}

/// The snapshot rule of a scan (TS-06 Version entries): of the entries of
/// one base key, the current entry followed by its version entries from
/// newest to oldest, the first one visible to snapshot `s` is taken and
/// the others are skipped. A version entry whose current entry the scan
/// did not pass (its base key is below the scan's start) is skipped.
/// PostgreSQL walks a HOT chain the same way and returns its first member
/// visible to the snapshot (R-PG `src/backend/access/heap/heapam_indexscan.c:226-238`,
/// `heap_hot_search_buffer`).
struct Visible {
    s: u64,
    /// The key of the last current entry passed.
    base: Option<Vec<u8>>,
    /// An entry of `base` was taken.
    done: bool,
    /// Current entries passed.
    passed: u64,
}

impl Visible {
    fn new(s: u64) -> Visible {
        Visible {
            s,
            base: None,
            done: false,
            passed: 0,
        }
    }

    fn pick(&mut self, k: &[u8], st: Stamps) -> Pick {
        if !st.version {
            self.passed += 1;
            let b = self.base.get_or_insert_with(Vec::new);
            b.clear();
            b.extend_from_slice(k);
            self.done = st.visible_at(self.s);
        } else if self.done || self.base.as_deref() != version_base(k) {
            return Pick::Skip;
        } else {
            self.done = st.visible_at(self.s);
        }
        if self.done { Pick::Take } else { Pick::Skip }
    }
}

/// The key a snapshot read reports for an entry it took: the base key of a
/// version entry, else the key itself.
fn reported(k: &[u8], st: Stamps) -> &[u8] {
    if st.version {
        version_base(k).unwrap_or(k)
    } else {
        k
    }
}

/// A tree: its identifier and its root page, which never moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Tree {
    id: u64,
    root: u64,
}

impl Tree {
    /// A handle for tree `id` rooted at `root`, as the directory lists it.
    pub(crate) fn new(id: u64, root: u64) -> Tree {
        Tree { id, root }
    }

    /// The tree identifier.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// The root page.
    pub(crate) fn root(&self) -> u64 {
        self.root
    }
}

/// The tree directory: tree 0 at page 1 (TS-05).
pub(crate) const DIRECTORY: Tree = Tree { id: 0, root: 1 };

/// A tree that a batch creates: its identifier, drawn with
/// [`Store::draw_tree_id`], and how its leaves store keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NewTree {
    /// The tree identifier.
    pub(crate) id: u64,
    /// The key storage of its leaves.
    pub(crate) keys: Keys,
}

impl Tree {
    /// The handle of a tree that a transaction creates and whose root page
    /// is chosen when the commit applies it: root 0, which is the header
    /// page and never a tree's root ([`Store::apply_batch_new`]).
    pub(crate) fn pending(id: u64) -> Tree {
        Tree { id, root: 0 }
    }

    /// Whether this is the handle of a tree not yet created
    /// ([`Tree::pending`]).
    pub(crate) fn is_pending(&self) -> bool {
        self.root == 0
    }
}

/// The root page and drop timestamp of a directory entry: the root as 8
/// little-endian bytes, followed, once a commit has dropped the tree, by
/// that commit's timestamp as 8 more, the drop marker. Garbage collection
/// frees the tree's pages in steps once no snapshot below the drop remains
/// (TS-14); while it does, the marker is followed by the byte 1 and the
/// walk cursor ([`drop_cursor`]). `None` for a malformed entry.
pub(crate) fn decode_directory_entry(v: &[u8]) -> Option<(u64, u64)> {
    match v.len() {
        8 => Some((u64::from_le_bytes(v.try_into().ok()?), 0)),
        16.. => {
            let root = u64::from_le_bytes(v[..8].try_into().ok()?);
            let dropped = u64::from_le_bytes(v[8..16].try_into().ok()?);
            let tail_ok = v.len() == 16 || v[16] == 1;
            (dropped != 0 && tail_ok).then_some((root, dropped))
        }
        _ => None,
    }
}

/// The walk cursor of a dropped tree whose pages garbage collection is
/// freeing (TS-14 Freeing a dropped tree, design D6): every subtree whose
/// keys all lie below it has been freed, its pages included. `None` while
/// no page is freed yet, or for an entry that is not a drop marker.
pub(crate) fn drop_cursor(v: &[u8]) -> Option<&[u8]> {
    (v.len() > 16 && v[16] == 1).then(|| &v[17..])
}

/// A tree, its drop timestamp (0 if live) and, while garbage collection
/// frees it, its walk cursor ([`Store::tree_drop_state`]).
pub(crate) type DropState = (Tree, u64, Option<Vec<u8>>);

/// The directory entry of a tree rooted at `root`, dropped at `dropped`,
/// whose pages are freed below the walk cursor `cursor` ([`drop_cursor`]).
pub(crate) fn freeing_directory_entry(root: u64, dropped: u64, cursor: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(17 + cursor.len());
    v.extend_from_slice(&dropped_directory_entry(root, dropped));
    v.push(1);
    v.extend_from_slice(cursor);
    v
}

/// The directory entry of a tree rooted at `root` dropped by the commit at
/// `dropped`.
pub(crate) fn dropped_directory_entry(root: u64, dropped: u64) -> [u8; 16] {
    let mut v = [0u8; 16];
    v[..8].copy_from_slice(&root.to_le_bytes());
    v[8..].copy_from_slice(&dropped.to_le_bytes());
    v
}

/// One write of a batch (TS-16: `(tree, key, put value | delete)`).
///
/// With a `stamp` (TS-06 Stamps, TS-14), the write is the transaction
/// layer's: a put stores the entry with `created_ts` = `stamp` and no
/// delete stamp, keeping the entry it replaces as a version entry (TS-06
/// Version entries), and a delete sets the entry's `deleted_ts` to `stamp`,
/// keeping the entry until garbage collection removes it. Without one
/// (`stamp` 0), a put stores an unstamped entry and a delete removes the
/// entry: the Sprint 1 batches, the unstamped trees and garbage collection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Write<'a> {
    /// The tree written.
    pub(crate) tree: Tree,
    /// The key, at most [`MAX_KEY`] bytes.
    pub(crate) key: &'a [u8],
    /// The value to put, or `None` to delete.
    pub(crate) value: Option<&'a [u8]>,
    /// The commit timestamp the write stamps, or 0.
    pub(crate) stamp: u64,
}

/// How the undo of a batch restores one page it changed.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Saved {
    /// From copy number `.0`, which holds the page and its dirty state as
    /// they were in the pool before the batch.
    Copy(usize),
    /// A page the batch took that is free before and after the batch,
    /// whether or not it was in the pool. The tree never reads it again;
    /// only a reader that followed a link the batch wrote can reach it, so
    /// the undo keeps the image the batch wrote ([`PinnedPage::undo_keep`]).
    Free,
}

/// How the WAL covers the changes a logged batch made to one page (TS-09
/// Records, TS-10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cover {
    /// No record yet; holds the page LSN before the batch.
    Fresh(u64),
    /// The page's last change in the batch has its operation record.
    Logged,
    /// A full-page image of the page's final image is logged when the
    /// batch ends; later changes in the batch log nothing.
    Image,
}

/// One page a batch changed: how its undo restores it and how the WAL
/// covers its changes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Touched {
    saved: Saved,
    cover: Cover,
}

/// The undo state of one batch (TS-16 step 6): the pages it changed, in
/// first-change order, and the copy of each one that was in the pool.
#[derive(Default)]
pub(crate) struct Undo {
    /// How each changed page is restored and logged.
    touched: HashMap<u64, Touched>,
    /// Changed pages in first-change order.
    order: Vec<u64>,
    /// Page copies, one page each, with the page's dirty state before the
    /// batch.
    copies: Vec<(Box<[u8]>, bool)>,
    /// The accountant's bytes for `copies`.
    reserved: Option<Reservation>,
    /// Bytes reserved before the batch for its copies: a large commit's
    /// apply, after its commit point, takes its copies from here and never
    /// from the pool (rmp #130). The copies' bytes return here when the
    /// batch ends.
    prepaid: Option<Reservation>,
    /// Pages the batch took from the free list or the reserve.
    taken: Vec<u64>,
    /// Pages the batch freed: live again after an undo.
    freed: HashSet<u64>,
}

impl Undo {
    fn clear(&mut self) {
        self.touched.clear();
        self.order.clear();
        self.copies.clear();
        if let (Some(p), Some(r)) = (self.prepaid.as_mut(), self.reserved.take()) {
            p.absorb(r);
        }
        self.reserved = None;
        self.taken.clear();
        self.freed.clear();
    }
}

/// The WAL side of a logged batch: the open group, the WAL that writes
/// its frames out when its buffer fills, and the full-page horizon.
pub(crate) struct BatchLog<'p> {
    pub(crate) group: &'p mut OpenGroup,
    pub(crate) wal: &'p Wal,
    /// The full-page horizon (TS-10): a page whose LSN is at most this is
    /// logged as a full-page image on its first change.
    pub(crate) horizon: u64,
    /// Whether the full-page rule applies; only the TS-10 ablation tests
    /// turn it off (`TestPoints::no_fpi` of the WAL).
    pub(crate) fpi_rule: bool,
}

/// Gives access to the pages of a write batch and records each change: the
/// only path by which tree, free-list and header pages change.
pub(crate) struct PageWriter<'p> {
    pool: &'p Pool,
    data: &'p Datafile,
    undo: &'p mut Undo,
    header: bool,
    /// The WAL side when the batch is logged.
    log: Option<BatchLog<'p>>,
}

impl<'p> PageWriter<'p> {
    /// Pins page `p` for reading; records nothing.
    pub(crate) fn fetch(&self, p: u64) -> Result<PinnedPage<'p>> {
        self.pool.fetch(p)
    }

    /// Reserves a page from the accountant for one more copy.
    fn reserve_copy(&mut self) -> Result<()> {
        let page = page::PAGE_BYTES;
        let reservation = match self.undo.prepaid.as_mut() {
            Some(p) if p.bytes() >= page => p.split(page),
            _ => self.pool.reserve_page_copy()?,
        };
        match &mut self.undo.reserved {
            Some(r) => r.absorb(reservation),
            None => self.undo.reserved = Some(reservation),
        }
        Ok(())
    }

    /// The page LSN a page takes in a logged batch until its record is
    /// made: above the open group's start, so that eviction cannot write it
    /// before the group is durable (TS-09); 0 in an unlogged batch (tests).
    fn provisional_lsn(&self) -> u64 {
        self.log.as_ref().map_or(0, |l| l.group.provisional_lsn())
    }

    /// Records that page `p` changes in this batch, with its change logged
    /// as a full-page image when the batch ends. Before its first change,
    /// the page and its dirty state are copied into memory reserved from
    /// the accountant and, in a logged batch, the page is given a page LSN
    /// in the open group, in one write-latched step, so that eviction cannot
    /// write it before its group is durable (TS-09).
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the copy does not fit the cap; errors of
    /// [`Pool::fetch`].
    pub(crate) fn mark(&mut self, p: u64) -> Result<()> {
        if let Some(t) = self.undo.touched.get_mut(&p) {
            t.cover = Cover::Image;
            return Ok(());
        }
        self.first_change(p, false)
    }

    /// Records that page `p` changes in this batch by changes the caller
    /// logs as operation records ([`PageWriter::log`]): a leaf change that
    /// does not split, or page 0's fields. A page already changed in the
    /// batch keeps how it is covered.
    ///
    /// # Errors
    ///
    /// As [`PageWriter::mark`].
    fn mark_logged(&mut self, p: u64) -> Result<()> {
        if self.undo.touched.contains_key(&p) {
            return Ok(());
        }
        self.first_change(p, true)
    }

    /// The first change of page `p` in this batch: its copy, its cover and,
    /// in a logged batch, its provisional page LSN.
    fn first_change(&mut self, p: u64, logged: bool) -> Result<()> {
        self.reserve_copy()?;
        let pin = self.pool.fetch(p)?;
        let (mut g, was_dirty) = pin.write_noting_dirty()?;
        self.undo.copies.push((Box::from(&g[..]), was_dirty));
        let cover = if logged {
            Cover::Fresh(page::lsn(&g))
        } else {
            Cover::Image
        };
        self.undo.touched.insert(
            p,
            Touched {
                saved: Saved::Copy(self.undo.copies.len() - 1),
                cover,
            },
        );
        self.undo.order.push(p);
        if self.log.is_some() {
            page::set_lsn(&mut g, self.provisional_lsn());
        }
        Ok(())
    }

    /// Records and pins page `p`, which the caller is about to change.
    pub(crate) fn change(&mut self, p: u64) -> Result<PinnedPage<'p>> {
        self.mark(p)?;
        self.pool.fetch(p)
    }

    /// Records and pins page `p`, whose changes the caller logs as
    /// operation records ([`PageWriter::mark_logged`]).
    pub(crate) fn change_logged(&mut self, p: u64) -> Result<PinnedPage<'p>> {
        self.mark_logged(p)?;
        self.pool.fetch(p)
    }

    /// In a logged batch, makes room in the open group's buffer for a
    /// record of `need` bytes, before the caller latches the page it
    /// changes ([`Wal::make_room`]).
    ///
    /// # Errors
    ///
    /// As [`Wal::make_room`].
    pub(crate) fn make_room(&mut self, need: usize) -> Result<()> {
        match self.log.as_mut() {
            Some(l) => l.wal.make_room(l.group, need),
            None => Ok(()),
        }
    }

    /// In a logged batch, logs `rec`, a record that changes no page (TS-09
    /// Records), after making room for it; nothing otherwise.
    ///
    /// # Errors
    ///
    /// As [`Wal::make_room`].
    pub(crate) fn log_record(&mut self, rec: &Encoded<'_>) -> Result<()> {
        if let Some(l) = self.log.as_mut() {
            l.wal.make_room(l.group, rec.len())?;
            l.group.append(rec);
        }
        Ok(())
    }

    /// Logs `rec`, the operation record of the change just made to page
    /// `p`, whose write latch the caller holds as `g`, and sets the page
    /// LSN to the record's end. Nothing is logged when the batch is not
    /// logged, or when the page is covered by a full-page image: already,
    /// or now, because this is its first change after the full-page
    /// horizon (TS-10). The caller made room for the record
    /// ([`PageWriter::make_room`]).
    pub(crate) fn log(&mut self, p: u64, g: &mut [u8], rec: &Encoded<'_>) {
        let Some(l) = self.log.as_mut() else {
            return;
        };
        let t = self
            .undo
            .touched
            .get_mut(&p)
            .expect("a logged page was marked");
        match t.cover {
            Cover::Image => return,
            Cover::Fresh(before) if l.fpi_rule && before <= l.horizon => {
                t.cover = Cover::Image;
                return;
            }
            _ => {}
        }
        let end = l.group.append(rec);
        page::set_lsn(g, end);
        t.cover = Cover::Logged;
    }

    /// Records and pins page `p`, newly taken, without reading it: its frame
    /// holds zeros, apart from its page LSN in a logged batch, and the
    /// caller initialises it.
    ///
    /// A taken page that this batch freed is copied first, with its dirty
    /// state, and read from disk if it left the pool: the undo makes it
    /// live again, so it must get its image back. The free list no longer
    /// hands such a page out in the same batch (rmp #135,
    /// [`crate::storage::freelist::FreeList::allocate`]); the copy stays as
    /// a guard. LMDB likewise reuses
    /// within a transaction only pages it holds a dirty copy of ("loose"
    /// pages, R-LMDB `libraries/liblmdb/mdb.c:2406-2433`). The free list
    /// copies an emptied trunk before it is taken, for the same reason
    /// ([`super::freelist::FreeList::allocate`]).
    ///
    /// Every other taken page is free before and after the batch, in the
    /// pool or not, and needs no copy: the tree never reads it again, and a
    /// reader that followed a link the batch wrote needs the image the batch
    /// wrote, not an older one, which may belong to another tree. The undo
    /// keeps that image ([`PinnedPage::undo_keep`]), with a page LSN at
    /// which every commit that freed the page is durable, so an older image
    /// in a group not yet durable is never overwritten on disk early
    /// (TS-09). LMDB's abort likewise discards the dirty copies a
    /// transaction made of pages it took (R-LMDB
    /// `libraries/liblmdb/mdb.c:3740`, `mdb_dlist_free`).
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if a copy does not fit the cap; errors of
    /// [`Pool::create`].
    pub(crate) fn create(&mut self, p: u64) -> Result<PinnedPage<'p>> {
        if let Some(t) = self.undo.touched.get_mut(&p) {
            t.cover = Cover::Image;
        } else {
            let saved = if self.undo.freed.contains(&p) {
                #[cfg(test)]
                write::measured::reused();
                let (pin, dirty) = match self.pool.resident(p) {
                    Some(found) => found,
                    None => (self.pool.fetch(p)?, false),
                };
                self.reserve_copy()?;
                let g = pin.read()?;
                self.undo.copies.push((Box::from(&g[..]), dirty));
                Saved::Copy(self.undo.copies.len() - 1)
            } else {
                Saved::Free
            };
            self.undo.touched.insert(
                p,
                Touched {
                    saved,
                    cover: Cover::Image,
                },
            );
            self.undo.order.push(p);
        }
        let lsn = self.provisional_lsn();
        self.pool.create(p, lsn)
    }

    /// Whether this batch freed page `p` ([`crate::storage::freelist::FreeList::allocate`]
    /// does not take it again in the batch, rmp #135).
    pub(crate) fn freed_in_batch(&self, p: u64) -> bool {
        self.undo.freed.contains(&p)
    }

    /// Records that a field of page 0 changes; it is written when the
    /// batch ends.
    pub(crate) fn header_changed(&mut self) {
        self.header = true;
    }

    /// Pages in use or on the free list: the data file's page count.
    pub(crate) fn page_count(&self) -> u64 {
        self.data.page_count()
    }

    /// Takes the next reserved, unused page of the data file, raising the
    /// page count in page 0. If the reserve is used up, the file is
    /// extended here, under the commit latch (TS-16 step 6 Overrun).
    ///
    /// # Errors
    ///
    /// ENOSPC if the extension does not fit; the batch is then undone.
    pub(crate) fn allocate_reserved(&mut self) -> Result<u64> {
        let p = match self.data.allocate() {
            Err(e) if e.is_no_space() => {
                self.data.ensure(1)?;
                self.data.allocate()?
            }
            r => r?,
        };
        self.header = true;
        Ok(p)
    }

    /// Takes the next `n` reserved, unused pages of the data file, which
    /// are consecutive, raising the page count in page 0, and returns the
    /// first: a run of a bulk build ([`bulk`]). The pages are not read or
    /// initialised. If the reserve is used up, the file is extended here, as
    /// in [`PageWriter::allocate_reserved`].
    ///
    /// # Errors
    ///
    /// ENOSPC if the extension does not fit; the batch is then undone.
    pub(crate) fn allocate_run(&mut self, n: u64) -> Result<u64> {
        let p = match self.data.allocate_run(n) {
            Err(e) if e.is_no_space() => {
                self.data.ensure(n)?;
                self.data.allocate_run(n)?
            }
            r => r?,
        };
        self.header = true;
        Ok(p)
    }

    /// Lowers the page count in page 0 to `pages`: pages `pages..` return
    /// to the reserve ([`Datafile::return_to_reserve`]). An undo of the
    /// batch restores the page count.
    pub(crate) fn return_to_reserve(&mut self, pages: u64) {
        self.data.return_to_reserve(pages);
        self.header = true;
    }
}

/// Scratch buffers of the writer, kept between batches so that a write
/// allocates nothing once they have grown.
#[derive(Default)]
struct Scratch {
    es: Entries,
    enc: Encoder,
    pv: Pivots,
    pv2: Pivots,
    path: Vec<Step>,
    /// Key reconstruction buffer of the writer's point reads.
    key: Vec<u8>,
    /// The inline value of an entry kept as a version entry.
    old: Vec<u8>,
}

/// One page of a root-to-leaf path: the page and its child position in the
/// page above (0 for the root).
#[derive(Debug, Clone, Copy)]
struct Step {
    page: u64,
    idx: usize,
}

/// The WAL state kept under the commit latch: the open group, the
/// counters of the last commit applied and the full-page horizon.
pub(crate) struct LogState {
    /// The open WAL group (TS-09).
    pub(crate) group: OpenGroup,
    /// Counters after the last commit that joined a group.
    pub(crate) counters: Counters,
    /// The full-page horizon: the redo point of the latest checkpoint
    /// (TS-10), set by the checkpoint under the latch when it fixes the
    /// redo point (TS-11 step 1).
    pub(crate) horizon: u64,
}

/// State changed only by the writer, under the write latch.
pub(crate) struct WriteState {
    free: FreeList,
    next_tree_id: u64,
    undo: Undo,
    scratch: Scratch,
    log: LogState,
    /// After an undo: the batch number it took and the pages the undone
    /// batch had taken. A batch that takes one of them first waits until
    /// every tree read operation that started before the undo has ended
    /// (TS-16 step 6 undo, item 3).
    fence: Option<(u64, HashSet<u64>)>,
    /// The snapshot horizon of the next batch (TS-14): a leaf the batch
    /// rewrites drops every `created_ts` at or below it. 0 drops none.
    /// Set under the latch by the transaction layer before each batch.
    freeze: u64,
}

/// A hook of [`Trees::after_version`]: called with the store, the tree and
/// the base key being updated.
#[cfg(test)]
pub(crate) type VersionHook = Box<dyn Fn(&Store<'_>, Tree, &[u8]) + Send + Sync>;

/// The tree state of one database.
pub(crate) struct Trees {
    write: Mutex<WriteState>,
    /// The next tree identifier to hand out ([`Store::draw_tree_id`]). It
    /// starts at the header's next tree identifier and never decreases
    /// while the database is open: an identifier drawn for a tree whose
    /// batch fails or is never committed is skipped, as TS-07 skips element
    /// identifiers. The header's field is the high-water mark of the trees
    /// created, raised under the latch.
    drawn: AtomicU64,
    /// The root page of the garbage tree (TS-14 Garbage tree), set once at
    /// open ([`Trees::set_garbage`]); 0 until then.
    garbage: AtomicU64,
    readers: Readers,
    /// Number of the last write batch whose apply step has finished.
    applied: AtomicU64,
    /// Tests only: raised each time a batch starts waiting at the reuse
    /// fence, so a test can see the wait without timing it.
    #[cfg(test)]
    pub(crate) fence_waits: AtomicU64,
    /// Tests only: run by a stamped put over an existing entry after it has
    /// inserted the version entry and before it overwrites the current
    /// entry (TS-06 Version entries, apply order), with the commit latch
    /// held and no page latch.
    #[cfg(test)]
    pub(crate) after_version: Mutex<Option<VersionHook>>,
}

impl Trees {
    /// Tree state for a database whose page 0 holds `header`; `free` is
    /// its loaded free list, `last_batch` the newest batch number that list
    /// holds ([`FreeList::load`]), and `log` its WAL state after recovery.
    /// Batch numbers continue from `last_batch` (TS-05 Open).
    pub(crate) fn new(header: &Header, free: FreeList, last_batch: u64, log: LogState) -> Trees {
        Trees {
            write: Mutex::new(WriteState {
                free,
                next_tree_id: header.next_tree_id,
                undo: Undo::default(),
                scratch: Scratch::default(),
                log,
                fence: None,
                freeze: 0,
            }),
            drawn: AtomicU64::new(header.next_tree_id),
            garbage: AtomicU64::new(0),
            readers: Readers::default(),
            applied: AtomicU64::new(last_batch),
            #[cfg(test)]
            fence_waits: AtomicU64::new(0),
            #[cfg(test)]
            after_version: Mutex::new(None),
        }
    }

    /// Records the root page of the garbage tree, tree
    /// [`crate::catalog::GARBAGE_TREE`] (TS-14 Garbage tree), before the
    /// first batch of an open.
    pub(crate) fn set_garbage(&self, root: u64) {
        self.garbage
            .store(root, crate::sync::atomic::Ordering::Release);
    }

    /// The garbage tree, once [`Trees::set_garbage`] has run.
    pub(crate) fn garbage(&self) -> Option<Tree> {
        match self.garbage.load(crate::sync::atomic::Ordering::Acquire) {
            0 => None,
            root => Some(Tree {
                id: crate::catalog::GARBAGE_TREE,
                root,
            }),
        }
    }

    /// Takes the write latch. A latch poisoned by a panic sets the unusable
    /// latch of `health`, and so does a panic while the returned guard is
    /// held (see [`CommitLatch`]).
    fn lock<'a>(&'a self, pool: &'a Pool, health: &'a Health) -> CommitLatch<'a> {
        let guard = self.write.lock().unwrap_or_else(|poisoned| {
            let _ = health.fail(Error::Unusable);
            poisoned.into_inner()
        });
        CommitLatch {
            guard,
            pool,
            health,
            panicking: crate::sync::thread::panicking(),
        }
    }
}

/// The held commit latch (TS-16 steps 3-7).
///
/// A panic while it is held can leave pages, the open WAL group or the free
/// list half changed, with no undo. Dropping the guard while the thread
/// unwinds from such a panic therefore sets the unusable latch before the
/// latch is released: no later commit, and no WAL group close
/// (`Core::close_group`), can then use that state. This is PostgreSQL's
/// critical-section rule, where any error is a PANIC because "the shared
/// buffers will contain unlogged changes" (R-PG
/// `src/backend/access/transam/README:441-446`). A guard taken while the
/// thread was already unwinding does not count that panic, as std's poison
/// flag (`library/std/src/sync/poison.rs`, `Flag::done`).
pub(crate) struct CommitLatch<'a> {
    guard: MutexGuard<'a, WriteState>,
    /// The pool of the trees, for reading the free list in tests.
    #[cfg_attr(not(test), allow(dead_code))]
    pool: &'a Pool,
    health: &'a Health,
    /// Whether the thread was already unwinding when the latch was taken.
    panicking: bool,
}

impl Deref for CommitLatch<'_> {
    type Target = WriteState;

    fn deref(&self) -> &WriteState {
        &self.guard
    }
}

impl DerefMut for CommitLatch<'_> {
    fn deref_mut(&mut self) -> &mut WriteState {
        &mut self.guard
    }
}

#[cfg(test)]
impl CommitLatch<'_> {
    /// The whole persisted free list, read from its head trunk.
    pub(crate) fn free_list(&self) -> super::freelist::FreeState {
        super::freelist::FreeState::read(self.pool, &self.guard.free)
    }
}

impl Drop for CommitLatch<'_> {
    fn drop(&mut self) {
        // Runs before the field `guard` is dropped, so the latch is set
        // before the mutex is released.
        if !self.panicking && crate::sync::thread::panicking() {
            let _ = self.health.fail(Error::Unusable);
        }
    }
}

/// The trees of one open database: the pool they live in and their state.
#[derive(Clone, Copy)]
pub(crate) struct Store<'e> {
    pub(crate) pool: &'e Pool,
    pub(crate) data: &'e Datafile,
    pub(crate) trees: &'e Trees,
    pub(crate) health: &'e Health,
    /// The request whose stop ends the reads
    /// ([`crate::storage::engine::Engine::request_store`]).
    pub(crate) status: Option<&'e Status>,
}

crate::sync::thread_local! {
    /// Key reconstruction buffer of point reads.
    static KEY_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(node::MAX_KEY));
}

impl<'e> Store<'e> {
    /// Fails once the request these reads are for is stopped, if they are
    /// for one.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`].
    pub(crate) fn check_stopped(&self) -> Result<()> {
        match self.status.and_then(Status::reason) {
            Some(r) => Err(Error::Stopped(r)),
            None => Ok(()),
        }
    }

    /// Pins page `p` for a look-up, a scan or a walk of an overflow chain,
    /// through `ring` when given ([`Pool::fetch_in`]), unless the request is
    /// stopped: each of them ends at its next page.
    ///
    /// # Errors
    ///
    /// As [`Pool::fetch`] and [`Store::check_stopped`].
    fn page(&self, p: u64, ring: Option<&mut Ring>) -> Result<PinnedPage<'e>> {
        self.check_stopped()?;
        self.pool.fetch_in(p, ring)
    }

    /// A format error found in page `p` while open: corruption, which
    /// makes the database unusable (TS-12).
    fn corrupt(&self, p: u64, what: &str) -> Error {
        self.health
            .fail(Error::Corruption(format!("page {p}: {what}")))
    }

    /// Descends `tree` to the leaf whose key range holds `key`, moving
    /// right past concurrent splits and deleted pages, and calls `f` with
    /// that leaf under its shared latch.
    fn at_leaf<R>(
        &self,
        tree: Tree,
        key: &[u8],
        f: impl FnOnce(&[u8], u64) -> Result<R>,
    ) -> Result<R> {
        self.at_leaf_in(tree, key, None, f)
    }

    /// [`Store::at_leaf`], reading through `ring` when given (a bulk read,
    /// [`Pool::fetch_in`]).
    fn at_leaf_in<R>(
        &self,
        tree: Tree,
        key: &[u8],
        mut ring: Option<&mut Ring>,
        f: impl FnOnce(&[u8], u64) -> Result<R>,
    ) -> Result<R> {
        let mut page_no = tree.root;
        // A level or right-link chain longer than the file is a cycle.
        let mut steps = 0u64;
        let mut pin = self.page(page_no, ring.as_deref_mut())?;
        loop {
            steps += 1;
            if steps > self.data.page_count() + 1 {
                return Err(self.corrupt(page_no, "descent does not end"));
            }
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(page_no, "page of another tree"));
            }
            if node::is_deleted(&g) || node::beyond_high_key(&g, key) {
                let r = node::right(&g);
                if r == NONE {
                    return Err(self.corrupt(page_no, "right-most page is deleted or bounded"));
                }
                page_no = r;
            } else {
                match page::page_type(&g) {
                    Some(PageType::Inner) => {
                        page_no = node::inner_child(&g, key)
                            .ok_or_else(|| self.corrupt(page_no, "malformed inner page"))?
                            .1;
                    }
                    Some(PageType::Leaf) => return f(&g, page_no),
                    _ => return Err(self.corrupt(page_no, "not a tree page")),
                }
            }
            // The latch and the pin of this page end before the next page is
            // pinned: a descent holds one page at a time.
            drop(g);
            self.check_stopped()?;
            pin = pin.release_and_fetch(page_no, ring.as_deref_mut())?;
        }
    }

    /// [`Store::at_leaf`], which goes straight to the leaf `near` keeps when
    /// that is still the one whose range holds `key` ([`near`]). The caller
    /// holds a registration ([`Store::reader`]).
    fn at_leaf_near<R>(
        &self,
        tree: Tree,
        key: &[u8],
        near: Option<&mut Nearby>,
        f: impl FnOnce(&[u8], u64) -> Result<R>,
    ) -> Result<R> {
        let Some(near) = near else {
            return self.at_leaf(tree, key, f);
        };
        let applied = self.applied();
        let f = if near.ahead().is_some() {
            match self.at_leaf_ahead(tree, key, near, applied, f) {
                Ok(r) => return r,
                Err(f) => f,
            }
        } else {
            f
        };
        let f = if near.keeps() {
            match self.at_kept_leaf(tree, key, near, applied, f) {
                Ok(r) => return r,
                Err(f) => f,
            }
        } else {
            f
        };
        self.at_leaf(tree, key, |p, page_no| {
            // A tree of one leaf has no descent to save.
            if page_no != tree.root {
                near.reached(tree.id, page_no, p, key, applied);
            }
            f(p, page_no)
        })
    }

    /// Calls `f` with the leaf found ahead for `key`, if there is one and no
    /// batch was applied since `applied` ([`ahead`]); else gives `f` back.
    ///
    /// Not inlined, as [`Store::at_kept_leaf`] is not.
    #[inline(never)]
    fn at_leaf_ahead<R, F: FnOnce(&[u8], u64) -> Result<R>>(
        &self,
        tree: Tree,
        key: &[u8],
        near: &mut Nearby,
        applied: u64,
        f: F,
    ) -> std::result::Result<Result<R>, F> {
        let Some((set, page_no)) = near.find_ahead(tree.id, key, applied) else {
            return Err(f);
        };
        self.at_found_leaf(tree, key, page_no, f)
            .inspect(|_| near.hit_ahead(set, page_no))
    }

    /// Calls `f` with the leaf `near` keeps, if its range holds `key` and no
    /// batch was applied since `applied` ([`near`]); else gives `f` back.
    ///
    /// Not inlined, so that a read without a kept leaf does not pay for it
    /// (rmp #501).
    #[inline(never)]
    fn at_kept_leaf<R, F: FnOnce(&[u8], u64) -> Result<R>>(
        &self,
        tree: Tree,
        key: &[u8],
        near: &mut Nearby,
        applied: u64,
        f: F,
    ) -> std::result::Result<Result<R>, F> {
        let Some(page_no) = near.find(tree.id, key, applied) else {
            return Err(f);
        };
        self.at_found_leaf(tree, key, page_no, f)
            .inspect(|_| near.hit(tree.id))
    }

    /// Calls `f` with page `page_no`, where `key` was before, if it is still
    /// a live leaf of `tree` whose range ends above `key`; else gives `f`
    /// back. The caller holds a registration and has checked that no batch
    /// was applied since the page was found ([`near`]).
    ///
    /// PERF (rmp #681): inlined in both callers. As a function of its own it
    /// cost the reads in a kept leaf, half of those of the short read IS2, a
    /// call and two moves of `f`.
    #[inline(always)]
    fn at_found_leaf<R, F: FnOnce(&[u8], u64) -> Result<R>>(
        &self,
        tree: Tree,
        key: &[u8],
        page_no: u64,
        f: F,
    ) -> std::result::Result<Result<R>, F> {
        let pin = match self.page(page_no, None) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        let g = match pin.read() {
            Ok(g) => g,
            Err(e) => return Ok(Err(e)),
        };
        if page::tree(&g) == tree.id
            && page::page_type(&g) == Some(PageType::Leaf)
            && !node::is_deleted(&g)
            && !node::beyond_high_key(&g, key)
        {
            return Ok(f(&g, page_no));
        }
        Err(f)
    }

    /// Keys that split `tree` into ranges of about equal numbers of
    /// leaves: the separator keys of its root page and, when the root holds
    /// fewer than `want`, of the root's inner children; ascending and
    /// unique. Empty when the root is a leaf. A parallel scan cuts its key
    /// ranges at them (rmp #219, `crate::tx::parscan`); any keys give a
    /// correct scan, so a page changed concurrently only changes the
    /// balance. PostgreSQL's parallel B-tree scan hands its workers pages
    /// in key order instead (R-PG @ `71e406c`
    /// `src/backend/access/nbtree/nbtree.c` `_bt_parallel_seize`).
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn split_keys(&self, tree: Tree, want: usize) -> Result<Vec<Vec<u8>>> {
        let _reg = self.reader()?;
        // Whether `page_no` is a live inner page of `tree`, its pivots in
        // `out`.
        let inner = |page_no: u64, out: &mut Pivots| -> Result<bool> {
            let pin = self.page(page_no, None)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(page_no, "page of another tree"));
            }
            if node::is_deleted(&g) || page::page_type(&g) != Some(PageType::Inner) {
                return Ok(false);
            }
            node::inner_decode(&g, out)
                .ok_or_else(|| self.corrupt(page_no, "malformed inner page"))?;
            Ok(true)
        };
        let mut root = Pivots::default();
        let mut keys = Vec::new();
        if !inner(tree.root, &mut root)? {
            return Ok(keys);
        }
        keys.extend((0..root.len()).map(|i| root.key(i).to_vec()));
        if keys.len() < want {
            let mut child = Pivots::default();
            for &c in root.children() {
                if inner(c, &mut child)? {
                    keys.extend((0..child.len()).map(|i| child.key(i).to_vec()));
                }
            }
            keys.sort_unstable();
            keys.dedup();
        }
        Ok(keys)
    }

    /// Whether a bulk read of `tree` goes through a ring of the pool
    /// ([`super::pool::Pool::ring_for`], rmp #229): its leaf count,
    /// estimated as the product of the child counts of the inner pages on
    /// its leftmost path (one page read per level, the pages a scan's
    /// descent reads anyway), against a quarter of the pool.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn bulk_ring(&self, tree: Tree) -> Result<bool> {
        let _reg = self.reader()?;
        let mut pages: u64 = 1;
        let mut page_no = tree.root;
        let mut pivots = Pivots::default();
        loop {
            let pin = self.page(page_no, None)?;
            let g = pin.read()?;
            if page::tree(&g) != tree.id {
                return Err(self.corrupt(page_no, "page of another tree"));
            }
            if node::is_deleted(&g) || page::page_type(&g) != Some(PageType::Inner) {
                break;
            }
            node::inner_decode(&g, &mut pivots)
                .ok_or_else(|| self.corrupt(page_no, "malformed inner page"))?;
            let Some(&first) = pivots.children().first() else {
                break;
            };
            pages = pages.saturating_mul(pivots.children().len() as u64);
            if self.pool.ring_for(pages) {
                return Ok(true);
            }
            page_no = first;
        }
        Ok(self.pool.ring_for(pages))
    }

    /// Looks `key` up in `tree`. On a hit, the value replaces the contents
    /// of `out` and the result is `true`.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for a malformed page, which sets the unusable
    /// latch; errors of [`Pool::fetch`].
    pub(crate) fn get(&self, tree: Tree, key: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        Ok(self.get_stamped(tree, key, out)?.is_some())
    }

    /// [`Store::get`] that also returns the entry's stamps: `None` if `key`
    /// is absent.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn get_stamped(
        &self,
        tree: Tree,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<Option<Stamps>> {
        self.get_stamped_near(tree, key, out, None)
    }

    /// [`Store::get_stamped`] through the leaves `near` keeps.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn get_stamped_near(
        &self,
        tree: Tree,
        key: &[u8],
        out: &mut Vec<u8>,
        near: Option<&mut Nearby>,
    ) -> Result<Option<Stamps>> {
        if key.len() > MAX_KEY {
            return Ok(None);
        }
        let _reg = self.reader()?;
        let hit = KEY_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            self.at_leaf_near(tree, key, near, |p, page_no| {
                match node::leaf_get(p, key, &mut buf)
                    .ok_or_else(|| self.corrupt(page_no, "malformed leaf"))?
                {
                    Found::Miss => Ok(None),
                    Found::Hit(Value::Inline(v), st) => {
                        out.clear();
                        out.extend_from_slice(v);
                        Ok(Some((st, None)))
                    }
                    Found::Hit(Value::Overflow { len, first }, st) => {
                        Ok(Some((st, Some((len, first)))))
                    }
                }
            })
        })?;
        if hit.is_some() {
            super::counters::entry();
        }
        match hit {
            None => Ok(None),
            Some((st, None)) => Ok(Some(st)),
            Some((st, Some((len, first)))) => {
                out.clear();
                self.read_overflow(tree, len, first, out)?;
                Ok(Some(st))
            }
        }
    }

    /// Calls `f` with the key that snapshot `s` reports ([`Visible`]) for
    /// each entry of `tree` with a key at or above `lo` and below `hi`,
    /// every key of that range starting with `prefix`, reading the one leaf
    /// whose key range holds `lo` in place under its latch: one descent, no
    /// copy of the leaf, as [`Store::get_stamped_near`] reads one key.
    ///
    /// Returns the current entries below `hi` it passed when that leaf held
    /// the whole range. Returns `None`, having counted nothing, when the
    /// range may continue on a later leaf or `f` returned `false`: the
    /// caller then reads the range with a scan ([`LeafScan`]). Values are
    /// not read.
    ///
    /// PERF: an `Expand` reads one short adjacency prefix per row, most
    /// of them in one leaf; through a transaction cursor each read copied
    /// the leaf's entries of the prefix and reserved the cursor's buffers
    /// (rmp #243: `Expand::chunk` 46.1 % of an SNB read pass, the copy
    /// 17.1 %). PostgreSQL's B-tree scan likewise reads the matching
    /// items of the page its descent reached, under one lock, before it
    /// steps right (R-PG @ `71e406c` `src/backend/access/nbtree/nbtsearch.c`
    /// `_bt_readpage`).
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn scan_leaf_visible(
        &self,
        tree: Tree,
        prefix: &[u8],
        lo: &[u8],
        hi: Option<&[u8]>,
        s: u64,
        near: Option<&mut Nearby>,
        mut f: impl FnMut(&[u8]) -> bool,
    ) -> Result<Option<u64>> {
        debug_assert!(lo.starts_with(prefix));
        if lo.len() > MAX_KEY {
            return Ok(None);
        }
        let _reg = self.reader()?;
        let mut vis = Visible::new(s);
        let passed = KEY_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            self.at_leaf_near(tree, lo, near, |p, page_no| {
                let mut past = false;
                let mut refused = false;
                node::leaf_for_each_from(p, lo, &mut buf, |k, _, st| {
                    // A version entry follows its base key, which was in
                    // the range if the entry is taken ([`scan::SnapshotRule`]).
                    if !st.version && (!k.starts_with(prefix) || hi.is_some_and(|h| k >= h)) {
                        past = true;
                        return false;
                    }
                    if vis.pick(k, st) == Pick::Take && !f(reported(k, st)) {
                        refused = true;
                        return false;
                    }
                    true
                })
                .ok_or_else(|| self.corrupt(page_no, "malformed leaf"))?;
                if refused {
                    return Ok(None);
                }
                if !node::links_agree(p) {
                    return Err(self.corrupt(page_no, "malformed leaf"));
                }
                let right = node::right(p);
                let hk = node::high_key(p);
                // As [`Copied::take`]: no later leaf can hold a key of the
                // range.
                let done = past
                    || right == NONE
                    || hk.is_some_and(|hk| !hk.starts_with(prefix) && hk > prefix);
                Ok(done.then_some(vis.passed))
            })
        })?;
        if let Some(n) = passed {
            super::counters::entries(n);
        }
        Ok(passed)
    }

    /// The stamps of `key` in `tree`, without its value: `None` if `key`
    /// is absent.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn get_stamps(&self, tree: Tree, key: &[u8]) -> Result<Option<Stamps>> {
        if key.len() > MAX_KEY {
            return Ok(None);
        }
        let _reg = self.reader()?;
        KEY_BUF.with(|buf| {
            let mut buf = buf.borrow_mut();
            self.at_leaf(tree, key, |p, page_no| {
                match node::leaf_get(p, key, &mut buf)
                    .ok_or_else(|| self.corrupt(page_no, "malformed leaf"))?
                {
                    Found::Miss => Ok(None),
                    Found::Hit(_, st) => Ok(Some(st)),
                }
            })
        })
    }

    /// Appends the `len` bytes of the overflow chain starting at `first` to
    /// `out`, holding one page latch at a time.
    ///
    /// The chain must end with the value's last byte. A chain that comes
    /// back to one of its pages is found by Brent's method (R. P. Brent, "An
    /// improved Monte Carlo factorization algorithm", BIT 20, 1980): the
    /// walk compares each page with one marked at the last power of two of
    /// its steps, so `out` grows to a few times the bytes of the chain's
    /// distinct pages at most, whatever length is stored.
    fn read_overflow(&self, tree: Tree, len: u64, first: u64, out: &mut Vec<u8>) -> Result<()> {
        self.read_overflow_in(tree, len, first, out, None)
    }

    /// [`Store::read_overflow`], reading through `ring` when given (a bulk
    /// read, [`Pool::fetch_in`]).
    fn read_overflow_in(
        &self,
        tree: Tree,
        len: u64,
        first: u64,
        out: &mut Vec<u8>,
        mut ring: Option<&mut Ring>,
    ) -> Result<()> {
        let start = out.len();
        let mut p = first;
        let (mut mark, mut steps) = (NONE, 0u64);
        while ((out.len() - start) as u64) < len {
            if p == NONE {
                return Err(self.corrupt(first, "overflow chain ends early"));
            }
            if p == mark {
                return Err(self.corrupt(p, "overflow chain is a cycle"));
            }
            steps += 1;
            if steps.is_power_of_two() {
                mark = p;
            }
            let pin = self.page(p, ring.as_deref_mut())?;
            let g = pin.read()?;
            if page::page_type(&g) != Some(PageType::Overflow) || page::tree(&g) != tree.id {
                return Err(self.corrupt(p, "not an overflow page of this tree"));
            }
            let (next, bytes) =
                node::overflow(&g).ok_or_else(|| self.corrupt(p, "malformed overflow page"))?;
            out.extend_from_slice(bytes);
            p = next;
        }
        if (out.len() - start) as u64 != len || p != NONE {
            return Err(self.corrupt(first, "overflow chain longer than its value"));
        }
        Ok(())
    }

    /// Calls `f(key, value)` for every entry of `tree` whose key starts
    /// with `prefix`, in key order, until `f` returns `false`.
    ///
    /// The entries of one leaf are copied under its latch; `f` runs with no
    /// latch held. A key present and unchanged for the whole scan is passed
    /// exactly once (TS-06).
    ///
    /// The scan keeps its position in the key space: the highest high key of
    /// the leaves it has passed. On each later leaf it takes only keys at or
    /// above that position. A freed page gives its key space to its right
    /// sibling (TS-05 Underflow), so once the scan has left a leaf, that
    /// leaf and its neighbours can be freed and their ranges joined to a
    /// page the scan reaches later, which may then hold keys inserted behind
    /// the scan. Without the position the scan would return them out of
    /// order. PostgreSQL needs no such check because its MVCC snapshot hides
    /// those keys (R-PG `src/backend/access/nbtree/README:95-98`); this
    /// scan reads the physical entries, with no snapshot: transactions
    /// apply their snapshot to the stamps it passes (TS-14, [`crate::tx`]).
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn scan_prefix(
        &self,
        tree: Tree,
        prefix: &[u8],
        mut f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<()> {
        self.scan_prefix_stamped(tree, prefix, |k, v, _| f(k, v))
    }

    /// [`Store::scan_prefix`] that also passes each entry's stamps.
    ///
    /// Like every raw tree scan, it passes current entries only and skips
    /// version entries (TS-06 Version entries): [`Store::scan_prefix_all`]
    /// passes both, and [`Store::scan_range_visible`] applies a snapshot.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn scan_prefix_stamped(
        &self,
        tree: Tree,
        prefix: &[u8],
        f: impl FnMut(&[u8], &[u8], Stamps) -> bool,
    ) -> Result<()> {
        #[cfg(test)]
        let f = scan_check::checked("scan_prefix_stamped", scan_check::Bounds::Prefix(prefix), f);
        let mut f = f;
        self.scan_from(
            tree,
            prefix,
            prefix,
            |_, st| if st.version { Pick::Skip } else { Pick::Take },
            |k, v, st| {
                super::counters::entry();
                f(k, v, st)
            },
        )
    }

    /// [`Store::scan_prefix_stamped`] that also passes version entries,
    /// marked by [`Stamps::version`]: the test oracles.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn scan_prefix_all(
        &self,
        tree: Tree,
        prefix: &[u8],
        f: impl FnMut(&[u8], &[u8], Stamps) -> bool,
    ) -> Result<()> {
        #[cfg(test)]
        let f = scan_check::checked("scan_prefix_all", scan_check::Bounds::Prefix(prefix), f);
        let mut f = f;
        self.scan_from(
            tree,
            prefix,
            prefix,
            |_, _| Pick::Take,
            |k, v, st| {
                super::counters::entry();
                f(k, v, st)
            },
        )
    }

    /// [`Store::scan_prefix_stamped`] over the keys `k` with `lo <= k`
    /// and, if `hi` is given, `k < hi`, in key order: the scan of an index
    /// range (TS-18).
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn scan_range_stamped(
        &self,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        f: impl FnMut(&[u8], &[u8], Stamps) -> bool,
    ) -> Result<()> {
        #[cfg(test)]
        let f = scan_check::checked("scan_range_stamped", scan_check::Bounds::Range(lo, hi), f);
        let mut f = f;
        let common = hi.map_or(0, |h| node::common_prefix(lo, h));
        self.scan_from(
            tree,
            &lo[..common],
            lo,
            |k, st| {
                if hi.is_some_and(|h| k >= h) {
                    Pick::Stop
                } else if st.version {
                    Pick::Skip
                } else {
                    Pick::Take
                }
            },
            |k, v, st| {
                super::counters::entry();
                f(k, v, st)
            },
        )
    }

    /// The scan of a snapshot (TS-06 Version entries): for every base key
    /// `k` with `lo <= k` and, if `hi` is given, `k < hi`, in key order,
    /// calls `f(k, value, stamps)` with the first of its entries (the
    /// current entry, then its version entries from newest to oldest) that
    /// snapshot `s` sees, if any, until `f` returns `false`. Returns the
    /// current entries passed, visible or not; each counts as one entry
    /// read (PROFILE, rmp #45), and version entries count as none.
    ///
    /// A version entry is inserted before the current entry it keeps is
    /// overwritten (TS-06 apply order), so a scan that passes the current
    /// entry before an update and its version entry after it takes only
    /// the current entry, and one that passes the overwritten current
    /// entry finds the version entry after it.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn scan_range_visible(
        &self,
        tree: Tree,
        lo: &[u8],
        hi: Option<&[u8]>,
        s: u64,
        f: impl FnMut(&[u8], &[u8], Stamps) -> bool,
    ) -> Result<u64> {
        #[cfg(test)]
        let f = scan_check::checked("scan_range_visible", scan_check::Bounds::Range(lo, hi), f);
        let mut f = f;
        let common = hi.map_or(0, |h| node::common_prefix(lo, h));
        let mut rule = scan::SnapshotRule::new(s, hi);
        self.scan_from(
            tree,
            &lo[..common],
            lo,
            |k, st| rule.pick(k, st),
            |k, v, st| f(reported(k, st), v, st),
        )?;
        Ok(rule.passed())
    }

    /// The value of `key` in `tree` that snapshot `s` sees, which replaces
    /// the contents of `out`: the first entry of `key` visible to `s`, the
    /// current entry or one of its version entries (TS-06 Version
    /// entries). Returns its stamps, `None` if `s` sees no entry.
    ///
    /// The current entry is read first, as [`Store::get_stamped`] reads
    /// it; the version entries are read only when it was created after
    /// `s`. Every version entry was deleted at or before the creation of
    /// the current entry that follows it, so a snapshot at or above that
    /// creation sees none of them.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn get_visible(
        &self,
        tree: Tree,
        key: &[u8],
        s: u64,
        out: &mut Vec<u8>,
    ) -> Result<Option<Stamps>> {
        match self.get_stamped(tree, key, out)? {
            None => return Ok(None),
            Some(st) if st.created <= s => return Ok(st.visible_at(s).then_some(st)),
            Some(_) => {}
        }
        let mut vis = Visible::new(s);
        let mut found = None;
        self.scan_from(
            tree,
            key,
            key,
            |k, st| {
                if !st.version && k != key {
                    return Pick::Stop;
                }
                vis.pick(k, st)
            },
            |_, v, st| {
                out.clear();
                out.extend_from_slice(v);
                found = Some(st);
                false
            },
        )?;
        Ok(found)
    }

    /// The scan of the keys with `prefix` at or above `start`, which starts
    /// with `prefix`. `pick` decides, before an entry's value is read,
    /// whether `f` receives it ([`Pick`]). It reads one leaf at a time
    /// through a [`scan::LeafScan`], which registers for page reuse again
    /// every [`scan::REREGISTER_LEAVES`] leaves.
    fn scan_from(
        &self,
        tree: Tree,
        prefix: &[u8],
        start: &[u8],
        mut pick: impl FnMut(&[u8], Stamps) -> Pick,
        mut f: impl FnMut(&[u8], &[u8], Stamps) -> bool,
    ) -> Result<()> {
        let mut scan = scan::Scan::new(self, scan::LeafScan::new(tree, prefix, start));
        while let Some((k, v, st)) = scan.next(&mut pick)? {
            if !f(k, v, st) {
                break;
            }
        }
        Ok(())
    }

    /// Finds `tree id` in the directory.
    ///
    /// # Errors
    ///
    /// As [`Store::get`]; [`Error::Corruption`] for a malformed entry.
    pub(crate) fn tree(&self, id: u64) -> Result<Option<Tree>> {
        Ok(self.tree_status(id)?.map(|(t, _)| t))
    }

    /// Finds `tree id` in the directory, with the timestamp of the commit
    /// that dropped it, 0 if none ([`decode_directory_entry`]).
    ///
    /// # Errors
    ///
    /// As [`Store::tree`].
    pub(crate) fn tree_status(&self, id: u64) -> Result<Option<(Tree, u64)>> {
        let mut v = Vec::with_capacity(16);
        if id == 0 {
            return Ok(Some((DIRECTORY, 0)));
        }
        if !self.get(DIRECTORY, &id.to_be_bytes(), &mut v)? {
            return Ok(None);
        }
        let (root, dropped) = decode_directory_entry(&v)
            .ok_or_else(|| self.corrupt(DIRECTORY.root, "malformed directory entry"))?;
        Ok(Some((Tree { id, root }, dropped)))
    }

    /// [`Store::tree_status`] with the walk cursor of a dropped tree whose
    /// pages garbage collection is freeing ([`drop_cursor`]).
    ///
    /// # Errors
    ///
    /// As [`Store::tree`].
    pub(crate) fn tree_drop_state(&self, id: u64) -> Result<Option<DropState>> {
        let mut v = Vec::with_capacity(16);
        if id == 0 {
            return Ok(Some((DIRECTORY, 0, None)));
        }
        if !self.get(DIRECTORY, &id.to_be_bytes(), &mut v)? {
            return Ok(None);
        }
        let (root, dropped) = decode_directory_entry(&v)
            .ok_or_else(|| self.corrupt(DIRECTORY.root, "malformed directory entry"))?;
        Ok(Some((
            Tree { id, root },
            dropped,
            drop_cursor(&v).map(<[u8]>::to_vec),
        )))
    }

    /// Whether `tree` is one empty leaf: its root is a leaf without
    /// entries, so the tree has no other page.
    ///
    /// # Errors
    ///
    /// As [`Store::get`].
    pub(crate) fn is_empty_leaf(&self, tree: Tree) -> Result<bool> {
        let _reg = self.reader()?;
        let pin = self.pool.fetch(tree.root)?;
        let g = pin.read()?;
        if page::tree(&g) != tree.id {
            return Err(self.corrupt(tree.root, "root of another tree"));
        }
        Ok(page::page_type(&g) == Some(PageType::Leaf) && node::count(&g) == 0)
    }

    /// Registers a tree read operation that starts now (TS-05 Reuse); it
    /// ends when the result is dropped.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] when the registry needs an overflow block
    /// and the pool cannot make room for its charge (TS-05 Registry).
    pub(crate) fn reader(&self) -> Result<Registered<'e>> {
        let pool = self.pool;
        self.trees
            .readers
            .enter(&self.trees.applied, Some(&|b| pool.reserve(b)))
    }

    /// Draws a new tree identifier (see [`Trees::drawn`]).
    pub(crate) fn draw_tree_id(&self) -> u64 {
        self.trees
            .drawn
            .fetch_add(1, crate::sync::atomic::Ordering::Relaxed)
    }

    /// Takes the write latch: the single writer (TS-16 commit latch).
    pub(crate) fn lock(&self) -> CommitLatch<'e> {
        self.trees.lock(self.pool, self.health)
    }

    /// Tests only: whether no thread holds the commit latch now.
    #[cfg(test)]
    pub(crate) fn latch_is_free(&self) -> bool {
        self.trees.write.try_lock().is_ok()
    }

    /// The lowest value registered by a running reader, `u64::MAX` if none.
    pub(crate) fn horizon(&self) -> u64 {
        self.trees.readers.horizon()
    }

    /// The number of the last write batch whose apply step has finished.
    pub(crate) fn applied(&self) -> u64 {
        self.trees
            .applied
            .load(crate::sync::atomic::Ordering::SeqCst)
    }
}

impl WriteState {
    /// The cursors of the free list.
    pub(crate) fn free_cursors(&self) -> Cursors {
        self.free.cursors()
    }

    /// The WAL state.
    pub(crate) fn log(&mut self) -> &mut LogState {
        &mut self.log
    }

    /// The WAL state, read-only.
    pub(crate) fn log_ref(&self) -> &LogState {
        &self.log
    }

    /// The next tree identifier.
    pub(crate) fn next_tree_id(&self) -> u64 {
        self.next_tree_id
    }

    /// Sets the snapshot horizon of the next batches (see
    /// [`WriteState::freeze`]); 0 freezes nothing.
    pub(crate) fn set_freeze_horizon(&mut self, horizon: u64) {
        self.freeze = horizon;
    }

    /// Sets the bytes the next batches take their page copies from before
    /// they ask the pool ([`Undo::prepaid`]), and returns the earlier ones.
    pub(crate) fn set_copy_reserve(&mut self, r: Option<Reservation>) -> Option<Reservation> {
        std::mem::replace(&mut self.undo.prepaid, r)
    }
}

/// Entries of one leaf copied under its latch by a scan.
#[derive(Default)]
struct Copied {
    bytes: Vec<u8>,
    items: Vec<(std::ops::Range<usize>, CopiedValue, Stamps)>,
}

enum CopiedValue {
    Inline(std::ops::Range<usize>),
    Overflow { len: u64, first: u64 },
}

impl Copied {
    /// Empties the copy, keeping its buffers.
    fn clear(&mut self) {
        self.bytes.clear();
        self.items.clear();
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    /// The bytes the copy holds on the heap.
    fn heap_bytes(&self) -> usize {
        self.bytes.capacity()
            + self.items.capacity()
                * std::mem::size_of::<(std::ops::Range<usize>, CopiedValue, Stamps)>()
    }

    fn get(&self, i: usize) -> (&[u8], Value<'_>, Stamps) {
        let (k, v, st) = &self.items[i];
        let v = match v {
            CopiedValue::Inline(r) => Value::Inline(&self.bytes[r.clone()]),
            CopiedValue::Overflow { len, first } => Value::Overflow {
                len: *len,
                first: *first,
            },
        };
        (&self.bytes[k.clone()], v, *st)
    }

    /// Replaces the contents with the entries of leaf `p` that start with
    /// `prefix` and are at or above the scan position `from`, raises `from`
    /// to the leaf's high key, and returns the leaf to continue at: its
    /// right link, unless no later key can start with `prefix`. `None` on a
    /// malformed leaf, which includes one whose links disagree: a leaf
    /// without a high key does not move the position, so a right link of
    /// its own would give its entries again without end (rmp #492).
    fn take(
        &mut self,
        p: &[u8],
        from: &mut Vec<u8>,
        prefix: &[u8],
        key_buf: &mut Vec<u8>,
    ) -> Option<Option<u64>> {
        self.bytes.clear();
        self.items.clear();
        let mut past = false;
        if !node::is_deleted(p) {
            node::leaf_for_each_from(p, from, key_buf, |k, v, st| {
                if !k.starts_with(prefix) {
                    past = true;
                    return false;
                }
                let ks = self.bytes.len();
                self.bytes.extend_from_slice(k);
                let key = ks..self.bytes.len();
                let value = match v {
                    Value::Inline(v) => {
                        let vs = self.bytes.len();
                        self.bytes.extend_from_slice(v);
                        CopiedValue::Inline(vs..self.bytes.len())
                    }
                    Value::Overflow { len, first } => CopiedValue::Overflow { len, first },
                };
                self.items.push((key, value, st));
                true
            })?;
        }
        if !node::is_deleted(p) && !node::links_agree(p) {
            return None;
        }
        let right = node::right(p);
        let hk = node::high_key(p);
        // Every key of this leaf's range is passed. A high key below the
        // position belongs to a page whose range grew behind the scan.
        if let Some(hk) = hk
            && hk > from.as_slice()
        {
            from.clear();
            from.extend_from_slice(hk);
        }
        // A high key above every key with the prefix ends the scan.
        let done =
            past || right == NONE || hk.is_some_and(|hk| !hk.starts_with(prefix) && hk > prefix);
        Some((!done).then_some(right))
    }
}
