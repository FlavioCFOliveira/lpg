//! The on-demand integrity check (TS-12), the oracle of the tree, recovery
//! and restore tests.
//!
//! It runs under the write latch, so no batch changes pages meanwhile, and
//! reads every page below the page count once, except the pages of a bulk
//! build's record that no tree uses:
//!
//! - **Checksum.** A page the pool holds dirty has no on-disk image yet
//!   (its checksum is set when it is written), so it is checked from its
//!   frame; every other page is read from the data file, bypassing the
//!   pool, and its checksum verified. Free-listed pages are read too: they
//!   keep a valid image. A build's record pages are not: a running build
//!   owns pages it has not written yet.
//! - **Trees.** From the directory (tree 0) to every tree it lists: page
//!   type, tree identifier, level, leaf encoding, key order within a page,
//!   keys within the bounds the parent's separators give, each high key
//!   equal to the parent's bound, the right links of each level in key
//!   order with the right-most page linking nowhere, and overflow chains.
//!   These are PostgreSQL amcheck's invariants (R-PG
//!   `contrib/amcheck/verify_nbtree.c`: item order, high key, parent key
//!   against child high key, sibling links). Each version entry has a
//!   delete stamp and follows the current entry of its base key (TS-06
//!   Version entries). No stamp is later than the last commit.
//! - **Garbage completeness** (TS-14 Garbage tree, design D6). Every
//!   entry with a delete stamp, version entries included, and every
//!   dropped tree has its garbage-tree entry, and the garbage tree holds no
//!   other entry: each entry found probes the garbage tree, and the count
//!   of garbage entries must equal the count of what they stand for. A
//!   dropped tree that garbage collection is freeing is walked from its
//!   cursor (TS-05 Directory entry): the subtrees below it are freed, so
//!   their sibling links and version entries are not checked.
//! - **Membership.** Every page below the page count is in exactly one of:
//!   page 0, a tree, the free list (trunk or listed page), the record of a
//!   bulk build (pages it owns that no tree uses,
//!   [`super::btree::bulk`]). A page reached
//!   twice, or never, is reported, as SQLite's "2nd reference to page" and
//!   "never used" (R-SQLITE `src/btree.c`, `checkRef`,
//!   `sqlite3BtreeIntegrityCheck`). Pages at or above the page count are
//!   the unused reserve and must not be referenced. As SQLite's `aPgRef`,
//!   the membership is one bit per page, reserved from the accountant for
//!   the check (rmp #88): until then it was a 16-byte owner per page, heap
//!   outside the cap that grew with the data file (3.7 MB at 1.9 GB, the
//!   RAM-bound test). A page claimed twice is reported with its second
//!   claimer.
//!
//! The cross-tree checks run after this one, under the commit latch
//! ([`crate::storage::engine::Engine::check_graphs`]): the records against
//! the identifier counter, the names and the constraints, adjacency against
//! edges, ONLINE indexes against data in both directions
//! ([`crate::index::check`]), and the statistics against a recount.
//! Leaves of either key form ([`super::btree::Keys`]) are decoded by their
//! own flag.

use super::btree::bulk::{decode_build_key, decode_ranges};
use super::btree::node::{self, NONE, Value};
use std::collections::HashMap;

use super::btree::{
    DIRECTORY, Store, Tree, decode_garbage_key, drop_cursor, garbage_key, version_base,
};
use super::datafile::Header;
use super::error::{Error, Result};
use super::freelist::{Cursors, decode_trunk};
use super::memory::Reservation;
use super::page::{self, PAGE_SIZE, PageType};

/// Problems reported before the check stops listing them.
pub(crate) const MAX_PROBLEMS: usize = 1000;

/// The pages the check goes over in its bitmap, without reading them, before
/// it asks again whether it is stopped.
const PAGES_PER_CHECK: u64 = 1 << 16;

