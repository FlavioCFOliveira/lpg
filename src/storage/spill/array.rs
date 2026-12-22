//! Block arrays and the CSR builder (TS-25 Projection; design Q5 §5.1 and
//! §5.4 of M-S8Q; rmp #93, #94).
//!
//! - **[`BlockArray`].** A fixed-width array (`u32`, `u64` or `f64`,
//!   little-endian) in one spill file: the blocks of a [`SpillFile`],
//!   [`BLOCK`] bytes each, [`PAYLOAD`] bytes of elements then the length
//!   and CRC-32C of the block. Both widths divide [`PAYLOAD`] (511 eight-byte
//!   or 1 022 four-byte elements per block), so element `i` lies whole in
//!   block `i / per_block`. It is written once, in order, through a
//!   writer whose buffer is one block ([`ArrayWriter`]), and then only read:
//!   by positioned reads of whole blocks into a buffer of the caller, each
//!   block checked against its CRC-32C before an element is used, with no
//!   cache shared between readers, as PostgreSQL's temporary files keep a
//!   private block buffer per open file and are not read through shared
//!   buffers (R-PG @ `71e406c` `src/backend/storage/file/buffile.c:104`).
//!   Readers on several threads share one array: [`StorageFile::read_at`]
//!   takes `&self`. Every block read is counted ([`BlockArray::reads`]).
//! - **Verified blocks** (rmp #218). An array whose cache is on
//!   ([`BlockArray::cache`]) keeps the blocks it read and checked, so a
//!   block is read and checked once while it stays cached: a direct-mapped
//!   table of one slot per block, at most [`MAX_SLOTS`], block `b` in slot
//!   `b mod slots`, each slot under its own lock, shared by every reader.
//!   An array of at most [`MAX_SLOTS`] blocks has a slot per block, never
//!   replaced: each block is decoded once into its elements and read
//!   without a lock (rmp #240). Blocks past the budget are read through
//!   [`OVERFLOW_SLOTS`] slots of the array, reserved from the cap alone,
//!   so that a block read in order is read once (rmp #240).
//!   A block that finds its slot held by another replaces it in place. A
//!   slot's buffer is reserved from the cap when the slot is first filled,
//!   within the budget the arrays of one projection share
//!   ([`CacheBudget`]); past the budget, or when the cap refuses, the block
//!   is read as before, into a buffer of the reader. One slot per reader
//!   thread was measured first: it serves accesses in order (PageRank's row
//!   offsets and targets) but not the random accesses of BFS's output rows
//!   (rmp #218 FINDING). This is RocksDB's block cache, sharded by key and
//!   held within a capacity (R-ROCKSDB @ `ba631ad`
//!   `include/rocksdb/cache.h:140-149`; Apache-2.0, studied), with one
//!   entry per shard and no eviction order.
//! - **[`CsrBuilder`].** A compressed sparse row array (`row` offsets,
//!   `col` targets and an optional 64-bit payload, petgraph 0.8.3's `Csr`
//!   layout) built from `(u, v, tie, payload)` entries in any order by one
//!   external sort keyed `u ‖ v ‖ tie` ([`super::super::sort::Sorter`]):
//!   entries come out by source, then target, then `tie`, which the caller
//!   chooses (a sequence number to keep its push order, or a forward
//!   position). Entries of equal `(u, v)` are kept, deduplicated (the
//!   first by `tie`) or merged by summing their payloads, read as `f64`
//!   bits, in `tie` order.

use std::marker::PhantomData;
// `std` directly, not `crate::sync`: no model checker runs the readers of
// a projection, which are the statement's thread and tasks of the worker
// pool (`crate::workers`).
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::super::sort::Sorter;
use super::{BLOCK, BLOCK_HEAD, Budget, PAYLOAD, SpillDir, SpillFile, SpillWriter, damaged};
use crate::storage::engine::Core;
use crate::storage::error::{Error, Result};
use crate::storage::memory::Reservation;
use crate::sync::{Arc, Weak};

/// A fixed-width element of a [`BlockArray`].
pub(crate) trait Elem: Copy + Default + Send + Sync + 'static {
    /// Bytes of one element.
    const WIDTH: usize;
    /// Writes the element, little-endian, to `out[..WIDTH]`.
    fn put(self, out: &mut [u8]);
    /// Reads an element from `b[..WIDTH]`.
    fn take(b: &[u8]) -> Self;
}

