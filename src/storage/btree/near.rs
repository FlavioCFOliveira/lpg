//! The leaves a reader last found, so that a run of reads of neighbouring
//! keys makes one descent per leaf, not one per key (rmp #501).
//!
//! A label scan reads the record of each node it finds, in ascending
//! identifier order, and an expansion in several directions reads several
//! prefixes of one node: neighbouring keys, most of them in one leaf, each
//! read by its own descent from the root. A [`Nearby`] keeps, per tree, the
//! leaf the last descent reached.
//!
//! **When a leaf is kept.** Copying a leaf's bounds costs a few per cent of
//! a descent, which reads of keys in random order never earn back: the short
//! reads of LDBC SNB lost 2.0 to 2.5 % while every descent did it (rmp #484).
//! So each tree has a counter, as a branch predictor has (J. E. Smith, "A
//! study of branch prediction strategies", ISCA 1981): a descent that ends in
//! the leaf of the last one, or a read that needs none, raises it by
//! [`SAME`], a descent that ends elsewhere lowers it by one, and a descent
//! keeps its leaf only from [`KEEP`] on. Until descents of a tree met in one
//! leaf twice, a read stores a page number and nothing more. The step up is
//! larger than the step down, so that two reads in each of many leaves (a
//! node's entries in two directions) keep the counter up.
//!
//! A tree whose root is its only leaf has no descent to save and takes no
//! part. The trees of a small catalog are such, and every statement reads
//! them many times: with them, the short reads kept leaves for nothing (rmp
//! #501). PostgreSQL also keeps a leaf only where that is likely to pay: the
//! rightmost one, after an insert into it, in a B-tree of at least three
//! levels (R-PG @ `9d8a5ab` `src/backend/access/nbtree/nbtinsert.c:285-318,
//! 1420-1447`).
//!
//! **Why a kept leaf is still the right one.** A descent for key `k`
//! reaches, under its latch, the live leaf `L` whose key range holds
//! `[k, h)`, `h` being its high key. [`Nearby`] keeps `L`, `k`, `h` and the
//! number `a` of the last applied batch ([`super::Trees`]), loaded after the
//! read registered and before it descended. A later read for a key in
//! `[k, h)` registers, loads that number again and uses `L` only if it is
//! still `a`:
//!
//! - **`L` holds another page's content** only if a batch took it from the
//!   free list. No batch numbered `a` or below freed it, since the descent
//!   started after they ended and found it linked. Batch `a + 1`, which may
//!   be running, may free it but takes no page it freed itself (rmp #135,
//!   [`crate::storage::freelist::FreeList::allocate`]). Batch `a + 2` may
//!   take it only past the later read's registration, whose value is at most
//!   `a`. If its writer missed that registration, it did so after batch
//!   `a + 1` had raised the number, and all four accesses are sequentially
//!   consistent, so the read has then seen `a + 1` and descends
//!   ([`crate::storage::freelist::Readers::enter_detached`]).
//! - **`L` lost keys** to batch `a + 1`: a split lowers its high key and an
//!   unlink marks it deleted. Both are seen under the latch, and the read
//!   descends instead.
//! - **Batch `a + 1` is undone.** The undo restores `L` from its copy, or
//!   leaves it as the batch wrote it if the batch had taken it, until the
//!   number moves ([`super::Store::undo`]); a batch that takes such a page
//!   again waits for the reads registered before.
//!
//! The read is then in the state of one that registered before batch
//! `a + 1` and paused between `L`'s parent and `L`, which the B-link
//! protocol allows (TS-06 Concurrent readers). SQLite likewise keeps a
//! cursor's leaf and skips the descent when the wanted row is the next one
//! (`sqlite3BtreeTableMoveto`, R-SQLITE @ `27b37bc` `src/btree.c:5893-5909`),
//! and PostgreSQL checks a kept leaf again under its lock before it uses it
//! (`_bt_search_insert`, as above). Concepts only; no code copied.

use super::node;

/// Trees whose leaf is kept: the node, edge and adjacency trees of a graph
/// and an index.
const TREES: usize = 4;

/// Longest key kept. An adjacency key takes 33 bytes, a node or edge key 8;
/// a leaf with a longer bound is not kept.
const KEY: usize = 40;

/// What a read in the leaf of the last one adds to a tree's counter.
const SAME: u8 = 2;

/// The counter from which a descent keeps its leaf.
const KEEP: u8 = 3;

/// The counter's highest value: a run of reads in many leaves stops keeping
/// them after two descents in a row that each end in another leaf.
const TOP: u8 = 4;

/// A key of at most [`KEY`] bytes, held in place.
#[derive(Clone, Copy)]
struct Short {
    len: u8,
    bytes: [u8; KEY],
}

impl Short {
    fn new(k: &[u8]) -> Option<Short> {
        let mut bytes = [0; KEY];
        bytes.get_mut(..k.len())?.copy_from_slice(k);
        Some(Short {
            len: k.len() as u8,
            bytes,
        })
    }