/// An order-independent fingerprint of a set of entries, for the cross-tree
/// checks that compare the entries one tree needs with those another holds
/// (`graph_is_clean`, `src/storage/graph.rs`; `index_is_clean`,
/// `src/index/mod.rs`): the count and two wrapping sums of 64-bit mixes of
/// each entry under two seeds. Two equal sets give equal fingerprints; two
/// different sets give equal ones only if both sums collide at once, for
/// sets built by the engine rather than chosen against the mixes, so a
/// check that finds them different runs its exact pass. PostgreSQL's
/// amcheck `heapallindexed` checks that every heap tuple has its index
/// tuple the same way, by fingerprinting the index tuples in one pass and
/// probing them in one heap scan instead of one index lookup per tuple
/// (R-PG @ `71e406c` `contrib/amcheck/verify_nbtree.c:1487-1498`
/// fingerprints, `:2714-2790` `bt_tuple_present_callback` probes).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    count: u64,
    sums: [u64; 2],
}

impl Fingerprint {
    /// The two seeds, one per sum.
    const SEEDS: [u64; 2] = [0x9e37_79b9_7f4a_7c15, 0xd1b5_4a32_d192_ed03];

    /// The splitmix64 finaliser (Steele, Lea and Flood, "Fast splittable
    /// pseudorandom number generators", OOPSLA 2014).
    fn mix(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Adds the entry made of `words`.
    pub(crate) fn add_words(&mut self, words: &[u64]) {
        self.count += 1;
        for (seed, sum) in Self::SEEDS.into_iter().zip(&mut self.sums) {
            let mut h = seed;
            for &w in words {
                h = Self::mix(h ^ w).wrapping_add(seed);
            }
            *sum = sum.wrapping_add(Self::mix(h ^ words.len() as u64));
        }
    }

    /// Adds the entry `bytes`: its length, then its bytes in 8-byte
    /// little-endian words, the last one zero-padded.
    pub(crate) fn add_bytes(&mut self, bytes: &[u8]) {
        self.count += 1;
        for (seed, sum) in Self::SEEDS.into_iter().zip(&mut self.sums) {
            let mut h = Self::mix(seed ^ bytes.len() as u64).wrapping_add(seed);
            for chunk in bytes.chunks(8) {
                let mut w = [0u8; 8];
                w[..chunk.len()].copy_from_slice(chunk);
                h = Self::mix(h ^ u64::from_le_bytes(w)).wrapping_add(seed);
            }
            *sum = sum.wrapping_add(Self::mix(h));
        }
    }
}

/// Shape figures of one tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TreeStats {
    /// Tree identifier.
    pub(crate) id: u64,
    /// Levels, leaves included.
    pub(crate) height: u32,
    /// Leaf pages.
    pub(crate) leaves: u64,
    /// Inner pages.
    pub(crate) inner: u64,
    /// Overflow pages.
    pub(crate) overflow: u64,
    /// Entries.
    pub(crate) entries: u64,
    /// Bytes used in leaves: fixed fields, high key, entries and restart
    /// array (M-LAYOUT's "leaf bytes used").
    pub(crate) leaf_bytes: u64,
}

/// The result of an integrity check.
#[derive(Debug, Default)]
pub(crate) struct Report {
    /// Every problem found, at most [`MAX_PROBLEMS`]; empty if the
    /// database is intact.
    pub(crate) problems: Vec<String>,
    /// Figures of each tree, the directory first.
    pub(crate) trees: Vec<TreeStats>,
    /// Pages below the page count.
    pub(crate) page_count: u64,
    /// Free-list trunk pages.
    pub(crate) trunk_pages: u64,
    /// Pages listed as free.
    pub(crate) free_pages: u64,
}

impl Report {
    /// Whether no problem was found.
    pub(crate) fn is_ok(&self) -> bool {
        self.problems.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Header,
    Tree(u64),
    Trunk,
    Free,
    /// A page of a bulk build's record, not in its tree.
    Build(u64),
}

struct Checker<'s, 'e> {
    store: &'s Store<'e>,
    /// One bit per page below the page count: claimed.
    claimed: Vec<u64>,
    /// The accountant's bytes for `claimed`.
    _claimed_charge: Reservation,
    report: Report,
    bad_checksum: bool,
    buf: Vec<u8>,
    /// The key of the last entry, not a version entry, of the tree being
    /// checked, in key order: the base key its version entries follow.
    base: Option<Vec<u8>>,
    /// The garbage tree, probed for each delete-stamped entry.
    garbage: Option<Tree>,
    /// The walk cursor of the dropped tree being checked, while garbage
    /// collection frees it: the subtrees whose keys all lie below it are
    /// freed and not visited.
    freed_below: Option<Vec<u8>>,
    /// Delete-stamped entries found, each with its garbage entry or a
    /// problem reported.
    stamped: u64,
    /// The last commit timestamp: no entry has a later stamp.
    newest: u64,
    /// Page buffers of visits that have ended, one per tree level at most
    /// (rmp #221).
    pages: Vec<Vec<u8>>,
    /// The keys of the leaf being visited, one after the other, and the
    /// end of each (rmp #221).
    leaf_keys: Vec<u8>,
    leaf_ends: Vec<usize>,
}

/// Per-level state of a tree walk: the last page seen and its right link.
type LevelLast = Vec<Option<(u64, u64)>>;

impl Checker<'_, '_> {
    fn problem(&mut self, msg: String) {
        if self.report.problems.len() < MAX_PROBLEMS {
            self.report.problems.push(msg);
        }
    }