impl Elem for u32 {
    const WIDTH: usize = 4;
    fn put(self, out: &mut [u8]) {
        out[..4].copy_from_slice(&self.to_le_bytes());
    }
    fn take(b: &[u8]) -> u32 {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
}

impl Elem for u64 {
    const WIDTH: usize = 8;
    fn put(self, out: &mut [u8]) {
        out[..8].copy_from_slice(&self.to_le_bytes());
    }
    fn take(b: &[u8]) -> u64 {
        let mut x = [0u8; 8];
        x.copy_from_slice(&b[..8]);
        u64::from_le_bytes(x)
    }
}

impl Elem for f64 {
    const WIDTH: usize = 8;
    fn put(self, out: &mut [u8]) {
        out[..8].copy_from_slice(&self.to_bits().to_le_bytes());
    }
    fn take(b: &[u8]) -> f64 {
        f64::from_bits(u64::take(b))
    }
}

/// Slots of an array's cache of verified blocks, at most (module
/// documentation): 64 MiB of an array's blocks, a table of about 1 MiB.
pub(crate) const MAX_SLOTS: u64 = 16384;

/// Memory taken from the free part of the memory cap (rmp #240 round 2):
/// a reservation of the accountant that does not evict, granted only
/// while the cap keeps a share free and within the transaction's memory
/// limit less its headroom ([`crate::algo::mem::FreeShare`]). The
/// storage layer only holds it ([`Taken`]).
pub(crate) trait FreeMem: Send + Sync + std::fmt::Debug {
    /// Reserves `bytes`; `None`, reserving nothing, when refused.
    fn take(&self, bytes: u64) -> Option<Reservation>;
    /// Ends the accounting of `bytes` taken earlier, whose reservation is
    /// being released.
    fn give(&self, bytes: u64);
}

/// Bytes taken from a [`FreeMem`]; released, and given back, when
/// dropped.
#[derive(Debug)]
pub(crate) struct Taken {
    res: Reservation,
    from: std::sync::Arc<dyn FreeMem>,
}

impl Taken {
    /// `bytes` from `from`, or `None`.
    pub(crate) fn take(from: &std::sync::Arc<dyn FreeMem>, bytes: u64) -> Option<Taken> {
        Some(Taken {
            res: from.take(bytes)?,
            from: from.clone(),
        })
    }

    /// Holds `other`'s bytes too (both from the same source).
    pub(crate) fn absorb(&mut self, mut other: Taken) {
        let n = other.res.bytes();
        self.res.absorb(other.res.split(n));
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.from.give(self.res.bytes());
    }
}

/// The bytes the caches of one projection's arrays may hold, shared by
/// them (module documentation), and past them, blocks cached in memory
/// taken from the free part of the cap ([`FreeMem`]; rmp #240 round 2).
#[derive(Debug)]
pub(crate) struct CacheBudget {
    left: AtomicU64,
    extra: Option<std::sync::Arc<dyn FreeMem>>,
}

impl CacheBudget {
    /// A budget of `bytes`.
    pub(crate) fn new(bytes: u64) -> crate::sync::Arc<CacheBudget> {
        CacheBudget::with_extra(bytes, None)
    }

    /// A budget of `bytes`, and past it what `extra` grants.
    pub(crate) fn with_extra(
        bytes: u64,
        extra: Option<std::sync::Arc<dyn FreeMem>>,
    ) -> crate::sync::Arc<CacheBudget> {
        crate::sync::Arc::new(CacheBudget {
            left: AtomicU64::new(bytes),
            extra,
        })
    }

    /// The reservation of a new slot's buffer: within the budget from the
    /// cap (the pool evicting first), else from the free part of the cap.
    fn slot(&self, core: &Weak<Core>) -> Option<SlotRes> {
        let core = core.upgrade()?;
        if self.take(BLOCK as u64) {
            match core.pool.reserve(BLOCK as u64) {
                Ok(r) => return Some(SlotRes::Counted(r)),
                Err(_) => self.give(BLOCK as u64),
            }
            return None;
        }
        let x = self.extra.as_ref()?;
        Taken::take(x, BLOCK as u64).map(SlotRes::Free)
    }

    /// Takes `n` bytes; `false`, taking nothing, if fewer are left.
    fn take(&self, n: u64) -> bool {
        // Relaxed: the counter guards no other memory.
        let mut l = self.left.load(Ordering::Relaxed);
        loop {
            let Some(rest) = l.checked_sub(n) else {
                return false;
            };
            match self
                .left
                .compare_exchange_weak(l, rest, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(now) => l = now,
            }
        }
    }

