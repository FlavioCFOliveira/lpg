//! The storage engine below the API (rmp #122): create and open with
//! chosen checkpoint triggers ([`super::tuning::Tuning`]), commits and
//! WAL-less batches, reads, scans, snapshot reads, checkpoints, recovery
//! figures, integrity figures, backup and restore, the external sort and
//! the bulk build, and the test-only format 0 of the migration. Used by
//! the micro-benchmarks of the B+tree, the buffer pool, the WAL, MVCC
//! visibility and the maintenance operations.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::tuning::Tuning;
use crate::error::Error;
use crate::obs::MetricsSink;
use crate::storage::Storage;
use crate::storage::btree::{self, Write};
use crate::storage::engine as eng;
use crate::tx::commit::Ids;

/// The owner every benchmark database is created with.
pub const OWNER: &str = "bench";

/// The format version this build writes (TS-28).
pub const FORMAT_VERSION: u32 = eng::FORMAT_VERSION;

/// A tree of the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tree(pub(crate) btree::Tree);

impl Tree {
    /// Its identifier.
    #[must_use]
    pub fn id(self) -> u64 {
        self.0.id()
    }
}

/// One write: a put of `value`, or a delete when it is `None`; `stamp` 0
/// writes an unstamped entry, another value stamps it with that commit
/// timestamp (TS-06 Stamps), keeping the replaced entry as a version.
#[derive(Debug, Clone, Copy)]
pub struct Put<'a> {
    /// The tree.
    pub tree: Tree,
    /// The key, at most 1 024 bytes.
    pub key: &'a [u8],
    /// The value, or `None` to delete.
    pub value: Option<&'a [u8]>,
    /// The stamp, or 0.
    pub stamp: u64,
}

fn writes<'a>(puts: &[Put<'a>]) -> Vec<Write<'a>> {
    puts.iter()
        .map(|p| Write {
            tree: p.tree.0,
            key: p.key,
            value: p.value,
            stamp: p.stamp,
        })
        .collect()
}

/// The figures of one checkpoint.
#[derive(Debug, Clone, Copy)]
pub struct Checkpointed {
    /// Pages written.
    pub pages_written: u64,
    /// WAL segments recycled.
    pub recycled: u64,
    /// WAL segments removed.
    pub removed: u64,
    /// Wall time.
    pub duration: Duration,
}

/// What recovery did at open.
#[derive(Debug, Clone, Copy)]
pub struct Recovered {
    /// Valid groups from the redo point to the WAL end.
    pub groups: u64,
    /// Page records redone.
    pub pages: u64,
    /// WAL bytes from the redo point to the WAL end.
    pub bytes: u64,
}

/// The integrity check's figures of one tree.
#[derive(Debug, Clone, Copy)]
pub struct TreeShape {
    /// Tree identifier.
    pub id: u64,
    /// Levels, leaves included.
    pub height: u32,
    /// Leaf pages.
    pub leaves: u64,
    /// Inner pages.
    pub inner: u64,
    /// Entries.
    pub entries: u64,
    /// Bytes used in leaves.
    pub leaf_bytes: u64,
}

/// The integrity check's result.
#[derive(Debug, Clone)]
pub struct Integrity {
    /// Every problem found; empty when the database is intact.
    pub problems: Vec<String>,
    /// Pages below the page count.
    pub page_count: u64,
    /// Each tree, the directory first.
    pub trees: Vec<TreeShape>,
}

/// What a backup did.
#[derive(Debug, Clone, Copy)]
pub struct Backed {
    /// Bytes of the files the manifest lists.
    pub copied: u64,
    /// WAL bytes copied.
    pub wal_bytes: u64,
}

/// What a migration did.
#[derive(Debug, Clone, Copy)]
pub struct Migrated {
    /// Pages converted.
    pub pages: u64,
    /// Bytes step 3 required.
    pub required: u64,
    /// Bytes `available_space` reported.
    pub available: u64,
}