    /// Claims page `p` for `who`. Returns whether the claim is the first.
    fn claim(&mut self, p: u64, who: Owner, from: &str) -> bool {
        if p >= self.report.page_count {
            self.problem(format!(
                "page {p}, referenced by {from}, is at or above the page count {}",
                self.report.page_count
            ));
            return false;
        }
        let (word, bit) = ((p / 64) as usize, 1u64 << (p % 64));
        if self.claimed[word] & bit != 0 {
            self.problem(format!(
                "page {p} is in two places: claimed again by {who:?} (referenced by {from})"
            ));
            return false;
        }
        self.claimed[word] |= bit;
        true
    }

    /// Loads page `p` into `self.buf`: from its frame if the pool holds it
    /// dirty, else from the data file with its checksum verified. Returns
    /// `false` after reporting a checksum failure.
    fn load(&mut self, p: u64) -> Result<bool> {
        self.store.check_stopped()?;
        if let Some((pin, true)) = self.store.pool.resident(p) {
            let g = pin.read()?;
            self.buf.copy_from_slice(&g);
            return Ok(true);
        }
        if self.store.data.read_page_unverified(p, &mut self.buf)? {
            Ok(true)
        } else {
            self.bad_checksum = true;
            self.problem(format!("page {p} fails its checksum"));
            Ok(false)
        }
    }

    fn check_header(&mut self, free: Cursors, next_tree_id: u64) -> Result<Option<Header>> {
        self.claim(0, Owner::Header, "the file");
        if !self.load(0)? {
            return Ok(None);
        }
        match Header::decode(&self.buf) {
            Err(e) => {
                self.problem(format!("page 0: {e}"));
                Ok(None)
            }
            Ok(h) => {
                let mem = (free, next_tree_id, self.report.page_count);
                let disk = (Cursors::of(&h), h.next_tree_id, h.page_count);
                if mem != disk {
                    self.problem(format!(
                        "page 0 holds (free list, next tree id, page count) = {disk:?}, \
                         the open database {mem:?}"
                    ));
                }
                Ok(Some(h))
            }
        }
    }

    /// Streams the free list from its head trunk (TS-05 Free space): each
    /// trunk and listed page is claimed once, only the head trunk has taken
    /// entries, `max_batch` never decreases along the chain and is at most
    /// `applied`, the last batch applied, the chain ends at page 0's tail
    /// trunk, and the listed pages add up to page 0's free page count. One
    /// trunk is held in memory at a time.
    fn check_free_list(&mut self, h: &Header, applied: u64) -> Result<()> {
        let mut trunk = h.free_list_head;
        let (mut last, mut trunks, mut listed, mut batch) = (NONE, 0u64, 0u64, 0u64);
        while trunk != NONE {
            if !self.claim(trunk, Owner::Trunk, "the free-list chain") {
                break;
            }
            trunks += 1;
            last = trunk;
            if !self.load(trunk)? {
                break;
            }
            let t = match decode_trunk(&self.buf) {
                Err(e) => {
                    self.problem(format!("free-list trunk {trunk}: {e}"));
                    break;
                }
                Ok(t) => t,
            };
            if trunks > 1 && t.taken != 0 {
                self.problem(format!(
                    "free-list trunk {trunk} is not first but has taken entries"
                ));
            }
            if t.max_batch < batch || t.max_batch > applied {
                self.problem(format!(
                    "free-list trunk {trunk} has max_batch {} after {batch}, last applied {applied}",
                    t.max_batch
                ));
            }
            batch = t.max_batch;
            for &p in &t.pages {
                // A free page keeps a valid image (TS-05), which migration
                // reads (TS-28): its checksum is verified, one page at a
                // time through `self.buf` (`t` holds the trunk's entries).
                if self.claim(p, Owner::Free, &format!("free-list trunk {trunk}")) {
                    self.load(p)?;
                }
            }
            listed += t.pages.len() as u64;
            trunk = t.next;
        }
        self.report.trunk_pages = trunks;
        self.report.free_pages = listed;
        if trunk == NONE && (last, listed) != (h.free_list_tail, h.free_pages) {
            self.problem(format!(
                "the free list ends at trunk {last} with {listed} pages; page 0 holds \
                 tail {} and {} pages",
                h.free_list_tail, h.free_pages
            ));
        }
        Ok(())
    }

