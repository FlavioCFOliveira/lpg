//! The private write set of a transaction (TS-14 Private write sets,
//! design D2, rmp #87).
//!
//! Every write is one entry of a [`SpillMap`], keyed by the 8-byte
//! big-endian tree identifier followed by the B+tree key, so the map's byte
//! order is `(tree, key)` order. The value is a tag byte, then the payload:
//!
//! | Tag | Meaning |
//! |---|---|
//! | 0 | delete stamp |
//! | 1 | put; the value follows |
//! | 2 | no write: a key the transaction created and then deleted, after the map spilled |
//!
//! The map stays in memory while its budget grants it bytes, up to
//! Q = min(64 MiB, cap / 8) (TS-08 Quotas) less the key locks and write
//! keys its first spill releases (rmp #130), and freezes its entries as a
//! sorted run in the database's `tmp/` folder when the budget refuses
//! (TS-05 Spill files). A lookup reads the in-memory entries, then the
//! runs from the newest; a cursor merges them, the newest value of each key
//! winning. Its files are removed when the write set is cleared or dropped
//! (abort, commit, crash: open empties `tmp/`).
//!
//! PostgreSQL's logical decoding keeps a transaction's changes in memory up
//! to `logical_decoding_work_mem` (64 MB by default) and then serialises
//! them to a per-transaction spill file (R-PG @ `71e406c`
//! `src/backend/replication/logical/reorderbuffer.c:4034-4068, 4135`;
//! `src/backend/utils/misc/postgresql.conf.sample:151`). DuckDB's
//! transaction-local storage writes the row groups of a large insert to the
//! database file before commit and keeps the rest in memory (R-DUCKDB
//! `src/storage/local_storage.cpp`, `OptimisticDataWriter`); lpg keeps the
//! spilled entries private, outside the data file, so no uncommitted byte
//! reaches a shared page (FR-REC-001, redo-only recovery).

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::storage::btree::Tree;
use crate::storage::error::{Error, Result};
use crate::storage::pool::Pool;
use crate::storage::spill::{Budget, MapCursor, SpillDir, SpillMap};

/// Tag of a delete stamp.
const DELETE: u8 = 0;
/// Tag of a put.
const PUT: u8 = 1;
/// Tag of a key that holds no write.
const NONE: u8 = 2;

/// The map key of `key` in tree `tree`.
fn map_key(tree: u64, key: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(8 + key.len());
    k.extend_from_slice(&tree.to_be_bytes());
    k.extend_from_slice(key);
    k
}

/// The write a map value holds: `Some(None)` a delete stamp,
/// `Some(Some(v))` a put of `v`, `None` no write.
fn decode(v: &[u8]) -> Result<Option<Option<&[u8]>>> {
    match v.split_first() {
        Some((&DELETE, [])) => Ok(Some(None)),
        Some((&PUT, rest)) => Ok(Some(Some(rest))),
        Some((&NONE, [])) => Ok(None),
        _ => Err(Error::Corruption("a malformed write-set entry".into())),
    }
}

/// A write as `(key, write)`, `write` `None` for a delete stamp.
pub(crate) type OwnEntry = (Vec<u8>, Option<Vec<u8>>);

/// A write as `(tree, key, write)`, `write` `None` for a delete stamp.
pub(crate) type WsEntry<'a> = (u64, &'a [u8], Option<&'a [u8]>);

/// A transaction's write set (module documentation).
pub(crate) struct WriteSet {
    map: SpillMap,
    /// The handle of every tree written, by identifier.
    trees: HashMap<u64, Tree>,
    /// Keys holding a write, per tree.
    counts: BTreeMap<u64, u64>,
    /// Trees whose entries no longer count: trees the transaction created
    /// and then dropped. Their identifiers are never drawn again.
    voided: HashSet<u64>,
}

impl WriteSet {
    /// An empty write set whose runs, if any, go to `dir`.
    pub(crate) fn new(dir: SpillDir) -> WriteSet {
        WriteSet {
            map: SpillMap::new(dir),
            trees: HashMap::new(),
            counts: BTreeMap::new(),
            voided: HashSet::new(),
        }
    }

    /// Keys holding a write.
    pub(crate) fn len(&self) -> u64 {
        self.counts.values().sum()
    }

    /// Whether no key holds a write.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether no write of tree `tree` can be in the map: it was never
    /// written (every map entry's tree is in `trees`, which only grows), or
    /// it was voided.
    ///
    /// PERF: a read of a tree the transaction has not written builds no map
    /// key and searches no map (rmp #243: 4.8 % of the allocations of an
    /// SNB read pass were the write-set probes of reads).
    pub(crate) fn unwritten(&self, tree: u64) -> bool {
        !self.trees.contains_key(&tree) || self.voided.contains(&tree)
    }