/// An open engine.
pub struct Engine(eng::Engine);

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    /// Creates a database at `dir` with memory cap `cap` and `tuning`.
    ///
    /// # Errors
    ///
    /// The errors of the engine's create (TS-27).
    pub fn create(
        dir: &Path,
        storage: Arc<dyn Storage>,
        cap: u64,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
    ) -> Result<Engine, Error> {
        Ok(Engine(eng::Engine::create_tuned(
            dir,
            storage,
            cap,
            OWNER,
            sink,
            tuning.into(),
        )?))
    }

    /// Opens the database at `dir` with `tuning`, recovering it if needed.
    ///
    /// # Errors
    ///
    /// The errors of the engine's open (TS-13).
    pub fn open(
        dir: &Path,
        storage: Arc<dyn Storage>,
        cap: u64,
        sink: Arc<dyn MetricsSink>,
        tuning: Tuning,
    ) -> Result<Engine, Error> {
        Ok(Engine(eng::Engine::open_tuned(
            dir,
            storage,
            cap,
            sink,
            tuning.into(),
        )?))
    }

    /// Closes the database cleanly (a final checkpoint). Dropping it
    /// without `close` leaves it as a crash leaves it.
    ///
    /// # Errors
    ///
    /// The errors of the close.
    pub fn close(self) -> Result<(), Error> {
        Ok(self.0.close()?)
    }

    pub(crate) fn inner(&self) -> &eng::Engine {
        &self.0
    }

    /// Commits the creation of `n` empty trees through the WAL.
    ///
    /// # Errors
    ///
    /// The commit's errors.
    pub fn create_trees(&self, n: usize) -> Result<Vec<Tree>, Error> {
        Ok(self
            .0
            .commit_with(&[], n, Ids::default())?
            .trees
            .into_iter()
            .map(Tree)
            .collect())
    }

    /// Commits `puts` as one storage commit through the WAL (TS-16).
    ///
    /// # Errors
    ///
    /// The commit's errors.
    pub fn commit(&self, puts: &[Put<'_>]) -> Result<(), Error> {
        self.0.commit(&writes(puts), Ids::default())?;
        Ok(())
    }

    /// Creates an empty tree without the WAL.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn create_tree_unlogged(&self) -> Result<Tree, Error> {
        Ok(Tree(self.0.store().create_tree()?))
    }

    /// Applies `puts` as one batch without the WAL: the B+tree alone, as
    /// the laboratory's B+tree workloads did.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn apply_unlogged(&self, puts: &[Put<'_>]) -> Result<(), Error> {
        self.0.store().apply(&writes(puts))?;
        Ok(())
    }

    /// The tree `id`, if it exists.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn tree(&self, id: u64) -> Result<Option<Tree>, Error> {
        Ok(self.0.store().tree(id)?.map(Tree))
    }

    /// Reads the value of `key` into `out`; whether it exists.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn get(&self, tree: Tree, key: &[u8], out: &mut Vec<u8>) -> Result<bool, Error> {
        Ok(self.0.store().get(tree.0, key, out)?)
    }

    /// Reads the value of `key` visible to snapshot `s` into `out` (TS-14,
    /// TS-06 Version entries); whether one is.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn get_visible(
        &self,
        tree: Tree,
        key: &[u8],
        s: u64,
        out: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        Ok(self.0.store().get_visible(tree.0, key, s, out)?.is_some())
    }

    /// Passes each current entry whose key starts with `prefix` to `f`, in
    /// key order, until `f` returns `false`.
    ///
    /// # Errors
    ///
    /// The store's errors.
    pub fn scan_prefix(
        &self,
        tree: Tree,
        prefix: &[u8],
        f: impl FnMut(&[u8], &[u8]) -> bool,
    ) -> Result<(), Error> {
        Ok(self.0.store().scan_prefix(tree.0, prefix, f)?)
    }

    /// Writes every dirty page of the pool; the pages written.
    ///
    /// # Errors
    ///
    /// The pool's errors.
    pub fn write_dirty(&self) -> Result<u64, Error> {
        Ok(self.0.pool().write_dirty()?)
    }

    /// `sync_data` of the data file.
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn sync_data(&self) -> Result<(), Error> {
        Ok(self.0.data().sync()?)
    }

    /// Runs a checkpoint (TS-11).
    ///
    /// # Errors
    ///
    /// The checkpoint's errors.
    pub fn checkpoint(&self) -> Result<Checkpointed, Error> {
        let st = self.0.checkpoint()?;
        Ok(Checkpointed {
            pages_written: st.pages_written,
            recycled: st.recycled,
            removed: st.removed,
            duration: st.duration,
        })
    }

    /// What recovery did when this engine was opened.
    #[must_use]
    pub fn recovered(&self) -> Recovered {
        let r = self.0.recovered();
        Recovered {
            groups: r.groups,
            pages: r.pages,
            bytes: r.bytes,
        }
    }

    /// The redo point of the authoritative `CONTROL` slot.
    ///
    /// # Errors
    ///
    /// A poisoned `CONTROL` latch.
    pub fn redo_point(&self) -> Result<u64, Error> {
        let c = self
            .0
            .control()
            .lock()
            .map_err(|_| crate::api::internal("the CONTROL latch is poisoned"))?;
        Ok(c.current().redo_point)
    }

    /// The durable WAL position.
    #[must_use]
    pub fn durable_lsn(&self) -> u64 {
        self.0.wal().durable_lsn()
    }

    /// WAL segments in use.
    #[must_use]
    pub fn wal_segments(&self) -> usize {
        self.0.wal().segment_lsns().len()
    }

    /// Pages of the data file in use (its page count).
    #[must_use]
    pub fn page_count(&self) -> u64 {
        self.0.data().page_count()
    }

    /// Pages of the data file reserved on the device.
    #[must_use]
    pub fn reserved_pages(&self) -> u64 {
        self.0.data().reserved_pages()
    }

    /// Reserved pages above the page count.
    #[must_use]
    pub fn unused_pages(&self) -> u64 {
        self.0.data().unused_pages()
    }

    /// Makes at least `pages` unused pages reserved, growing the file by
    /// extents (TS-05).
    ///
    /// # Errors
    ///
    /// I/O errors, ENOSPC.
    pub fn ensure_unused(&self, pages: u64) -> Result<(), Error> {
        Ok(self.0.data().ensure(pages)?)
    }

    /// Bytes the memory accountant holds now, and its peak.
    #[must_use]
    pub fn accounted(&self) -> (u64, u64) {
        let a = self.0.accountant();
        (a.used(), a.peak())
    }

    /// Runs the integrity check of the store.
    ///
    /// # Errors
    ///
    /// The check's errors (not its findings, which are in the result).
    pub fn check(&self) -> Result<Integrity, Error> {
        let r = self.0.store().check()?;
        Ok(Integrity {
            problems: r.problems,
            page_count: r.page_count,
            trees: r
                .trees
                .iter()
                .map(|t| TreeShape {
                    id: t.id,
                    height: t.height,
                    leaves: t.leaves,
                    inner: t.inner,
                    entries: t.entries,
                    leaf_bytes: t.leaf_bytes,
                })
                .collect(),
        })
    }

    /// Takes an online backup into the empty directory `target` (TS-26).
    ///
    /// # Errors
    ///
    /// The backup's errors.
    pub fn backup(&self, target: &Path) -> Result<Backed, Error> {
        let st = self.0.backup(target)?;
        Ok(Backed {
            copied: st.manifest.files.iter().map(|f| f.len).sum(),
            wal_bytes: st.wal_bytes,
        })
    }

    /// Starts an external sort of this database with a budget of `memory`
    /// bytes (TS-08); its runs go to the database's `tmp/`.
    ///
    /// # Errors
    ///
    /// A budget below 64 KiB or above the cap.
    pub fn sorter(&self, memory: u64) -> Result<super::sort::Sorter, Error> {
        Ok(super::sort::Sorter(self.0.sorter(memory)?))
    }

    /// Bulk-builds a new tree from the sorted entries of `sorted` (TS-26
    /// fast load, steps 1 and 2, then its install).
    ///
    /// # Errors
    ///
    /// Keys out of order, ENOSPC, I/O errors.
    pub fn bulk_build(&self, sorted: &mut super::sort::Sorted) -> Result<Tree, Error> {
        Ok(Tree(self.0.bulk_build(&mut sorted.0)?))
    }

    /// Bulk-builds a new tree from `n` entries with keys `0..n` as 8-byte
    /// big-endian integers and `value` as every value, as the laboratory's
    /// backup and migration workloads built their databases.
    ///
    /// # Errors
    ///
    /// As [`Engine::bulk_build`].
    pub fn bulk_build_counting(&self, n: u64, value: &[u8]) -> Result<Tree, Error> {
        let mut src = Counting {
            n,
            i: 0,
            k: [0; 8],
            v: value.to_vec(),
        };
        Ok(Tree(self.0.bulk_build(&mut src)?))
    }
}