    /// Checks `tree` and returns the entries of its leaves when `collect`
    /// (the directory).
    fn check_tree(&mut self, tree: Tree, collect: bool) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut stats = TreeStats {
            id: tree.id(),
            ..TreeStats::default()
        };
        let mut out = Vec::new();
        if tree.root() == NONE || tree.root() >= self.report.page_count {
            self.problem(format!(
                "tree {}: root {} outside the page count",
                tree.id(),
                tree.root()
            ));
            self.report.trees.push(stats);
            return Ok(out);
        }
        // The root's level gives the height; `visit` claims and checks it.
        if !self.load(tree.root())? {
            self.report.trees.push(stats);
            return Ok(out);
        }
        let height = u32::from(node::level(&self.buf)) + 1;
        stats.height = height;
        self.base = None;
        let mut last: LevelLast = vec![None; height as usize];
        let from = format!("the directory entry of tree {}", tree.id());
        self.visit(
            tree,
            tree.root(),
            height - 1,
            None,
            None,
            &mut last,
            &mut stats,
            collect.then_some(&mut out),
            &from,
        )?;
        for (level, l) in last.iter().enumerate() {
            if let Some((p, right)) = *l
                && right != NONE
            {
                self.problem(format!(
                    "tree {}: page {p}, last of level {level}, links right to {right}",
                    tree.id()
                ));
            }
        }
        self.report.trees.push(stats);
        Ok(out)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the walk state of one page: bounds, level states, figures, output"
    )]
    fn visit(
        &mut self,
        tree: Tree,
        p: u64,
        level: u32,
        low: Option<&[u8]>,
        high: Option<&[u8]>,
        last: &mut LevelLast,
        stats: &mut TreeStats,
        collect: Option<&mut Vec<(Vec<u8>, Vec<u8>)>>,
        from: &str,
    ) -> Result<()> {
        let id = tree.id();
        if !self.claim(p, Owner::Tree(id), from) || !self.load(p)? {
            return Ok(());
        }
        // PERF: the loaded page is visited in its own buffer while the
        // children load into a buffer of an ended visit, not a new zeroed
        // page per visit (rmp #221 FINDING: 1.05 GB per check). `load`
        // overwrites a buffer whole.
        let spare = self.pages.pop().unwrap_or_else(|| vec![0u8; PAGE_SIZE]);
        let page = std::mem::replace(&mut self.buf, spare);
        let r = self.visit_page(&page, tree, p, level, low, high, last, stats, collect);
        self.pages.push(page);
        r
    }

    /// [`Checker::visit`] of page `p`, loaded into `page`.
    #[allow(clippy::too_many_arguments)]
    fn visit_page(
        &mut self,
        page: &[u8],
        tree: Tree,
        p: u64,
        level: u32,
        low: Option<&[u8]>,
        high: Option<&[u8]>,
        last: &mut LevelLast,
        stats: &mut TreeStats,
        mut collect: Option<&mut Vec<(Vec<u8>, Vec<u8>)>>,
    ) -> Result<()> {
        let id = tree.id();
        let here = format!("tree {id} page {p}");
        // Sibling link of the previous page at this level.
        if let Some((prev, right)) = last[level as usize]
            && right != p
        {
            self.problem(format!(
                "tree {id}: page {prev} links right to {right}, but the next page of level {level} is {p}"
            ));
        }
        last[level as usize] = Some((p, node::right(page)));
        let kind = page::page_type(page);
        let expected = if level == 0 {
            PageType::Leaf
        } else {
            PageType::Inner
        };
        if kind != Some(expected) {
            self.problem(format!("{here}: type {kind:?}, expected {expected:?}"));
            return Ok(());
        }
        if page::tree(page) != id || u32::from(node::level(page)) != level || node::is_deleted(page)
        {
            self.problem(format!(
                "{here}: tree id {}, level {}, deleted {}; expected tree {id}, level {level}, live",
                page::tree(page),
                node::level(page),
                node::is_deleted(page)
            ));
            return Ok(());
        }
        if node::body_start(page).is_none() {
            self.problem(format!("{here}: malformed high-key length"));
            return Ok(());
        }
        if node::high_key(page) != high {
            self.problem(format!("{here}: high key differs from the parent's bound"));
        }
        if level == 0 {
            // Keys of the leaf, in stored order, one after the other.
            // PERF: in buffers kept by the checker, not a vector per key
            // (rmp #221 FINDING: 9.6 M allocations per check).
            let mut keys = std::mem::take(&mut self.leaf_keys);
            let mut ends = std::mem::take(&mut self.leaf_ends);
            keys.clear();
            ends.clear();
            let mut chains = Vec::new();
            let mut collected = Vec::new();
            // Version entries (TS-06, TS-12): each has a delete stamp and
            // follows the current entry of its base key. In a tree being
            // freed, the current entry may be in a freed leaf.
            let mut versions_bad = Vec::new();
            let mut deleted = Vec::new();
            let probe = self
                .garbage
                .filter(|g| g.id() != id && id != DIRECTORY.id());
            let check_versions = self.freed_below.is_none();
            let base = &mut self.base;
            let newest = self.newest;
            match node::leaf_entries(page, |_, e| {
                if e.stamps.created.max(e.stamps.deleted) > newest {
                    versions_bad.push(format!(
                        "entry {:?} created at {} and deleted at {}, after the last commit {newest}",
                        e.key, e.stamps.created, e.stamps.deleted
                    ));
                }
                if probe.is_some() && e.stamps.deleted != 0 {
                    deleted.push((e.stamps.deleted, e.key.to_vec()));
                }
                if e.stamps.version && check_versions {
                    if e.stamps.deleted == 0 {
                        versions_bad.push(format!("version entry {:?} has no delete stamp", e.key));
                    }
                    if base.is_none() || base.as_deref() != version_base(e.key) {
                        versions_bad.push(format!(
                            "version entry {:?} has no current entry for its base key",
                            e.key
                        ));
                    }
                } else {
                    let b = base.get_or_insert_with(Vec::new);
                    b.clear();
                    b.extend_from_slice(e.key);
                }
                keys.extend_from_slice(e.key);
                ends.push(keys.len());
                match e.value {
                    Value::Overflow { len, first } => chains.push((len, first)),
                    Value::Inline(v) => {
                        if collect.is_some() {
                            collected.push((e.key.to_vec(), v.to_vec()));
                        }
                    }
                }
            }) {
                Err(e) => {
                    self.problem(format!("{here}: {e}"));
                    return Ok(());
                }
                Ok(v) => {
                    stats.leaves += 1;
                    stats.entries += v.count() as u64;
                    stats.leaf_bytes += (node::BODY
                        + node::high_key(page).map_or(0, <[u8]>::len)
                        + v.used_bytes()) as u64;
                }
            }
            for msg in versions_bad {
                self.problem(format!("{here}: {msg}"));
            }
            if let Some(g) = probe {
                for (d, k) in deleted {
                    self.stamped += 1;
                    if self.store.get_stamps(g, &garbage_key(d, id, &k))?.is_none() {
                        self.problem(format!(
                            "{here}: entry {k:?} delete-stamped at {d} has no garbage entry"
                        ));
                    }
                }
            }
            if let Some(c) = collect.as_deref_mut() {
                c.extend(collected);
            }
            let r = (|| -> Result<()> {
                for (len, first) in chains {
                    self.check_overflow(id, len, first, &here)?;
                    stats.overflow += len.div_ceil(node::OVERFLOW_CAP as u64);
                }
                let key = |i: usize| &keys[if i == 0 { 0 } else { ends[i - 1] }..ends[i]];
                self.check_keys(&here, ends.len(), key, low, high);
                Ok(())
            })();
            self.leaf_keys = keys;
            self.leaf_ends = ends;
            return r;
        }
        // Keys of the page, in stored order.
        let mut keys: Vec<Vec<u8>> = Vec::new();
        let mut children = vec![node::leftmost(page)];
        if let Err(e) = node::inner_entries(page, |k, c| {
            keys.push(k.to_vec());
            children.push(c);
        }) {
            self.problem(format!("{here}: {e}"));
            return Ok(());
        }
        stats.inner += 1;
        self.check_keys(&here, keys.len(), |i| keys[i].as_slice(), low, high);
        for (i, &c) in children.iter().enumerate() {
            let lo = if i == 0 {
                low
            } else {
                Some(keys[i - 1].as_slice())
            };
            let hi = keys.get(i).map(Vec::as_slice).or(high);
            if let (Some(freed), Some(h)) = (self.freed_below.as_deref(), hi)
                && h <= freed
            {
                continue;
            }
            self.visit(
                tree,
                c,
                level - 1,
                lo,
                hi,
                last,
                stats,
                collect.as_deref_mut(),
                &here,
            )?;
        }
        Ok(())
    }

    /// Keys strictly ascending, within `[low, high)`: the `n` keys
    /// `key(0) .. key(n - 1)`.
    fn check_keys<'k>(
        &mut self,
        here: &str,
        n: usize,
        key: impl Fn(usize) -> &'k [u8],
        low: Option<&[u8]>,
        high: Option<&[u8]>,
    ) {
        for i in 0..n.saturating_sub(1) {
            if key(i) >= key(i + 1) {
                self.problem(format!("{here}: keys {i} and {} out of order", i + 1));
            }
        }
        if let (Some(lo), true) = (low, n > 0)
            && key(0) < lo
        {
            self.problem(format!("{here}: first key below the parent's separator"));
        }
        if let (Some(hi), true) = (high, n > 0)
            && key(n - 1) >= hi
        {
            self.problem(format!("{here}: last key at or above the high key"));
        }
    }

    fn check_overflow(&mut self, id: u64, len: u64, first: u64, from: &str) -> Result<()> {
        let mut p = first;
        let mut got = 0u64;
        while p != NONE && got < len {
            if !self.claim(p, Owner::Tree(id), from) || !self.load(p)? {
                return Ok(());
            }
            if page::page_type(&self.buf) != Some(PageType::Overflow) || page::tree(&self.buf) != id
            {
                self.problem(format!(
                    "{from}: page {p} is not an overflow page of tree {id}"
                ));
                return Ok(());
            }
            let Some((next, bytes)) = node::overflow(&self.buf) else {
                self.problem(format!("{from}: overflow page {p} is malformed"));
                return Ok(());
            };
            got += bytes.len() as u64;
            p = next;
        }
        if got != len || p != NONE {
            self.problem(format!(
                "{from}: overflow chain at {first} holds {got} bytes, value has {len}"
            ));
        }
        Ok(())
    }
}