    /// Gives back `n` bytes.
    fn give(&self, n: u64) {
        self.left.fetch_add(n, Ordering::Relaxed);
    }
}

/// Slots of the overflow cache of an array (module documentation): 64
/// KiB at most per array, reserved from the cap outside the budget.
pub(crate) const OVERFLOW_SLOTS: u64 = 16;

/// What pays for a slot's buffer.
#[derive(Debug)]
enum SlotRes {
    /// Within the budget's count (or an overflow slot, outside any).
    Counted(#[allow(dead_code, reason = "held for its drop")] Reservation),
    /// Taken from the free part of the cap past the budget.
    Free(#[allow(dead_code, reason = "held for its drop")] Taken),
}

impl SlotRes {
    fn counted(&self) -> bool {
        matches!(self, SlotRes::Counted(_))
    }
}

/// One slot: the block it holds (`u64::MAX` for none), the bytes of its
/// payload, its buffer and the reservation that pays for it.
struct Slot {
    block: u64,
    len: usize,
    buf: Box<[u8]>,
    res: SlotRes,
}

/// The cache of verified blocks of an array.
struct Cache {
    /// Weak: rows held past `close` must not keep the database's files
    /// open; a cache then takes no more memory.
    core: Weak<Core>,
    /// The shared budget the slots' buffers are taken from; `None` for an
    /// overflow cache, whose buffers only the cap bounds.
    budget: Option<crate::sync::Arc<CacheBudget>>,
    slots: Box<[Mutex<Option<Slot>>]>,
}

impl Drop for Cache {
    fn drop(&mut self) {
        let held = self
            .slots
            .iter_mut()
            .map(|s| {
                s.get_mut()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|s| s.res.counted())
            })
            .filter(|held| *held)
            .count() as u64;
        // Buffers allocated by other threads (`handed_off`).
        crate::storage::memory::handed_off(|| drop(std::mem::take(&mut self.slots)));
        if let Some(b) = &self.budget {
            b.give(held * BLOCK as u64);
        }
    }
}

/// A decoded block of a [`Full`] cache and the reservation that pays for it.
type Decoded<T> = (Box<[T]>, SlotRes);

/// The cache of an array with a slot per block (module documentation):
/// each block decoded once into its elements, never replaced, so a read
/// takes no lock.
struct Full<T> {
    /// Weak: rows held past `close` must not keep the database's files
    /// open; a cache then takes no more memory.
    core: Weak<Core>,
    budget: Arc<CacheBudget>,
    blocks: Box<[OnceLock<Decoded<T>>]>,
}

impl<T> Drop for Full<T> {
    fn drop(&mut self) {
        let held = self
            .blocks
            .iter()
            .filter(|b| b.get().is_some_and(|(_, r)| r.counted()))
            .count() as u64;
        // Blocks decoded by other threads (module documentation of
        // `storage::memory::handed_off`).
        crate::storage::memory::handed_off(|| drop(std::mem::take(&mut self.blocks)));
        self.budget.give(held * BLOCK as u64);
    }
}

/// A block array (module documentation).
pub(crate) struct BlockArray<T> {
    /// `None` for an array with no element.
    file: Option<SpillFile>,
    len: u64,
    reads: AtomicU64,
    /// The verified blocks of its readers, once [`BlockArray::cache`] is
    /// called, for an array of more than [`MAX_SLOTS`] blocks.
    cache: Option<Cache>,
    /// The same, with a slot per block, for any other array.
    full: Option<Full<T>>,
    /// The blocks read past the budget ([`OVERFLOW_SLOTS`]).
    overflow: Option<Cache>,
    /// The elements, held in memory instead of a file (rmp #240 round 2,
    /// A8; [`ArrayWriter::resident`]).
    resident: Option<Resident<T>>,
    _t: PhantomData<T>,
}

/// The elements of a resident array, one decoded block each, and the
/// memory taken for them.
struct Resident<T> {
    blocks: Box<[Box<[T]>]>,
    _mem: Taken,
}

impl<T> std::fmt::Debug for BlockArray<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlockArray")
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl<T: Elem> BlockArray<T> {
    /// Elements per block.
    pub(crate) const PER_BLOCK: u64 = (PAYLOAD / T::WIDTH) as u64;

    /// The number of elements.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Whether the array has no element.
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Blocks read so far.
    pub(crate) fn reads(&self) -> u64 {
        // Relaxed: a statistic, read after the readers are joined.
        self.reads.load(Ordering::Relaxed)
    }

    /// Whether the array is held in memory ([`ArrayWriter::resident`]).
    pub(crate) fn is_resident(&self) -> bool {
        self.resident.is_some()
    }

    /// The path of the array's file, if it has one.
    pub(crate) fn path(&self) -> Option<&std::path::Path> {
        self.file.as_ref().map(SpillFile::path)
    }

    /// The number of blocks.
    pub(crate) fn blocks(&self) -> u64 {
        self.len.div_ceil(Self::PER_BLOCK)
    }

    /// Keeps the blocks its readers verify, their buffers reserved from
    /// `core`'s cap within `budget` (module documentation).
    pub(crate) fn cache(&mut self, core: Arc<Core>, budget: Arc<CacheBudget>) {
        let blocks = self.blocks();
        if blocks == 0 || self.resident.is_some() {
            return;
        }
        // PERF: blocks read past the budget go through a few slots of
        // their own, so that the refills of an iterator, 32 entries each,
        // read such a block once instead of 16 to 32 times (rmp #240).
        let over = blocks.min(OVERFLOW_SLOTS);
        self.overflow = Some(Cache {
            core: Arc::downgrade(&core),
            budget: None,
            slots: (0..over).map(|_| Mutex::new(None)).collect(),
        });
        if blocks <= MAX_SLOTS {
            // PERF: a slot per block is never replaced: decoded once, read
            // without a lock (rmp #240: the slot lock was 68.5 % of
            // maximal cliques' kernel on the SNB KNOWS subgraph).
            self.full = Some(Full {
                core: Arc::downgrade(&core),
                budget,
                blocks: (0..blocks).map(|_| OnceLock::new()).collect(),
            });
            return;
        }
        self.cache = Some(Cache {
            core: Arc::downgrade(&core),
            budget: Some(budget),
            slots: (0..blocks.min(MAX_SLOTS))
                .map(|_| Mutex::new(None))
                .collect(),
        });
    }

    /// Calls `f` with the checked payload of block `b`: from its slot when
    /// the slot holds it, else read into the slot, or into a buffer on the
    /// stack when the array has no cache, or the budget or the cap refuses
    /// a new slot's buffer.
    fn with_block<R>(&self, b: u64, f: impl FnOnce(&[u8]) -> R) -> Result<R> {
        let mut f = Some(f);
        for c in [&self.cache, &self.overflow].into_iter().flatten() {
            if let Some(r) = self.in_cache(c, b, &mut f)? {
                return Ok(r);
            }
        }
        let mut buf = [0u8; BLOCK];
        let p = self.block(b, &mut buf)?;
        Ok(f.take().expect("not called yet")(p))
    }

    /// Calls `f` with the checked payload of block `b` from its slot of
    /// `c`, read into the slot unless it holds it; `None`, not calling
    /// `f`, when the slot has no buffer and the budget or the cap refuses
    /// one.
    fn in_cache<R>(
        &self,
        c: &Cache,
        b: u64,
        f: &mut Option<impl FnOnce(&[u8]) -> R>,
    ) -> Result<Option<R>> {
        let mut g = c.slots[(b % c.slots.len() as u64) as usize]
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            let res = match &c.budget {
                Some(budget) => budget.slot(&c.core),
                None => c
                    .core
                    .upgrade()
                    .and_then(|core| core.pool.reserve(BLOCK as u64).ok())
                    .map(SlotRes::Counted),
            };
            if let Some(res) = res {
                // A buffer the cache's last owner frees, on another
                // thread perhaps (`handed_off`); `res` pays for it.
                let buf =
                    crate::storage::memory::handed_off(|| vec![0u8; BLOCK].into_boxed_slice());
                *g = Some(Slot {
                    block: u64::MAX,
                    len: 0,
                    buf,
                    res,
                });
            }
        }
        let Some(s) = g.as_mut() else {
            return Ok(None);
        };
        if s.block != b {
            // PERF: a block is read and checked once while it stays in its
            // slot (rmp #218).
            s.block = u64::MAX;
            s.len = self.block(b, &mut s.buf)?.len();
            s.block = b;
        }
        let f = f.take().expect("not called yet");
        Ok(Some(f(&s.buf[BLOCK_HEAD..BLOCK_HEAD + s.len])))
    }