    /// Whether the write set has frozen a run to a spill file.
    pub(crate) fn spilled(&self) -> bool {
        self.map.spilled()
    }

    /// Runs not yet compacted (tests).
    #[cfg(test)]
    pub(crate) fn runs(&self) -> usize {
        self.map.runs()
    }

    /// The paths of the runs' files (tests).
    #[cfg(test)]
    pub(crate) fn file_paths(&self) -> Vec<std::path::PathBuf> {
        self.map.file_paths()
    }

    /// The handle of tree `id`, if it was written.
    pub(crate) fn tree(&self, id: u64) -> Option<Tree> {
        self.trees.get(&id).copied()
    }

    /// The trees with at least one write, by identifier.
    pub(crate) fn written_trees(&self) -> impl Iterator<Item = Tree> + '_ {
        self.counts
            .iter()
            .filter(|&(_, &n)| n > 0)
            .filter_map(|(id, _)| self.tree(*id))
    }

    /// The write of `key` in tree `tree`: `Some(None)` a delete stamp,
    /// `Some(Some(v))` a put, `None` none.
    ///
    /// # Errors
    ///
    /// I/O errors of a run; [`Error::Corruption`] for a malformed entry.
    pub(crate) fn get(&self, tree: u64, key: &[u8]) -> Result<Option<Option<Vec<u8>>>> {
        if self.unwritten(tree) {
            return Ok(None);
        }
        let mut v = Vec::new();
        if !self.map.lookup(&map_key(tree, key), &mut v)? {
            return Ok(None);
        }
        Ok(decode(&v)?.map(|w| w.map(<[u8]>::to_vec)))
    }

    /// Whether `key` of tree `tree` holds a write.
    ///
    /// # Errors
    ///
    /// As [`WriteSet::get`].
    pub(crate) fn contains(&self, tree: u64, key: &[u8]) -> Result<bool> {
        Ok(self.get(tree, key)?.is_some())
    }

    /// Records a put of `value` (`Some`) or a delete stamp (`None`) of
    /// `key` in `tree`, replacing an earlier write of the key; `new` tells
    /// that the key held no write. The budget may make the map spill.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::insert`].
    pub(crate) fn insert<B: Budget>(
        &mut self,
        tree: Tree,
        key: &[u8],
        value: Option<&[u8]>,
        new: bool,
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        let mut v = Vec::with_capacity(1 + value.map_or(0, <[u8]>::len));
        match value {
            Some(x) => {
                v.push(PUT);
                v.extend_from_slice(x);
            }
            None => v.push(DELETE),
        }
        self.map.insert(&map_key(tree.id(), key), &v, b)?;
        self.trees.insert(tree.id(), tree);
        if new {
            *self.counts.entry(tree.id()).or_insert(0) += 1;
        }
        Ok(())
    }

    /// Removes the write of `key` in `tree`, which holds one.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::insert`].
    pub(crate) fn cancel<B: Budget>(
        &mut self,
        tree: Tree,
        key: &[u8],
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        let k = map_key(tree.id(), key);
        if !self.map.spilled() {
            self.map.remove_mem(&k);
        } else {
            self.map.insert(&k, &[NONE], b)?;
        }
        if let Some(n) = self.counts.get_mut(&tree.id()) {
            *n = n.saturating_sub(1);
        }
        Ok(())
    }

    /// Freezes the entries still in memory and returns the bytes of the
    /// budget's grant they no longer use ([`SpillMap::release`]).
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::release`].
    pub(crate) fn release<B: Budget>(&mut self, b: &mut B) -> std::result::Result<u64, B::Error> {
        self.map.release(b)
    }

    /// As [`WriteSet::release`], for a transaction that goes on writing
    /// ([`SpillMap::release_spare`]).
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::release_spare`].
    pub(crate) fn release_spare<B: Budget>(
        &mut self,
        b: &mut B,
    ) -> std::result::Result<u64, B::Error> {
        self.map.release_spare(b)
    }

    /// Discards every write of tree `id`, a tree the transaction created
    /// and drops.
    pub(crate) fn void_tree(&mut self, id: u64) {
        self.voided.insert(id);
        self.counts.remove(&id);
    }

    /// A cursor over the writes of tree `tree` from key `lower`, in key
    /// order.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::cursor`].
    pub(crate) fn cursor(&self, tree: u64, lower: &[u8], pool: &Pool) -> Result<WsCursor<'_>> {
        Ok(WsCursor {
            inner: self.map.cursor(&map_key(tree, lower), pool)?,
            tree: Some(tree),
            voided: &self.voided,
            done: self.voided.contains(&tree),
        })
    }

    /// A cursor over every write, in `(tree, key)` order.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::cursor`].
    pub(crate) fn cursor_all(&self, pool: &Pool) -> Result<WsCursor<'_>> {
        Ok(WsCursor {
            inner: self.map.cursor(&[], pool)?,
            tree: None,
            voided: &self.voided,
            done: false,
        })
    }

    /// The longest value written, its tag byte included.
    pub(crate) fn longest(&self) -> usize {
        self.map.longest()
    }

    /// Bytes a cursor of the write set reserves ([`SpillMap::cursor_bytes`]).
    pub(crate) fn cursor_bytes(&self) -> u64 {
        self.map.cursor_bytes()
    }

    /// [`WriteSet::cursor_all`] whose memory, [`WriteSet::cursor_bytes`],
    /// the caller has reserved.
    ///
    /// # Errors
    ///
    /// The errors of [`SpillMap::cursor_uncharged`].
    pub(crate) fn cursor_all_uncharged(&self) -> Result<WsCursor<'_>> {
        Ok(WsCursor {
            inner: self.map.cursor_uncharged(&[])?,
            tree: None,
            voided: &self.voided,
            done: false,
        })
    }

    /// The first write of tree `tree` at or above `from` (above it, unless
    /// `inclusive`) and below `hi`, as `(key, write)`.
    ///
    /// # Errors
    ///
    /// As [`WriteSet::get`].
    pub(crate) fn seek(
        &self,
        tree: u64,
        from: &[u8],
        inclusive: bool,
        hi: Option<&[u8]>,
    ) -> Result<Option<OwnEntry>> {
        if self.unwritten(tree) {
            return Ok(None);
        }
        let mut at = map_key(tree, from);
        let mut inclusive = inclusive;
        let (mut k, mut v) = (Vec::new(), Vec::new());
        loop {
            if !self.map.seek(&at, inclusive, &mut k, &mut v)? {
                return Ok(None);
            }
            if k.len() < 8 || k[..8] != tree.to_be_bytes() {
                return Ok(None);
            }
            let key = &k[8..];
            if hi.is_some_and(|h| key >= h) {
                return Ok(None);
            }
            match decode(&v)? {
                Some(w) => return Ok(Some((key.to_vec(), w.map(<[u8]>::to_vec)))),
                None => {
                    std::mem::swap(&mut at, &mut k);
                    inclusive = false;
                }
            }
        }
    }

    /// Every write in `(tree, key)` order, borrowed: only while the write
    /// set has not spilled ([`WriteSet::spilled`]), when every entry is in
    /// memory (the small commit path, TS-16).
    pub(crate) fn mem_entries(&self) -> impl Iterator<Item = (Tree, &[u8], Option<&[u8]>)> + '_ {
        debug_assert!(!self.spilled(), "a spilled write set is read by cursors");
        self.map.mem().iter().filter_map(|(k, v)| {
            let id = u64::from_be_bytes(k[..8].try_into().ok()?);
            if self.voided.contains(&id) {
                return None;
            }
            let w = decode(v).ok()??;
            Some((self.tree(id)?, &k[8..], w))
        })
    }
}

