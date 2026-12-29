//! The leaves of a batch of reads, found ahead of them (rmp #681).
//!
//! An expansion gives a batch of rows whose nodes lie anywhere in their tree.
//! Read one by one, each record costs a descent, most of it in the inner node
//! above the leaf, and then a search in a leaf that is not in the processor's
//! caches. At LDBC SNB SF1 the descents alone were 7 % of IC9 and 10 % of
//! IC3, and the misses in the leaves as much again.
//!
//! [`Store::find_ahead`] takes the keys of a batch, sorts them and finds the
//! leaf of each: keys that follow one another share the inner node, which is
//! searched forward from the last key. [`Store::touch_ahead`] then loads the
//! parts of [`GROUP`] leaves that their searches start with in one loop, so
//! that the cache misses overlap instead of following one another.
//!
//! **Only places are found, never entries.** Each read still happens where
//! its row is evaluated, through the usual functions, which go to the leaf
//! found instead of descending. So the rows, their order, the errors, the
//! charges, the entries read and the read set are those of the reads alone.
//! Neither function reads a page from storage or reports an error: at a page
//! that is not in the cache, that is damaged or that memory refuses, they
//! give up, and the read meets the page itself, if its row is reached.
//!
//! **Why a leaf found ahead is the right one.** The argument is that of
//! [`super::near`]. The search registers, loads the number `a` of the last
//! applied batch and finds, in a live inner node, the child `L` for key `k`.
//! The read registers, loads that number again and uses `L` only if it is
//! still `a` and if `L`, under its latch, is a leaf of the tree that is not
//! deleted and whose high key is above the key read. It is then in the state
//! of a reader that paused between the inner node and `L`. `L` holds no key
//! range that starts above `k`: a split lowers only its high key and a merge
//! only extends it to the left. It is therefore also right for a key above
//! `k`, such as the entries of the same node in another direction.
//!
//! **Latches.** The search holds one page at a time, as a descent does.
//! [`Store::touch_ahead`] holds up to [`GROUP`] shared latches, which it only
//! tries to take, so it never waits while it holds one
//! ([`crate::storage::pool::Pool::look_at`]).
//!
//! **Memory.** At most [`ROWS`] keys of two sets, 64 KiB for a transaction,
//! whatever the data: part of the allowance of a statement (TS-08).
//!
//! References (concepts only, no code copied): RocksDB's `MultiGet` sorts its
//! keys and looks them up in batches of 32 that share the blocks they fall in
//! (R-ROCKS @ `72d4f0b` `table/multiget_context.h:65-150`); PostgreSQL sorts
//! the array keys of an index scan and moves through the leaves in their order
//! (R-PG @ `9d8a5ab` `src/backend/access/nbtree/nbtpreprocesskeys.c`
//! `_bt_sort_array_elements`); DuckDB loads the hash table entries of a whole
//! vector first, since "a loop that only loads keeps many cache misses in
//! flight" (R-DUCK @ `767d6279` `src/execution/join_hashtable.cpp:366`).

use super::{Nearby, Store, Tree, node};
use crate::storage::page::{self, PageType};
use crate::storage::pool::GROUP;

/// The set of the nodes of a graph.
pub(crate) const NODES: usize = 0;

/// The set of the adjacency of a graph.
pub(crate) const EDGES: usize = 1;

/// The sets a transaction keeps: an operator that expands goes on with its
/// batch after a filter below it has read the nodes of the next one.
pub(super) const SETS: usize = 2;

/// The most rows leaves are found for at once.
pub(crate) const ROWS: usize = 1024;

/// Longest key: a node and what follows it.
const KEY: usize = 40;

/// The longest walk to an inner node: more than any height, with room for
/// steps to the right past concurrent splits.
const STEPS: usize = 32;