impl Checker<'_, '_> {
    /// Garbage completeness (module documentation): every dropped tree of
    /// `listed` has its garbage entry; every garbage entry names a tree of
    /// `listed`, and a dropped tree's entry its drop timestamp; and the
    /// garbage entries number the delete-stamped entries found plus the
    /// dropped trees. Streams the garbage tree; holds one entry at a time.
    fn check_garbage(&mut self, g: Tree, listed: &HashMap<u64, u64>) -> Result<()> {
        let mut drops = 0u64;
        for (&id, &d) in listed {
            if d != 0 {
                drops += 1;
                if self
                    .store
                    .get_stamps(g, &garbage_key(d, DIRECTORY.id(), &id.to_be_bytes()))?
                    .is_none()
                {
                    self.problem(format!("dropped tree {id} has no garbage entry"));
                }
            }
        }
        let mut entries = 0u64;
        let mut bad = Vec::new();
        self.store.scan_prefix(g, b"", |k, _| {
            entries += 1;
            match decode_garbage_key(k) {
                None => bad.push(format!("garbage entry {k:?} is malformed")),
                Some((d, 0, key)) => {
                    let id = <[u8; 8]>::try_from(key).map(u64::from_be_bytes);
                    if !id.is_ok_and(|id| listed.get(&id) == Some(&d)) {
                        bad.push(format!("garbage entry {k:?} names no tree dropped at {d}"));
                    }
                }
                Some((_, t, _)) => {
                    if !listed.contains_key(&t) {
                        bad.push(format!("garbage entry {k:?} names tree {t}, not listed"));
                    }
                }
            }
            bad.len() < MAX_PROBLEMS
        })?;
        for msg in bad {
            self.problem(msg);
        }
        if entries != self.stamped + drops {
            self.problem(format!(
                "the garbage tree holds {entries} entries, for {} delete-stamped entries \
                 and {drops} dropped trees",
                self.stamped
            ));
        }
        Ok(())
    }
}