    fn get(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// A key of a leaf's range, its high key (`None`: +∞) and the last batch
/// applied before the descent that found it.
#[derive(Clone, Copy)]
struct Bounds {
    applied: u64,
    from: Short,
    to: Option<Short>,
}

/// The leaf in which the last read of a tree ended. Page 0, the header, is
/// no leaf: the slot is free.
#[derive(Clone, Copy, Default)]
struct Last {
    tree: u64,
    page: u64,
    score: u8,
}

/// The last leaf read of each of a few trees (module documentation).
#[derive(Default)]
pub(crate) struct Nearby {
    last: [Last; TREES],
    /// The slot the next new tree replaces.
    next: u8,
    /// The bounds of the leaves in `last` that are kept, allocated when the
    /// first one is: a transaction of a few point reads has none.
    kept: Option<Box<[Option<Bounds>; TREES]>>,
    /// The reads that ended in another leaf than the read of the same tree
    /// before them ([`Nearby::far`]).
    far: u64,
    /// The leaves found ahead, allocated for the first batch that needs
    /// them.
    ahead: Option<Box<[super::ahead::Places; super::ahead::SETS]>>,
    /// Tests only: the reads that needed no descent.
    #[cfg(test)]
    pub(crate) used: u64,
    /// Tests only: the reads that used a leaf found ahead.
    #[cfg(test)]
    pub(crate) used_ahead: u64,
}

impl std::fmt::Debug for Nearby {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nearby").finish_non_exhaustive()
    }
}

impl Nearby {
    /// Whether any leaf was kept so far.
    #[inline]
    pub(super) fn keeps(&self) -> bool {
        self.kept.is_some()
    }

    /// The reads so far that ended in another leaf than the read of the same
    /// tree before them: what finding leaves ahead can save.
    #[inline]
    pub(crate) fn far(&self) -> u64 {
        self.far
    }

    /// The leaves found ahead, if any batch needed them.
    #[inline]
    pub(super) fn ahead(&self) -> Option<&[super::ahead::Places; super::ahead::SETS]> {
        self.ahead.as_deref()
    }

    /// The leaves found ahead, to be found for a batch.
    pub(crate) fn ahead_mut(&mut self) -> &mut [super::ahead::Places; super::ahead::SETS] {
        self.ahead.get_or_insert_default()
    }

    /// Counts a read that used the leaf `page`, found ahead.
    #[inline]
    pub(super) fn hit_ahead(&mut self, set: usize, page: u64) {
        if let Some(a) = &mut self.ahead
            && a[set].is_another(page)
        {
            self.far += 1;
        }
        #[cfg(test)]
        {
            self.used_ahead += 1;
        }
    }

    /// The leaf of `tree` whose range holds `key`, if it is kept and
    /// `applied` is still the last batch applied.
    pub(super) fn find(&self, tree: u64, key: &[u8], applied: u64) -> Option<u64> {
        let kept = self.kept.as_deref()?;
        let i = self.slot(tree)?;
        let b = kept[i].as_ref()?;
        (b.applied == applied && key >= b.from.get() && b.to.as_ref().is_none_or(|t| key < t.get()))
            .then_some(self.last[i].page)
    }

    /// Counts a read of `tree` that ended in the leaf [`Nearby::find`]
    /// returned.
    pub(super) fn hit(&mut self, tree: u64) {
        if let Some(i) = self.slot(tree) {
            self.last[i].score = TOP.min(self.last[i].score + SAME);
        }
        #[cfg(test)]
        {
            self.used += 1;
        }
    }

    /// Counts a descent for `key` in `tree` that reached the leaf `page`,
    /// whose bytes are `p`, and keeps the leaf if the counter says so;
    /// `applied` was loaded before the descent.
    #[inline]
    pub(super) fn reached(&mut self, tree: u64, page: u64, p: &[u8], key: &[u8], applied: u64) {
        let i = self.slot(tree).unwrap_or_else(|| {
            let i = usize::from(self.next);
            self.next = ((i + 1) % TREES) as u8;
            self.last[i] = Last::default();
            i
        });
        let l = &mut self.last[i];
        let score = if l.page == page {
            TOP.min(l.score + SAME)
        } else {
            self.far += 1;
            l.score.saturating_sub(1)
        };
        *l = Last { tree, page, score };
        if score >= KEEP {
            self.keep(i, p, key, applied);
        } else if let Some(kept) = self.kept.as_deref_mut() {
            // The bounds of another leaf than `page`.
            kept[i] = None;
        }
    }

    fn slot(&self, tree: u64) -> Option<usize> {
        self.last.iter().position(|l| l.tree == tree && l.page != 0)
    }

    /// Keeps the bounds of the leaf of slot `i`, whose bytes are `p`.
    #[inline(never)]
    fn keep(&mut self, i: usize, p: &[u8], key: &[u8], applied: u64) {
        let kept = self.kept.get_or_insert_default();
        let to = node::high_key(p).map(Short::new);
        kept[i] = match (Short::new(key), to) {
            (Some(from), None) => Some((from, None)),
            (Some(from), Some(Some(to))) => Some((from, Some(to))),
            _ => None,
        }
        .map(|(from, to)| Bounds { applied, from, to });
    }

    /// Tests only: as if no batch up to `applied` had been applied since the
    /// leaves were kept, the state of a read while that batch runs.
    #[cfg(test)]
    pub(super) fn assume_applied(&mut self, applied: u64) {
        for b in self.kept.iter_mut().flat_map(|k| k.iter_mut()).flatten() {
            b.applied = applied;
        }
    }

    /// Tests only: puts page `page` in the place of the leaf kept for `tree`.
    #[cfg(test)]
    pub(super) fn replace_page(&mut self, tree: u64, page: u64) {
        let i = self.slot(tree).expect("a leaf of the tree");
        self.last[i].page = page;
    }
}