/// `n` entries with 8-byte keys `0..n` and one value, in order.
struct Counting {
    n: u64,
    i: u64,
    k: [u8; 8],
    v: Vec<u8>,
}

impl btree::bulk::SortedEntries for Counting {
    fn next_entry(&mut self) -> crate::storage::error::Result<Option<(&[u8], &[u8])>> {
        if self.i == self.n {
            return Ok(None);
        }
        self.k = self.i.to_be_bytes();
        self.i += 1;
        Ok(Some((&self.k, &self.v)))
    }
}

/// Restores the backup artefact `artefact` into the empty directory
/// `target` and opens it (TS-26).
///
/// # Errors
///
/// The restore's errors.
pub fn restore(
    artefact: &Path,
    target: &Path,
    storage: Arc<dyn Storage>,
    cap: u64,
    sink: Arc<dyn MetricsSink>,
) -> Result<Engine, Error> {
    Ok(Engine(crate::ops::restore::restore(
        artefact, target, storage, cap, sink,
    )?))
}

/// Rewrites the cleanly closed database at `dir` in the test-only format
/// 0 (TS-28, rmp #19), the format before the current one.
///
/// # Errors
///
/// A page that fails its checksum; I/O errors.
pub fn downgrade_to_format_0(dir: &Path, storage: &dyn Storage) -> Result<(), Error> {
    Ok(crate::ops::migrate::format0::downgrade(dir, storage)?)
}

/// The format version the closed database at `dir` records.
///
/// # Errors
///
/// An invalid `CONTROL`; I/O errors.
pub fn format_version(dir: &Path, storage: &dyn Storage) -> Result<u32, Error> {
    Ok(crate::ops::migrate::format0::format_version(dir, storage)?)
}

/// Migrates the closed format-0 database at `dir` to the current format
/// (TS-28 steps 1 to 6); `None` if it already is in the current format.
///
/// # Errors
///
/// The migration's errors.
pub fn migrate_from_format_0(dir: &Path, storage: &dyn Storage) -> Result<Option<Migrated>, Error> {
    Ok(crate::ops::migrate::migrate_with(
        dir,
        storage,
        &crate::ops::migrate::format0::TEST_FORMATS,
    )?
    .map(|m| Migrated {
        pages: m.pages,
        required: m.required,
        available: m.available,
    }))
}