    /// Reads block `b` into `buf`, [`BLOCK`] bytes, and returns its payload
    /// bytes, checked.
    fn block<'b>(&self, b: u64, buf: &'b mut [u8]) -> Result<&'b [u8]> {
        let file = self
            .file
            .as_ref()
            .ok_or(Error::InvalidArgument("a read of an empty block array"))?;
        let at = b * BLOCK as u64;
        if at >= file.len() {
            return Err(Error::InvalidArgument("a block array read past its end"));
        }
        let phys = usize::try_from((file.len() - at).min(BLOCK as u64))
            .map_err(|_| Error::InvalidArgument("a block array read"))?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        let got = file.read_at(&mut buf[..phys], at)?;
        if got < phys || phys <= BLOCK_HEAD {
            return Err(damaged("a spill file is shorter than written"));
        }
        let len = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let crc = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let payload = &buf[BLOCK_HEAD..phys];
        if len != payload.len() || crc32c::crc32c(payload) != crc {
            return Err(damaged("a spill file block fails its length or CRC-32C"));
        }
        Ok(payload)
    }

    /// The decoded elements of block `b` from the full cache, filled from
    /// a checked read the first time while the budget and the cap allow;
    /// `None` without a full cache or when they refuse.
    fn full_block(&self, b: u64) -> Result<Option<&[T]>> {
        if let Some(r) = &self.resident {
            return Ok(r.blocks.get(b as usize).map(|xs| &xs[..]));
        }
        let Some(f) = &self.full else {
            return Ok(None);
        };
        let slot = &f.blocks[b as usize];
        if let Some((xs, _)) = slot.get() {
            return Ok(Some(xs));
        }
        let Some(res) = f.budget.slot(&f.core) else {
            return Ok(None);
        };
        let counted = res.counted();
        let mut buf = [0u8; BLOCK];
        let xs: Box<[T]> = match self.block(b, &mut buf) {
            // Freed by the cache's last owner (`handed_off`); `res` pays
            // for it.
            Ok(p) => crate::storage::memory::handed_off(|| {
                p.chunks_exact(T::WIDTH).map(T::take).collect()
            }),
            Err(e) => {
                if counted {
                    f.budget.give(BLOCK as u64);
                }
                return Err(e);
            }
        };
        if let Err(lost) = slot.set((xs, res)) {
            // Another reader filled it first; ours is dropped.
            crate::storage::memory::handed_off(|| drop(lost));
            if counted {
                f.budget.give(BLOCK as u64);
            }
        }
        Ok(slot.get().map(|(xs, _)| &xs[..]))
    }

    /// Elements `i ..` up to `max` of them and the end of `i`'s block, in
    /// place in the full cache ([`BlockArray::cache`]), read into it if
    /// the budget allows; `None` when the array has no full cache or the
    /// budget or the cap refuses.
    ///
    /// # Errors
    ///
    /// As [`BlockArray::get`].
    pub(crate) fn cached_run(&self, i: u64, max: usize) -> Result<Option<&[T]>> {
        if i >= self.len || max == 0 {
            return Ok(None);
        }
        let (b, k) = (i / Self::PER_BLOCK, (i % Self::PER_BLOCK) as usize);
        Ok(self
            .full_block(b)?
            .map(|xs| &xs[k..xs.len().min(k.saturating_add(max))]))
    }

    /// Element `i`: one block read.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] past the end; an `InvalidData`
    /// [`Error::Io`] for a short read or a block that fails its CRC-32C;
    /// any other I/O error.
    pub(crate) fn get(&self, i: u64) -> Result<T> {
        if i >= self.len {
            return Err(Error::InvalidArgument("a block array index past its end"));
        }
        let (b, k) = (i / Self::PER_BLOCK, (i % Self::PER_BLOCK) as usize);
        if let Some(xs) = self.full_block(b)? {
            return Ok(xs[k]);
        }
        let off = k * T::WIDTH;
        self.with_block(b, |p| T::take(&p[off..]))
    }

    /// Elements `start .. start + out.len()` into `out`, one read per
    /// block.
    ///
    /// # Errors
    ///
    /// As [`BlockArray::get`].
    pub(crate) fn read(&self, start: u64, out: &mut [T]) -> Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let end = start
            .checked_add(out.len() as u64)
            .filter(|e| *e <= self.len)
            .ok_or(Error::InvalidArgument("a block array range past its end"))?;
        let mut i = start;
        let mut w = 0;
        while i < end {
            let b = i / Self::PER_BLOCK;
            let first = (i % Self::PER_BLOCK) as usize;
            let last = ((b + 1) * Self::PER_BLOCK).min(end);
            let n = (last - i) as usize;
            let dst = &mut out[w..w + n];
            if let Some(xs) = self.full_block(b)? {
                dst.copy_from_slice(&xs[first..first + n]);
            } else {
                self.with_block(b, |p| {
                    for (k, x) in dst.iter_mut().enumerate() {
                        *x = T::take(&p[(first + k) * T::WIDTH..]);
                    }
                })?;
            }
            w += n;
            i = last;
        }
        Ok(())
    }

    /// A reader of the elements from `start` on, in order, through one
    /// block buffer of its own.
    pub(crate) fn cursor(&self, start: u64) -> Cursor<'_, T> {
        Cursor {
            a: self,
            next: start,
            buf: Vec::new(),
            first: u64::MAX,
        }
    }
}

