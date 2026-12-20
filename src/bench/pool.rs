//! The buffer pool (TS-08; rmp #122): fetches that hit, miss and evict,
//! the cleaner's round, reservations against the floor, and the database
//! of tagged pages the laboratory's pool workloads read.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::engine::Engine;
use crate::error::Error;
use crate::obs::MetricsSink;
use crate::storage::datafile::Datafile;
use crate::storage::engine::data_name;
use crate::storage::error::Health;
use crate::storage::memory::{MemoryAccountant, Reservation};
use crate::storage::page::{self, HEADER_LEN, PAGE_BYTES, PAGE_SIZE, PageType};
use crate::storage::pool::{DEFAULT_FLOOR_PERMILLE, Pool, Sizing};
use crate::storage::{Storage, pool};

/// Bytes of a page buffer.
pub const PAGE: u64 = PAGE_BYTES;

/// The default pool floor, in thousandths of the cap.
pub const DEFAULT_FLOOR: u64 = DEFAULT_FLOOR_PERMILLE;

/// A memory cap whose pool holds `pages` page buffers with the default
/// floor: the page bytes plus the pool's fixed overhead for that cap.
///
/// # Errors
///
/// A cap the pool cannot be sized for.
pub fn cap_for(pages: u64) -> Result<u64, Error> {
    let mut cap = pages * PAGE_BYTES;
    for _ in 0..4 {
        let overhead = Sizing::new(cap, DEFAULT_FLOOR_PERMILLE)?.overhead_bytes();
        cap = pages * PAGE_BYTES + overhead;
    }
    Ok(cap)
}

/// Writes pages `1..pages` of `engine`'s data file as leaf pages whose
/// first body word is their page number (little-endian), then syncs: the
/// laboratory's 1 GiB pool database. Each fetch can check that word.
///
/// # Errors
///
/// I/O errors, ENOSPC.
pub fn fill_tagged(engine: &Engine, pages: u64) -> Result<(), Error> {
    let data = engine.inner().data();
    data.ensure(pages)?;
    let mut buf = vec![0u8; PAGE_SIZE];
    for _ in 1..pages {
        let p = data.allocate()?;
        page::init(&mut buf, PageType::Leaf, p);
        buf[HEADER_LEN..HEADER_LEN + 8].copy_from_slice(&p.to_le_bytes());
        page::seal(&mut buf, p);
        data.write_page(p, &buf)?;
    }
    data.sync()?;
    Ok(())
}

/// One fetch of page `p`: pin, shared latch, read of the first body word,
/// unpin; returns that word (the page number on a tagged page).
fn touch(pool: &Pool, p: u64) -> Result<u64, Error> {
    let pinned = pool.fetch(p)?;
    let g = pinned.read()?;
    let mut w = [0u8; 8];
    w.copy_from_slice(&g[HEADER_LEN..HEADER_LEN + 8]);
    Ok(u64::from_le_bytes(w))
}

/// The pool of an open engine.
#[derive(Clone, Copy)]
pub struct PoolRef<'e>(&'e Pool);

impl std::fmt::Debug for PoolRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoolRef").finish_non_exhaustive()
    }
}

impl Engine {
    /// The engine's buffer pool.
    #[must_use]
    pub fn pool(&self) -> PoolRef<'_> {
        PoolRef(self.inner().pool())
    }
}

impl PoolRef<'_> {
    /// One fetch of page `p` (pin, shared latch, read of the first body
    /// word, unpin); returns that word.
    ///
    /// # Errors
    ///
    /// The pool's errors.
    pub fn touch(&self, p: u64) -> Result<u64, Error> {
        touch(self.0, p)
    }

    /// Sends the pool's counters to the metrics sink.
    pub fn publish_metrics(&self) {
        self.0.publish_metrics();
    }

    /// Frames holding a page buffer.
    #[must_use]
    pub fn buffer_frames(&self) -> u64 {
        self.0.buffer_frames()
    }

    /// Frames on the cleaner's free list.
    #[must_use]
    pub fn free_frames(&self) -> usize {
        self.0.free_frames()
    }

    /// One round of the cleaner (TS-08 Cleaner); the frames it put on the
    /// free list.
    ///
    /// # Errors
    ///
    /// The pool's errors.
    pub fn clean(&self) -> Result<usize, Error> {
        Ok(self.0.clean()?)
    }

    /// Reserves `bytes` of the memory cap, as another user of the cap does.
    ///
    /// # Errors
    ///
    /// 51N72 when the cap cannot grant them.
    pub fn reserve(&self, bytes: u64) -> Result<Held, Error> {
        Ok(Held(self.0.reserve(bytes)?))
    }
}

/// A reservation of the memory cap, released when dropped.
pub struct Held(Reservation);

impl std::fmt::Debug for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held")
            .field("bytes", &self.0.bytes())
            .finish()
    }
}

impl Held {
    /// Bytes held.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.0.bytes()
    }
}

/// A pool over the data file of the closed database at `dir`, outside an
/// engine, with floor `permille` thousandths of `cap`: the laboratory's
/// floor workload, which varies the floor.
pub struct FloorPool(Pool);

impl std::fmt::Debug for FloorPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FloorPool").finish_non_exhaustive()
    }
}

impl FloorPool {
    /// Opens the pool.
    ///
    /// # Errors
    ///
    /// I/O errors; a cap too small for the pool.
    pub fn open(
        dir: &Path,
        storage: &dyn Storage,
        cap: u64,
        permille: u64,
        sink: Arc<dyn MetricsSink>,
    ) -> Result<FloorPool, Error> {
        let health = Arc::new(Health::default());
        let file = storage
            .open(&dir.join(data_name(1)))
            .map_err(crate::storage::error::Error::from)?;
        let (data, _) = Datafile::open(file, health.clone(), sink.clone())?;
        Ok(FloorPool(pool::Pool::new(
            Arc::new(data),
            MemoryAccountant::new(cap),
            health,
            Arc::new(AtomicU64::new(0)),
            sink,
            permille,
        )?))
    }

    /// The pool, as an engine's.
    #[must_use]
    pub fn pool(&self) -> PoolRef<'_> {
        PoolRef(&self.0)
    }
}