impl Store<'_> {
    /// Checks the whole database (TS-12) and reports every problem found.
    /// A checksum failure also sets the unusable latch, as on any read.
    ///
    /// # Errors
    ///
    /// I/O errors; [`Error::Unusable`] if the latch was already set;
    /// [`Error::MemoryLimit`] if the membership bitmap (one bit per page)
    /// does not fit the cap; [`Error::Stopped`], at the next page read or
    /// after [`PAGES_PER_CHECK`] pages of the bitmap, once the request the
    /// store is for is stopped.
    pub(crate) fn check(&self) -> Result<Report> {
        self.health.check()?;
        let st = self.lock();
        let page_count = self.data.page_count();
        let words = page_count.div_ceil(64);
        let charge = self.pool.reserve(words * 8)?;
        let mut c = Checker {
            store: self,
            claimed: vec![0; words as usize],
            _claimed_charge: charge,
            report: Report {
                page_count,
                ..Report::default()
            },
            bad_checksum: false,
            buf: vec![0u8; PAGE_SIZE],
            base: None,
            pages: Vec::new(),
            leaf_keys: Vec::new(),
            leaf_ends: Vec::new(),
            garbage: self.trees.garbage(),
            freed_below: None,
            stamped: 0,
            newest: st.log_ref().counters.commit_ts,
        };
        if let Some(h) = c.check_header(st.free_cursors(), st.next_tree_id())? {
            c.check_free_list(&h, self.applied())?;
        }
        let entries = c.check_tree(DIRECTORY, true)?;
        // Every tree of the directory, with its drop timestamp (0: live).
        let mut listed: HashMap<u64, u64> = HashMap::new();
        for (k, v) in entries {
            if let Some(owner) = decode_build_key(&k) {
                let Some(ranges) = decode_ranges(&v) else {
                    c.problem(format!("malformed build record of tree {owner}"));
                    continue;
                };
                let from = format!("the build record of tree {owner}");
                // Claimed, not read: a running build has pages it owns but
                // has not written yet, with no valid image.
                for (first, len) in ranges {
                    for p in first..first + len {
                        if p.is_multiple_of(PAGES_PER_CHECK) {
                            self.check_stopped()?;
                        }
                        c.claim(p, Owner::Build(owner), &from);
                    }
                }
                continue;
            }
            let (Ok(id), Some((root, _))) = (
                <[u8; 8]>::try_from(k.as_slice()),
                super::btree::decode_directory_entry(&v),
            ) else {
                c.problem("malformed directory entry".into());
                continue;
            };
            let id = u64::from_be_bytes(id);
            if id == 0 || id >= st.next_tree_id() {
                c.problem(format!(
                    "directory lists tree {id}, not below the next tree id"
                ));
            }
            let dropped = super::btree::decode_directory_entry(&v).map_or(0, |(_, d)| d);
            listed.insert(id, dropped);
            c.freed_below = drop_cursor(&v).map(<[u8]>::to_vec);
            c.check_tree(Tree::new(id, root), false)?;
            c.freed_below = None;
        }
        if let Some(g) = c.garbage {
            c.check_garbage(g, &listed)?;
        }
        for p in 0..page_count {
            if p.is_multiple_of(PAGES_PER_CHECK) {
                self.check_stopped()?;
            }
            if c.claimed[(p / 64) as usize] & (1 << (p % 64)) == 0 {
                c.problem(format!("page {p} is in no tree and not free"));
            }
        }
        drop(st);
        if c.bad_checksum {
            self.health.fail(Error::Corruption(
                "integrity check found a checksum failure".into(),
            ));
        }
        Ok(c.report)
    }
}

#[cfg(test)]
mod tests;