/// A reader of a [`BlockArray`] in order ([`BlockArray::cursor`]): one
/// block read per block of elements. Its buffer, one block, is allocated
/// at the first read; the caller accounts for it.
pub(crate) struct Cursor<'a, T> {
    a: &'a BlockArray<T>,
    next: u64,
    /// The decoded elements of the block that holds element `first`.
    buf: Vec<T>,
    first: u64,
}

impl<T: Elem> Cursor<'_, T> {
    /// The next element, `None` after the last.
    ///
    /// # Errors
    ///
    /// As [`BlockArray::get`].
    pub(crate) fn next_elem(&mut self) -> Result<Option<T>> {
        if self.next >= self.a.len {
            return Ok(None);
        }
        let per = BlockArray::<T>::PER_BLOCK;
        let b = self.next / per;
        if self.first != b * per {
            let n = (self.a.len - b * per).min(per) as usize;
            self.buf.clear();
            self.buf.resize(n, T::default());
            self.a.read(b * per, &mut self.buf)?;
            self.first = b * per;
        }
        let x = self.buf[(self.next - self.first) as usize];
        self.next += 1;
        Ok(Some(x))
    }

    /// The position of the next element.
    pub(crate) fn position(&self) -> u64 {
        self.next
    }
}

/// Bytes an [`ArrayWriter`] holds: its one-block buffer.
pub(crate) const ARRAY_WRITER_MEMORY: usize = BLOCK;