/// A cursor of [`WriteSet::cursor`] or [`WriteSet::cursor_all`].
pub(crate) struct WsCursor<'w> {
    inner: MapCursor<'w>,
    tree: Option<u64>,
    voided: &'w HashSet<u64>,
    done: bool,
}

impl WsCursor<'_> {
    /// The next write as `(tree, key, write)`, `write` `None` for a delete
    /// stamp; `None` after the last.
    ///
    /// # Errors
    ///
    /// I/O errors of a run; [`Error::Corruption`] for a malformed entry.
    pub(crate) fn next(&mut self) -> Result<Option<WsEntry<'_>>> {
        if self.done {
            return Ok(None);
        }
        let id = loop {
            let id = match self.inner.next()? {
                None => {
                    self.done = true;
                    return Ok(None);
                }
                Some((k, _)) => u64::from_be_bytes(
                    k.get(..8)
                        .and_then(|b| b.try_into().ok())
                        .ok_or_else(|| Error::Corruption("a malformed write-set key".into()))?,
                ),
            };
            if self.tree.is_some_and(|t| t != id) {
                self.done = true;
                return Ok(None);
            }
            if self.voided.contains(&id) {
                continue;
            }
            if decode(self.inner.current().1)?.is_some() {
                break id;
            }
        };
        let (k, v) = self.inner.current();
        let w = decode(v)?.ok_or_else(|| Error::Corruption("a write-set entry changed".into()))?;
        Ok(Some((id, &k[8..], w)))
    }
}