#[cfg(test)]
std::thread_local! {
    /// Tests only: runs at the end of the next search, before it says of which
    /// batch its leaves are.
    pub(super) static SEARCHED: std::cell::Cell<Option<fn(&Store<'_>)>> =
        const { std::cell::Cell::new(None) };
}

/// The leaves found for the rows of a batch. Row `i` reads keys that start
/// with an identifier, eight bytes, and are at or above that identifier
/// followed by `suffix`.
#[derive(Default)]
pub(crate) struct Places {
    /// The tree, 0 for no batch: no tree has that number.
    tree: u64,
    /// The last batch applied before the search.
    applied: u64,
    suffix: Vec<u8>,
    /// Identifier and leaf of each row; leaf 0, the header, for none.
    rows: Vec<(u64, u64)>,
    /// The row that is read now.
    row: usize,
    /// The leaf used last.
    last: u64,
    /// The rows in the order of their keys.
    sorted: Vec<(u64, u16)>,
}

impl Places {
    /// Starts a batch: row `i` reads the `i`th of `ids`, `None` for a row
    /// that reads nothing. Rows after the first [`ROWS`] are left out.
    pub(crate) fn start(&mut self, suffix: &[u8], ids: impl Iterator<Item = Option<u64>>) {
        self.tree = 0;
        self.row = 0;
        self.suffix.clear();
        self.suffix.extend_from_slice(suffix);
        self.rows.clear();
        self.sorted.clear();
        for (i, id) in ids.take(ROWS).enumerate() {
            self.rows.push((id.unwrap_or(0), 0));
            if let Some(id) = id {
                self.sorted.push((id, i as u16));
            }
        }
        self.sorted.sort_unstable();
    }

    /// Goes to row `i`.
    #[inline]
    pub(crate) fn go_to(&mut self, i: usize) {
        self.row = i;
    }

    /// The leaf found for `key` of `tree`, if the current row reads it and
    /// `applied` is still the last batch applied.
    #[inline]
    fn find(&self, tree: u64, key: &[u8], applied: u64) -> Option<u64> {
        if self.tree != tree || self.applied != applied {
            return None;
        }
        let &(id, leaf) = self.rows.get(self.row)?;
        let (head, rest) = key.split_first_chunk()?;
        (leaf != 0 && *head == id.to_be_bytes() && rest >= &self.suffix[..]).then_some(leaf)
    }

    /// Tests only: as if no batch had been applied since the search but the
    /// ones up to `applied`, the state of a read while the last one runs.
    #[cfg(test)]
    pub(super) fn assume_applied(&mut self, applied: u64) {
        self.applied = applied;
    }

    /// Tests only: the leaf of the current row, replaced by `page` if given.
    #[cfg(test)]
    pub(super) fn leaf(&mut self, page: Option<u64>) -> u64 {
        let leaf = &mut self.rows[self.row].1;
        *leaf = page.unwrap_or(*leaf);
        *leaf
    }

    /// Whether `page` is another leaf than the last one used, which it
    /// replaces.
    pub(super) fn is_another(&mut self, page: u64) -> bool {
        std::mem::replace(&mut self.last, page) != page
    }
}

impl Nearby {
    /// The set and the leaf found ahead for `key` of `tree`.
    #[inline]
    pub(super) fn find_ahead(&self, tree: u64, key: &[u8], applied: u64) -> Option<(usize, u64)> {
        let sets = self.ahead()?;
        (0..SETS).find_map(|i| Some((i, sets[i].find(tree, key, applied)?)))
    }
}

impl Store<'_> {
    /// Finds the leaves of the batch `p` was started with, in `tree`, as far
    /// as the pages on the way are in the cache; whether it found any
    /// (module documentation).
    pub(crate) fn find_ahead(&self, tree: Tree, p: &mut Places) -> bool {
        let n = 8 + p.suffix.len();
        let Ok(_reg) = self.reader() else {
            return false;
        };
        if n > KEY {
            return false;
        }
        let applied = self.applied();
        let mut key = [0; KEY];
        key[8..n].copy_from_slice(&p.suffix);
        let mut at = 0;
        while at < p.sorted.len() {
            key[..8].copy_from_slice(&p.sorted[at].0.to_be_bytes());
            let Some(found) = self.route(tree, &mut key[..n], &p.sorted[at..], &mut p.rows) else {
                break;
            };
            at += found;
        }
        #[cfg(test)]
        if let Some(f) = SEARCHED.take() {
            f(self);
        }
        p.applied = applied;
        p.last = 0;
        p.tree = if at > 0 { tree.id } else { 0 };
        at > 0
    }

    /// Descends to the lowest inner node for `key`, the key of the first of
    /// `sorted`, and gives `rows` the leaves of the keys of `sorted` that
    /// this node covers. Returns their number, at least 1; `None` when a page
    /// is not in the cache or not what it should be, or when the root is a
    /// leaf.
    fn route(
        &self,
        tree: Tree,
        key: &mut [u8],
        sorted: &[(u64, u16)],
        rows: &mut [(u64, u64)],
    ) -> Option<usize> {
        let mut page_no = tree.root;
        for _ in 0..STEPS {
            let pin = self.pool.fetch_cached(page_no)?;
            let g = pin.read().ok()?;
            if page::tree(&g) != tree.id {
                return None;
            }
            if node::is_deleted(&g) || node::beyond_high_key(&g, key) {
                page_no = node::right(&g);
                continue;
            }
            if page::page_type(&g) != Some(PageType::Inner) {
                return None;
            }
            if node::level(&g) > 1 {
                page_no = node::inner_child(&g, key)?.1;
                continue;
            }
            let (mut slot, mut done) = (0, 0);
            for &(id, row) in sorted {
                key[..8].copy_from_slice(&id.to_be_bytes());
                if node::beyond_high_key(&g, key) {
                    break;
                }
                let leaf;
                (slot, leaf) = node::inner_child_from(&g, key, slot)?;
                rows[usize::from(row)].1 = leaf;
                done += 1;
            }
            return Some(done);
        }
        None
    }

    /// Loads what the searches of the leaves of the [`GROUP`] rows from the
    /// current one on read first (module documentation).
    pub(crate) fn touch_ahead(&self, p: &Places) {
        if p.tree == 0 {
            return;
        }
        let mut pages = [0; GROUP];
        let mut n = 0;
        for &(_, leaf) in p.rows.iter().skip(p.row).take(GROUP) {
            // Neighbours in a leaf are read one after the other.
            if leaf != 0 && (n == 0 || pages[n - 1] != leaf) {
                pages[n] = leaf;
                n += 1;
            }
        }
        // One leaf has no other misses to overlap with.
        if n < 2 {
            return;
        }
        // A page taken again since then holds something else, which `look`
        // accepts: no registration is needed.
        self.pool.look_at(&pages[..n], |leaves| {
            let mut sum = 0;
            for step in 0..node::LOOKS {
                for g in leaves.iter().flatten() {
                    sum += node::look(g, step);
                }
            }
            // The loads are the purpose: they must not be optimised away.
            std::hint::black_box(sum);
        });
    }
}