/// Writes a [`BlockArray`] in order through a buffer of one block, or,
/// resident, into memory taken block by block ([`ArrayWriter::resident`]).
pub(crate) struct ArrayWriter<T> {
    w: Option<SpillWriter>,
    dir_file: Option<SpillFile>,
    len: u64,
    mem: Option<InMemory<T>>,
    _t: PhantomData<T>,
}

/// The elements of a resident [`ArrayWriter`]: its full blocks, the block
/// being filled, and the memory taken for them.
struct InMemory<T> {
    blocks: Vec<Box<[T]>>,
    cur: Vec<T>,
    taken: Option<Taken>,
    from: std::sync::Arc<dyn FreeMem>,
}

/// Bytes taken per block of a resident array: its elements (at most a
/// block's payload), the pointer to them and the move of the vector of
/// pointers when it grows (the old and the new allocation).
const RESIDENT_BLOCK: u64 = BLOCK as u64 + 48;

impl<T: Elem> ArrayWriter<T> {
    /// A writer of a new spill file of `dir` named with `suffix`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] from the storage.
    pub(crate) fn new(dir: &mut SpillDir, suffix: &str) -> Result<ArrayWriter<T>> {
        let file = dir.create_suffixed(suffix)?;
        Ok(ArrayWriter {
            w: None,
            dir_file: Some(file),
            len: 0,
            mem: None,
            _t: PhantomData,
        })
    }

    /// A writer that holds the elements in memory, taking each block's
    /// memory from `from` before it fills it (rmp #240 round 2, A8: the
    /// projection in memory when it fits, FR-ALG-004). When `from`
    /// refuses a block, the elements written so far go to the spill file
    /// and the writer goes on as [`ArrayWriter::new`]'s, so the array is
    /// the same either way; `from` `None` is [`ArrayWriter::new`].
    ///
    /// # Errors
    ///
    /// As [`ArrayWriter::new`].
    pub(crate) fn resident(
        dir: &mut SpillDir,
        suffix: &str,
        from: Option<&std::sync::Arc<dyn FreeMem>>,
    ) -> Result<ArrayWriter<T>> {
        let mut w = ArrayWriter::new(dir, suffix)?;
        w.mem = from.map(|f| InMemory {
            blocks: Vec::new(),
            cur: Vec::new(),
            taken: None,
            from: f.clone(),
        });
        Ok(w)
    }

    /// Takes the memory of one more block; `false` when refused.
    fn take_block(m: &mut InMemory<T>) -> bool {
        let Some(t) = Taken::take(&m.from, RESIDENT_BLOCK) else {
            return false;
        };
        match &mut m.taken {
            Some(h) => h.absorb(t),
            None => m.taken = Some(t),
        }
        m.cur = Vec::with_capacity(BlockArray::<T>::PER_BLOCK as usize);
        true
    }

    /// Writes the elements held in memory to the file and goes on there.
    fn spill_mem(&mut self) -> Result<()> {
        let Some(m) = self.mem.take() else {
            return Ok(());
        };
        let file = self
            .dir_file
            .take()
            .ok_or(Error::InvalidArgument("an array writer after an error"))?;
        let mut w = SpillWriter::new(file, Vec::with_capacity(BLOCK))?;
        let mut b = [0u8; 8];
        for x in m.blocks.iter().flat_map(|xs| xs.iter()).chain(m.cur.iter()) {
            x.put(&mut b);
            w.write(&b[..T::WIDTH])?;
        }
        self.w = Some(w);
        // The memory is released here, `m` dropped.
        Ok(())
    }

    /// Elements written.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Appends `x`.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] from the storage, ENOSPC included; the file is then
    /// removed.
    pub(crate) fn push(&mut self, x: T) -> Result<()> {
        if let Some(m) = &mut self.mem {
            if m.cur.len() == m.cur.capacity() {
                if !m.cur.is_empty() {
                    let full = std::mem::take(&mut m.cur).into_boxed_slice();
                    m.blocks.push(full);
                }
                if !Self::take_block(m) {
                    self.spill_mem()?;
                    return self.push(x);
                }
            }
            m.cur.push(x);
            self.len += 1;
            return Ok(());
        }
        if self.w.is_none() {
            let file = self
                .dir_file
                .take()
                .ok_or(Error::InvalidArgument("an array writer after an error"))?;
            self.w = Some(SpillWriter::new(file, Vec::with_capacity(BLOCK))?);
        }
        let mut b = [0u8; 8];
        x.put(&mut b);
        self.w.as_mut().expect("a writer").write(&b[..T::WIDTH])?;
        self.len += 1;
        Ok(())
    }

    /// Ends the array.
    ///
    /// # Errors
    ///
    /// As [`ArrayWriter::push`].
    pub(crate) fn finish(mut self) -> Result<BlockArray<T>> {
        let resident = match self.mem.take() {
            Some(InMemory {
                mut blocks,
                cur,
                taken: Some(taken),
                ..
            }) => {
                if !cur.is_empty() {
                    blocks.push(cur.into_boxed_slice());
                }
                Some(Resident {
                    blocks: blocks.into_boxed_slice(),
                    _mem: taken,
                })
            }
            // No element.
            _ => None,
        };
        let file = match self.w.take() {
            Some(w) => Some(w.finish()?.0),
            // No element, or held in memory: the empty file is removed
            // with `dir_file`.
            None => None,
        };
        Ok(BlockArray {
            file,
            len: self.len,
            reads: AtomicU64::new(0),
            cache: None,
            full: None,
            overflow: None,
            resident,
            _t: PhantomData,
        })
    }
}

/// How a [`CsrBuilder`] treats entries of equal source and target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Equal {
    /// Every entry is kept.
    Keep,
    /// The first entry (by `tie`) is kept.
    Dedupe,
    /// One entry, whose payload is the sum of theirs in `tie` order.
    Sum,
}

/// A compressed sparse row array on disk ([`CsrBuilder`]).
#[derive(Debug)]
pub(crate) struct DiskCsr {
    /// `n + 1` offsets.
    pub(crate) row: BlockArray<u64>,
    pub(crate) col: BlockArray<u64>,
    /// The payload of each entry, if the builder had one: `f64` bits or
    /// an integer, as the caller wrote it.
    pub(crate) w: Option<BlockArray<u64>>,
}

impl DiskCsr {
    /// The number of nodes.
    pub(crate) fn nodes(&self) -> u64 {
        self.row.len().saturating_sub(1)
    }

    /// The number of entries.
    pub(crate) fn entries(&self) -> u64 {
        self.col.len()
    }

    /// Keeps the verified blocks of its arrays within `budget`
    /// ([`BlockArray::cache`]).
    pub(crate) fn cache(&mut self, core: &Arc<Core>, budget: &Arc<CacheBudget>) {
        self.row.cache(core.clone(), budget.clone());
        self.col.cache(core.clone(), budget.clone());
        if let Some(w) = &mut self.w {
            w.cache(core.clone(), budget.clone());
        }
    }

    /// The entry range of node `v`.
    ///
    /// # Errors
    ///
    /// As [`BlockArray::get`].
    pub(crate) fn range(&self, v: u64) -> Result<(u64, u64)> {
        let mut r = [0u64; 2];
        self.row.read(v, &mut r)?;
        Ok((r[0], r[1]))
    }
}

/// Builds a [`DiskCsr`] (module documentation).
pub(crate) struct CsrBuilder {
    sorter: Sorter,
    n: u64,
    payload: bool,
    equal: Equal,
}

impl CsrBuilder {
    /// A builder of a CSR over `n` nodes whose sorter runs go to `sorter`;
    /// with a 64-bit payload per entry if `payload`.
    pub(crate) fn new(sorter: Sorter, n: u64, payload: bool, equal: Equal) -> CsrBuilder {
        CsrBuilder {
            sorter,
            n,
            payload,
            equal,
        }
    }

    /// Adds the entry `u → v` with tie-breaker `tie` and payload `w`
    /// (ignored without a payload; `f64` bits for [`Equal::Sum`]).
    ///
    /// # Errors
    ///
    /// As [`Sorter::push_in`].
    pub(crate) fn push<B: Budget>(
        &mut self,
        u: u64,
        v: u64,
        tie: u64,
        w: u64,
        b: &mut B,
    ) -> std::result::Result<(), B::Error> {
        let mut key = [0u8; 24];
        key[..8].copy_from_slice(&u.to_be_bytes());
        key[8..16].copy_from_slice(&v.to_be_bytes());
        key[16..].copy_from_slice(&tie.to_be_bytes());
        let value = w.to_le_bytes();
        let value: &[u8] = if self.payload { &value } else { &[] };
        self.sorter.push_in(&key, value, b)
    }

    /// Sorts the entries and writes the arrays to files of `dir`.
    ///
    /// # Errors
    ///
    /// As [`Sorter::finish_in`] and [`ArrayWriter::push`];
    /// [`Error::InvalidArgument`] for an entry whose source is not below
    /// `n`.
    pub(crate) fn finish<B: Budget>(
        self,
        dir: &mut SpillDir,
        b: &mut B,
    ) -> std::result::Result<DiskCsr, B::Error> {
        let mut sorted = self.sorter.finish_in(b)?;
        let mut row = ArrayWriter::<u64>::new(dir, "row")?;
        let mut col = ArrayWriter::<u64>::new(dir, "col")?;
        let mut w = if self.payload {
            Some(ArrayWriter::<u64>::new(dir, "w")?)
        } else {
            None
        };
        // The entry waiting for one of a different `(u, v)`.
        let mut pending: Option<(u64, u64, u64)> = None;
        let mut next_row = 0u64;
        let mut flush = |e: (u64, u64, u64),
                         row: &mut ArrayWriter<u64>,
                         col: &mut ArrayWriter<u64>,
                         w: &mut Option<ArrayWriter<u64>>|
         -> Result<()> {
            while next_row <= e.0 {
                row.push(col.len())?;
                next_row += 1;
            }
            col.push(e.1)?;
            if let Some(w) = w {
                w.push(e.2)?;
            }
            Ok(())
        };
        while let Some((k, v)) = sorted.next_record()? {
            b.tick()?;
            let u = u64::take_be(&k[..8]);
            let t = u64::take_be(&k[8..16]);
            if u >= self.n {
                return Err(Error::InvalidArgument("a CSR entry past the last node").into());
            }
            let x = if self.payload { u64::take(v) } else { 0 };
            match pending {
                Some((pu, pv, pw)) if pu == u && pv == t => match self.equal {
                    Equal::Keep => {
                        flush((pu, pv, pw), &mut row, &mut col, &mut w)?;
                        pending = Some((u, t, x));
                    }
                    Equal::Dedupe => {}
                    Equal::Sum => {
                        let sum = f64::from_bits(pw) + f64::from_bits(x);
                        pending = Some((pu, pv, sum.to_bits()));
                    }
                },
                Some(e) => {
                    flush(e, &mut row, &mut col, &mut w)?;
                    pending = Some((u, t, x));
                }
                None => pending = Some((u, t, x)),
            }
        }
        if let Some(e) = pending {
            flush(e, &mut row, &mut col, &mut w)?;
        }
        while next_row <= self.n {
            row.push(col.len())?;
            next_row += 1;
        }
        Ok(DiskCsr {
            row: row.finish()?,
            col: col.finish()?,
            w: w.map(ArrayWriter::finish).transpose()?,
        })
    }
}

/// Big-endian reads of sort keys.
trait TakeBe {
    fn take_be(b: &[u8]) -> Self;
}

impl TakeBe for u64 {
    fn take_be(b: &[u8]) -> u64 {
        let mut x = [0u8; 8];
        x.copy_from_slice(&b[..8]);
        u64::from_be_bytes(x)
    }
}

#[cfg(test)]
mod tests;
