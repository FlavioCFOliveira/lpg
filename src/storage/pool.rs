//! The buffer pool (TS-08).
//!
//! - **Frames.** Each frame holds one page in a `Box<[u8]>` behind a
//!   [`crate::sync::RwLock`] latch, with an atomic pin count, an atomic usage
//!   count and an atomic dirty flag. The frame table has one slot per page
//!   the memory cap could hold; a slot gets its page buffer only when the
//!   accountant grants the bytes.
//! - **Page table.** [`SHARDS`] shards, each a `RwLock<HashMap>` from page
//!   number to frame. A frame is pinned only while its shard is latched, and
//!   eviction detaches a frame under the exclusive shard latch after seeing
//!   that only the evictor holds a pin. So no reader can reach a frame that
//!   eviction is taking (PostgreSQL `BufferAlloc`: lookup and pin under the
//!   partition lock, R-PG `src/backend/storage/buffer/bufmgr.c`).
//! - **Eviction.** A clock sweep over the frames (PostgreSQL
//!   `StrategyGetBuffer`, R-PG `src/backend/storage/buffer/freelist.c:236-310`):
//!   a pinned frame is skipped; a frame with a usage count above 0 has it
//!   decremented; the first unpinned frame at 0 is the victim. Usage counts
//!   stop at [`MAX_USAGE`], PostgreSQL's `BM_MAX_USAGE_COUNT`. A miss takes
//!   the victim whether clean or dirty; a reservation for another user
//!   first sweeps for clean frames only, then also takes dirty ones (TS-08
//!   order).
//! - **Cleaner** (design D10). The thread `lpg-cleaner` runs
//!   [`Pool::run_cleaner`]: it keeps up to [`RESERVE_FRAMES`] frames, at
//!   most an eighth of the frames that have a buffer, clean, unpinned and
//!   unmapped on a free list. It turns its own clock hand, which ages
//!   frames as the sweep does and frees each unpinned frame at usage 0,
//!   after writing it if it is dirty with a durable page LSN. It works only
//!   when the pool cannot grow, so it never drops cached pages while memory
//!   is free. It wakes when a miss leaves the free list at or below half
//!   its target or finds it empty, and at least every [`CLEANER_PERIOD`]
//!   (rmp #244: a wake on every miss below the target cost more than the
//!   round). A miss takes
//!   a free frame first; the synchronous sweep stays the fallback, and a
//!   sweep that finds no victim looks at the free list once more, since the
//!   cleaner may have moved the last unpinned frames there meanwhile. Pattern: PostgreSQL's background writer, which cleans the
//!   buffers the clock sweep will reach next so that backends find them
//!   clean (`BgBufferSync`, R-PG @ `71e406c`
//!   `src/backend/storage/buffer/bufmgr.c:3858-4139`), and which skips
//!   pinned and recently used buffers (`SyncOneBuffer`, `bufmgr.c:4144-4190`).
//! - **Ring** (design D10). A bulk read ([`Ring`]) loads pages into a ring
//!   of at most [`RING_FRAMES`] frames, an eighth of the slots for a small
//!   pool, and reuses its oldest frame for each later miss, so a scan
//!   larger than the pool does not evict other pages. PostgreSQL's
//!   `BAS_BULKREAD` strategy (R-PG @ `71e406c`
//!   `src/backend/storage/buffer/freelist.c:444-461, 528, 625-770`;
//!   `src/backend/storage/buffer/README:213-243`). A scan takes a ring
//!   only when its tree is larger than a quarter of the slots
//!   ([`Pool::ring_for`], rmp #229), as PostgreSQL's `initscan` takes its
//!   ring only above a quarter of shared buffers (R-PG @ `e4c395d`
//!   `src/backend/access/heap/heapam.c:401, 430`); a smaller tree is read
//!   through the pool and stays cached. A read made of many cursors (a
//!   chunk each) or ranges continues one ring (`LeafScan::bulk_with`). A
//!   ring frame's reuse counts in
//!   `page_cache.ring_reuses`, not as an eviction, as `pg_stat_io` counts
//!   `reuses` apart from `evictions` (`bufmgr.c:2650-2665`).
//! - **WAL before data.** A dirty frame is written only when its page LSN is
//!   at most the durable LSN, and only into reserved space (TS-05). Pinned
//!   frames are never evicted, so the pages a commit pins (TS-16 step 6)
//!   stay in the pool. Under NO-STEAL a page changed by a commit carries
//!   that commit's LSN, which is not durable until its WAL group is synced.
//! - **I/O.** Positional reads and writes through the storage trait, using
//!   the OS cache. Every read verifies the page checksum; a failure fails
//!   the read and sets the database's unusable latch (FR-REC-005).
//! - **Memory.** Page buffers are charged to the memory accountant, and so
//!   are the frame table and page-table estimate, charged once at creation.
//!   A floor of pages, by default 1 % of the cap, is charged at creation and
//!   never given back, so the pool can always run (TS-08). A large
//!   commit's apply grows frames beyond it from its frame credit
//!   ([`Pool::set_frame_credit`], rmp #135).
//! - **Admission** (rmp #137). While a frame credit is set, a pin by any
//!   other thread is admitted only if the credit's owner can still reach
//!   every frame it may need: buffers + credit pages >= need + the pins of
//!   other threads. A pin that does not fit first tries one more buffer
//!   from the accountant, else it fails with [`Error::MemoryLimit`]. Pins
//!   are counted in striped counters ([`Pins`]), raised before a frame is
//!   pinned and lowered after it is unpinned, so the count bounds the
//!   frames other threads hold. A walk from page to page
//!   ([`PinnedPage::release_and_fetch`]) is admitted and counted once. A
//!   reservation for another user that would
//!   free a buffer passes the same admission. Pattern: SQLite's page cache
//!   refuses a new page once the pinned pages would eat into the minimum
//!   other caches keep (`mxPinned`, R-SQLITE @ `1e167bc`
//!   `src/pcache1.c:190, 916-923`); PostgreSQL caps each backend's pins to
//!   its share of the pool (`MaxProportionalPins`, R-PG @ `71e406c`
//!   `src/backend/storage/buffer/bufmgr.c:2711-2727, 4252`) and fails a
//!   backend that finds no unpinned buffer (`freelist.c:265-276`).
//!
//! - **Reuse accounting** (rmp #197). Each frame records the statement
//!   that mapped its page (a miss's load or a new page's creation), from
//!   the thread's statement mark ([`counters::statement`]; 0 outside any
//!   statement). A hit is a request served from the pool and counted in
//!   `page_cache.hits`, a ring hit included. A hit of that same statement
//!   counts in `page_cache.rereads_same_statement`; a hit of any other
//!   statement, or outside a statement, marks the page reused, for good
//!   until it is evicted. The integrity check's, the undo's and the
//!   checkpoint's pins count no hit and change nothing. Each eviction (a
//!   ring frame's reuse is not one)
//!   counts in `page_cache.evicted_reused` if the page is marked reused
//!   and in `page_cache.evicted_unused` otherwise, so the two add up to
//!   `page_cache.evictions`; the unused count is the pages that no later
//!   statement read before they were dropped (scan pollution), however
//!   often their own statement re-read them: a query scan re-reads each
//!   page many times (a leaf per batch, a node record per row), which the
//!   first definition, any second hit, counted as reuse (FINDING 1687).
//!   The boundary is the statement because a reader's own re-reads are
//!   not a reuse in the references: Linux marks a folio accessed only
//!   once when one read stream reads it several times (`mm/filemap.c`
//!   `filemap_read`, `pos_same_folio`, studied only, GPL), and
//!   PostgreSQL's ring keeps a bulk reader's own pins at usage 1, so
//!   only another backend's pin makes a ring buffer "touched by someone
//!   else" (R-PG @ `71e406c` `bufmgr.c:3339-3353`, `freelist.c:660-666`).
//!   A cursor boundary would be finer than the statement but split one
//!   statement's per-row point reads into separate readers. The owner is
//!   separate from the usage count, which the sweep and the cleaner
//!   lower, so a victim's usage count, always 0, cannot tell; PostgreSQL's
//!   `pg_stat_io` splits evictions only by origin (`IOOP_EVICT`,
//!   `IOOP_REUSE`, `bufmgr.c:2648-2665`). Refault distances
//!   (`mm/workingset.c`) are not tracked.
//!
//! Hit and miss counts are kept per shard and sent to the metrics sink by
//! [`Pool::publish_metrics`], which every checkpoint calls, so a hit makes
//! no sink call. Evictions and dirty writes are sent as they happen.

use crate::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use crate::sync::{
    Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    TryLockError, thread_local,
};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::counters;
use super::datafile::Datafile;
use super::error::{Error, Health, Result};
use super::memory::{MemoryAccountant, Reservation};
use super::page::{self, PAGE_BYTES, PAGE_SIZE};
use crate::obs::MetricsSink;
use crate::obs::names::cache::{
    EVICTED_REUSED, EVICTED_UNUSED, EVICTIONS, FLUSHES, HITS, PAGE_FAULTS, REREADS_SAME_STATEMENT,
    RING_REUSES,
};

/// Page-table shards; PostgreSQL uses 128 buffer-mapping partitions
/// (`NUM_BUFFER_PARTITIONS`, R-PG `src/include/storage/lwlock.h`).
pub(crate) const SHARDS: usize = 128;

/// Highest usage count, as PostgreSQL's `BM_MAX_USAGE_COUNT` (R-PG
/// `src/include/storage/buf_internals.h:144`).
pub(crate) const MAX_USAGE: u32 = 5;

/// Default pool floor, in thousandths of the memory cap (TS-08: 1 %).
pub(crate) const DEFAULT_FLOOR_PERMILLE: u64 = 10;

/// Most frames the cleaner keeps on the free list: PostgreSQL's
/// `bgwriter_lru_maxpages`, the most buffers its background writer makes
/// clean ahead of the clock sweep in one round (R-PG @ `71e406c`
/// `src/backend/utils/misc/postgresql.conf.sample:206`, used at
/// `src/backend/storage/buffer/bufmgr.c:191, 4093`). The target is also at
/// most an eighth of the frames that have a buffer, the cap PostgreSQL
/// puts on every strategy ring (`src/backend/storage/buffer/freelist.c:528`),
/// so a small pool, or one shrunk by reservations, keeps most of its frames
/// for pages.
pub(crate) const RESERVE_FRAMES: usize = 100;

/// Most frames of a bulk read's ring: 256 KiB of 8 KiB pages, PostgreSQL's
/// `BAS_BULKREAD` ring (R-PG @ `71e406c`
/// `src/backend/storage/buffer/freelist.c:444-461`), at most an eighth of
/// the slots (`freelist.c:528`).
pub(crate) const RING_FRAMES: usize = 32;

/// Longest time the cleaner sleeps between rounds: PostgreSQL's
/// `bgwriter_delay` default (R-PG @ `71e406c`
/// `src/backend/utils/misc/postgresql.conf.sample:205`).
pub(crate) const CLEANER_PERIOD: std::time::Duration = std::time::Duration::from_millis(200);

/// Page number of a frame that holds no page.
const NO_PAGE: u64 = u64::MAX;

/// [`Frame::owner`] of a page that served a hit of a statement other than
/// the one that mapped it. No statement has this identifier.
const REUSED: u64 = u64::MAX;

/// Pins the pool's own threads take outside admission while a frame
/// credit is set (module documentation, Admission), one at a time each:
/// the checkpoint pass's pin ([`Pool::checkpoint_pass`]) and the
/// cleaner's claim of a frame ([`Pool::clean`]). The owner's need
/// includes them.
pub(crate) const SYSTEM_PINS: u64 = 2;

/// Striped pin counters ([`Pins`]): a thread always uses the same one.
#[cfg(not(loom))]
const PIN_STRIPES: usize = 32;
/// Under `loom` two stripes, so that the model's sums stay small.
#[cfg(loom)]
const PIN_STRIPES: usize = 2;

/// Stripe of a pin that is not counted: the credit owner's, or a pin
/// exempt from admission taken while a credit is set.
const NO_STRIPE: u32 = u32::MAX;

/// Polls of [`Pool::set_frame_credit`] for the pins taken before the
/// credit was set to go, [`ACTIVATION_PAUSE`] apart: about one second.
const ACTIVATION_POLLS: u32 = 1000;

/// Pause between two polls of [`Pool::set_frame_credit`].
const ACTIVATION_PAUSE: std::time::Duration = std::time::Duration::from_millis(1);

/// Source of thread tags; 0 means no thread. A plain `std` atomic: it
/// only hands out distinct numbers, and a model checker's atomic cannot be
/// a `static`.
static NEXT_TAG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

thread_local! {
    /// The calling thread's tag: distinct for every thread of the process.
    static TAG: u64 = NEXT_TAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The calling thread's tag ([`TAG`]).
fn thread_tag() -> u64 {
    TAG.with(|t| *t)
}

/// Pin count of a frame on the free list. Like [`EMPTY`], a
/// compare-and-swap from 0 can never succeed on it, so neither sweep nor a
/// ring can claim a free frame: only [`Reserve::take`] hands it out.
const FREE: u32 = u32::MAX - 1;

/// Pin count of a slot without a page buffer. The sweep claims a frame
/// with a compare-and-swap from 0 to 1, which can never succeed on this
/// value, so an empty slot has exactly one owner: the thread that took it
/// from the list of empty slots.
const EMPTY: u32 = u32::MAX;

/// Fibonacci hashing of page numbers: one multiplication. Page numbers are
/// dense integers, so this spreads them evenly (Knuth, TAOCP vol. 3, §6.4).
#[derive(Default)]
struct PageHasher(u64);

impl Hasher for PageHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("the page table hashes only u64 keys")
    }

    fn write_u64(&mut self, page: u64) {
        self.0 = page.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type PageMap = HashMap<u64, u32, BuildHasherDefault<PageHasher>>;

/// Runs `f`, which allocates or frees one cache slot's buffer: outside the
/// thread allocation counter in the RAM-bound test
/// ([`super::memory::handed_off`]). A slot's buffer is allocated by the
/// thread that misses and freed by whichever thread shrinks the pool.
fn slot_buffer<R>(f: impl FnOnce() -> R) -> R {
    super::memory::handed_off(f)
}

struct Frame {
    latch: RwLock<Box<[u8]>>,
    /// The page held, or [`NO_PAGE`]. Changed only by a thread that holds
    /// the only pin, under the page's shard latch.
    page: AtomicU64,
    /// Pins, or [`EMPTY`] for a slot without a buffer.
    pins: AtomicU32,
    usage: AtomicU32,
    /// Set by a writer under the write latch; cleared by eviction under the
    /// read latch after the page is written.
    dirty: AtomicBool,
    /// The statement that mapped the page ([`counters::statement`]), or
    /// [`REUSED`] once a hit of another statement served it (module
    /// documentation, Reuse accounting). Set when a page is mapped, under
    /// the shard's write latch while only the mapping thread pins the
    /// frame; changed to [`REUSED`] by a hit while it pins the frame; read
    /// by eviction after it sees its own pin as the only one.
    owner: AtomicU64,
}

impl Frame {
    fn empty() -> Frame {
        Frame {
            latch: RwLock::new(Box::default()),
            page: AtomicU64::new(NO_PAGE),
            pins: AtomicU32::new(EMPTY),
            usage: AtomicU32::new(0),
            dirty: AtomicBool::new(false),
            owner: AtomicU64::new(counters::NO_STATEMENT),
        }
    }

    fn unpin(&self) {
        // Release: our reads and writes of the page happen before an
        // evictor that sees the count drop (Acquire in `detach`).
        self.pins.fetch_sub(1, Ordering::Release);
    }
}

/// One page-table shard, on its own cache lines.
#[repr(align(128))]
struct Shard {
    map: RwLock<PageMap>,
    hits: AtomicU64,
    misses: AtomicU64,
    /// Hits by the statement that mapped the page, before any other
    /// statement's hit (`page_cache.rereads_same_statement`).
    rereads: AtomicU64,
}

/// Frames with a page buffer, and the slots without one.
pub(crate) struct Growth {
    pub(crate) buffers: u64,
    empty: Vec<u32>,
    /// The frame credit of a committing thread ([`Pool::set_frame_credit`]):
    /// memory reserved before a large commit's commit point for the frames
    /// its apply may need (rmp #135). Only its owner ([`Pins`]) grows
    /// frames from it.
    pub(crate) credit: Option<Reservation>,
    /// While a credit is set, the frames its owner may need at once,
    /// [`SYSTEM_PINS`] included; 0 otherwise.
    pub(crate) need: u64,
}

impl Growth {
    /// A state with `buffers` buffers and no empty slot (models).
    #[cfg(all(test, loom))]
    pub(crate) fn with_buffers(buffers: u64) -> Growth {
        Growth {
            buffers,
            empty: Vec::new(),
            credit: None,
            need: 0,
        }
    }

    /// Whole pages left in the credit.
    fn credit_pages(&self) -> u64 {
        self.credit.as_ref().map_or(0, |c| c.bytes() / PAGE_BYTES)
    }

    /// Whether the owner of the credit still reaches `need` frames while
    /// other threads pin `pinned` frames: every buffer they do not pin, and
    /// every page of the credit.
    pub(crate) fn covers(&self, pinned: u64) -> bool {
        self.buffers + self.credit_pages() >= self.need + pinned
    }

    /// Whether the pool must keep every buffer it has: it is at its floor,
    /// or one buffer fewer would leave a set credit's owner short of its
    /// need while other threads pin what `pins` counts.
    fn keeps(&self, floor: u64, pins: &Pins) -> bool {
        self.buffers <= floor
            || (self.credit.is_some()
                && self.buffers - 1 + self.credit_pages() < self.need + pins.sum())
    }
}

/// The pins counted for admission (module documentation, Admission), and
/// the credit's guard.
///
/// A pin is counted in its thread's stripe before the frame is pinned and
/// uncounted after the frame is unpinned, so the sum bounds the frames
/// other threads pin. Each stripe word holds its count and the guard bit
/// [`GUARD_BIT`]. Without a credit a pin is counted on a fast path by one
/// `fetch_add` on its stripe; the activation sets the guard bit of every
/// stripe by one `fetch_or` each, then sums them. Both are
/// read-modify-writes of the same word, so in that word's modification
/// order one comes first: either the activation's sum includes the pin, or
/// the pin's `fetch_add` returns the guard bit and the pin is uncounted and
/// goes through admission instead. The argument needs only the coherence
/// of one location, not a store-load ordering across two (Dekker's
/// pattern), which `loom` does not check with `SeqCst` accesses (`loom`
/// 0.7.2 `README.md:66-74`, "Unsupported features"). `guard`, a copy of
/// the bit for the owner's and admission's checks, and `owner` change only
/// under the growth mutex, where admission also runs.
pub(crate) struct Pins {
    stripes: Box<[Stripe]>,
    /// Whether a frame credit is set.
    guard: AtomicBool,
    /// The tag of the credit's owner ([`thread_tag`]), 0 without a credit.
    owner: AtomicU64,
}

/// The guard bit of a stripe word ([`Pins`]); the count is below it.
const GUARD_BIT: u64 = 1 << 63;

/// One pin counter, on its own cache lines.
#[repr(align(128))]
struct Stripe(AtomicU64);

impl Pins {
    pub(crate) fn new() -> Pins {
        Pins {
            stripes: (0..PIN_STRIPES)
                .map(|_| Stripe(AtomicU64::new(0)))
                .collect(),
            guard: AtomicBool::new(false),
            owner: AtomicU64::new(0),
        }
    }

    /// Heap bytes of the stripes.
    fn heap_bytes() -> u64 {
        (PIN_STRIPES * std::mem::size_of::<Stripe>()) as u64
    }

    /// The calling thread's stripe.
    pub(crate) fn stripe() -> u32 {
        (thread_tag() % PIN_STRIPES as u64) as u32
    }

    /// The pins counted now.
    pub(crate) fn sum(&self) -> u64 {
        self.stripes
            .iter()
            .map(|s| s.0.load(Ordering::SeqCst) & !GUARD_BIT)
            .sum()
    }

    /// Counts a pin in `stripe`; returns the word before.
    fn raise(&self, stripe: u32) -> u64 {
        self.stripes[stripe as usize]
            .0
            .fetch_add(1, Ordering::SeqCst)
    }

    /// Uncounts a pin of `stripe`, if it was counted.
    pub(crate) fn lower(&self, stripe: u32) {
        if stripe != NO_STRIPE {
            self.stripes[stripe as usize]
                .0
                .fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Counts a pin in `stripe` if no credit is set, and says whether it
    /// did.
    pub(crate) fn count_unguarded(&self, stripe: u32) -> bool {
        if self.raise(stripe) & GUARD_BIT == 0 {
            return true;
        }
        self.lower(stripe);
        false
    }

    /// Whether a credit is set and the calling thread owns it.
    pub(crate) fn owned(&self) -> bool {
        self.guard.load(Ordering::SeqCst) && self.owner.load(Ordering::SeqCst) == thread_tag()
    }

    /// Sets the guard for the calling thread; under the growth mutex. A
    /// sum after it includes every pin counted on the fast path.
    pub(crate) fn arm(&self) {
        self.owner.store(thread_tag(), Ordering::SeqCst);
        self.guard.store(true, Ordering::SeqCst);
        for s in &self.stripes[..] {
            s.0.fetch_or(GUARD_BIT, Ordering::SeqCst);
        }
    }

    /// Clears the guard; under the growth mutex.
    pub(crate) fn disarm(&self) {
        for s in &self.stripes[..] {
            s.0.fetch_and(!GUARD_BIT, Ordering::SeqCst);
        }
        self.guard.store(false, Ordering::SeqCst);
        self.owner.store(0, Ordering::SeqCst);
    }

    /// Admission of one counted pin in `stripe`, with `g` the growth state
    /// under its mutex: counted if no credit is set, or if `g` still covers
    /// the owner's need with it. Returns whether it was.
    pub(crate) fn admit(&self, g: &Growth, stripe: u32) -> bool {
        if !self.guard.load(Ordering::SeqCst) || g.covers(self.sum() + 1) {
            self.raise(stripe);
            return true;
        }
        false
    }
}

/// A pin's place in [`Pins`]: lowered when dropped, unless kept by a
/// [`PinnedPage`].
struct Ticket<'a> {
    pins: &'a Pins,
    stripe: u32,
}

impl Ticket<'_> {
    /// Hands the stripe to the pinned page that now holds the pin.
    fn keep(mut self) -> u32 {
        std::mem::replace(&mut self.stripe, NO_STRIPE)
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.pins.lower(self.stripe);
    }
}

/// The cleaner's free list and the hand-off between the cleaner and the
/// threads that miss (module documentation, Cleaner).
///
/// A frame on the list has a buffer, no page and the pin count [`FREE`],
/// which no compare-and-swap claims; it changes only under the list's
/// mutex, so each free frame has exactly one taker. A taker that leaves
/// the list at or below half its target, or finds it empty, wakes the
/// cleaner ([`Reserve::low`]). The
/// wake is a flag under `state`'s mutex with a condition variable, so it
/// is never lost; `pending` only spares the mutex while a wake is already
/// on its way.
pub(crate) struct Reserve {
    list: Mutex<Vec<u32>>,
    /// The highest target, [`RESERVE_FRAMES`] or an eighth of the slots.
    max: usize,
    /// The target of the last round: `max`, or an eighth of the frames
    /// with a buffer if fewer.
    target: AtomicUsize,
    pending: AtomicBool,
    state: Mutex<CleanerState>,
    cv: Condvar,
    /// Tests only: wakes sent to the cleaner (not those a pending wake
    /// absorbed). A plain `std` counter: the model checkers need not
    /// explore it.
    #[cfg(test)]
    pub(crate) wakes: std::sync::atomic::AtomicU64,
}

#[derive(Default)]
struct CleanerState {
    wake: bool,
    stop: bool,
}

impl Reserve {
    pub(crate) fn new(max: usize) -> Reserve {
        Reserve {
            list: Mutex::new(Vec::with_capacity(max)),
            max,
            target: AtomicUsize::new(max),
            pending: AtomicBool::new(false),
            state: Mutex::new(CleanerState::default()),
            cv: Condvar::new(),
            #[cfg(test)]
            wakes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn lock_list(&self) -> MutexGuard<'_, Vec<u32>> {
        // A push or pop either completes or aborts the process.
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_state(&self) -> MutexGuard<'_, CleanerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Frames on the free list.
    pub(crate) fn len(&self) -> usize {
        self.lock_list().len()
    }

    /// Puts frame `i`, pinned once by the caller, with a buffer and no
    /// page, on the free list.
    fn put(&self, f: &Frame, i: u32) {
        let mut list = self.lock_list();
        // Under the list's mutex: a taker sees `FREE` until it pops `i`.
        f.pins.store(FREE, Ordering::Relaxed);
        list.push(i);
    }

    /// Takes a free frame, pinned once by the caller; wakes the cleaner if
    /// the list was empty or is left at or below its low watermark, half
    /// the last round's target ([`Reserve::low`]).
    fn take(&self, frames: &[Frame]) -> Option<u32> {
        let mut list = self.lock_list();
        let i = list.pop();
        if let Some(i) = i {
            frames[i as usize].pins.store(1, Ordering::Relaxed);
        }
        let low = self.low(list.len(), i.is_none());
        drop(list);
        if low {
            self.wake();
        }
        i
    }

    /// Whether a take that leaves `len` frames on the list, or found it
    /// `empty`, wakes the cleaner: never when the highest target is 0;
    /// always when the list was empty, since the last round's target may
    /// be stale (a pool that grew since); else when `len` is at most half
    /// the last round's target.
    ///
    /// PERF (rmp #244): a wake on every take below the target made the
    /// cleaner refill one or two frames per round, and its futex wake and
    /// sleep took 20.4 % of the samples of Portal BASE at cap 5 %, the
    /// taker's `notify_one` 7.5 %. A low watermark below the refill target
    /// is the hysteresis of Linux's `kswapd`, woken at the low watermark
    /// and reclaiming up to the high one (`mm/vmscan.c`, studied only).
    /// PostgreSQL's background writer is woken once per hibernation, by
    /// the first buffer allocation after it (R-PG @ `71e406c`
    /// `src/backend/storage/buffer/freelist.c:218-229, 364-370`,
    /// `bgwprocno`). Half of the target is a ratio of the pool's own size
    /// (an eighth of its buffers, at most [`RESERVE_FRAMES`]), not a
    /// machine constant. A taker never waits for the cleaner: one that
    /// finds the list empty sweeps itself, as before.
    fn low(&self, len: usize, empty: bool) -> bool {
        if len >= self.max {
            return false;
        }
        empty || len <= self.target.load(Ordering::Relaxed) / 2
    }

    /// Wakes the cleaner for a round.
    pub(crate) fn wake(&self) {
        // AcqRel: a waker that sees `true` knows the cleaner has not yet
        // cleared it for a round that starts after its swap.
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        #[cfg(test)]
        self.wakes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.lock_state().wake = true;
        self.cv.notify_one();
    }

    /// The cleaner's wait for its next round: returns `false` once the
    /// cleaner must stop. Waits for a wake, for at most [`CLEANER_PERIOD`]
    /// (neither model checker times out a wait), or until the stop; with
    /// `forever`, for a wake or the stop only.
    fn wait(&self, forever: bool) -> bool {
        let mut st = self.lock_state();
        if !st.wake && !st.stop {
            st = if forever {
                self.cv.wait(st).unwrap_or_else(PoisonError::into_inner)
            } else {
                self.cv
                    .wait_timeout(st, CLEANER_PERIOD)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            };
        }
        if st.stop {
            return false;
        }
        st.wake = false;
        drop(st);
        // Cleared before the round looks at the list: a take after this
        // point wakes the cleaner again.
        self.pending.store(false, Ordering::Release);
        true
    }

    /// Asks the cleaner to stop.
    fn stop(&self) {
        self.lock_state().stop = true;
        self.cv.notify_all();
    }
}

/// The frames of one bulk read (module documentation, Ring): their
/// indices in load order, at most [`Pool::ring_frames`]; `next` is the
/// slot of the oldest once the ring is full. It holds no pin; a frame of
/// the ring is reused only if it is unpinned, at usage 0 and can be
/// detached, as the sweep would take it.
#[derive(Debug, Default)]
pub(crate) struct Ring {
    frames: Vec<u32>,
    next: usize,
}

impl Ring {
    /// The bytes the ring holds on the heap.
    pub(crate) fn heap_bytes(&self) -> u64 {
        (self.frames.capacity() * std::mem::size_of::<u32>()) as u64
    }
}

/// Tests only: what the cleaner, the free list and the rings did.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Counts {
    /// Misses served by a free frame.
    pub(crate) free_takes: AtomicU64,
    /// Misses that ran the synchronous sweep.
    pub(crate) sweeps: AtomicU64,
    /// Frames the cleaner put on the free list.
    pub(crate) cleaned: AtomicU64,
    /// Dirty frames the cleaner wrote.
    pub(crate) cleaner_writes: AtomicU64,
    /// Rounds of the cleaner.
    pub(crate) rounds: AtomicU64,
    /// Ring frames reused for a bulk read's miss.
    pub(crate) ring_reuses: AtomicU64,
    /// Ring frames dropped because they could not be reused.
    pub(crate) ring_drops: AtomicU64,
    /// Frames grown from a frame credit.
    pub(crate) credit_grows: AtomicU64,
    /// Pins of other threads admitted while a frame credit was set, one
    /// more buffer paying for some of them.
    pub(crate) admitted: AtomicU64,
    /// Pins of other threads refused while a frame credit was set.
    pub(crate) refused: AtomicU64,
    /// Polls of `set_frame_credit` that waited for earlier pins.
    pub(crate) activation_waits: AtomicU64,
}

/// A function that frees memory of the cap ([`Pool::set_reclaim`]).
pub(crate) type Reclaim = Box<dyn Fn() -> bool + Send + Sync>;

/// The buffer pool of one database.
pub(crate) struct Pool {
    frames: Box<[Frame]>,
    shards: Box<[Shard]>,
    hand: AtomicUsize,
    /// The cleaner's own clock hand.
    cleaner_hand: AtomicUsize,
    growth: Mutex<Growth>,
    pins: Pins,
    reserve: Reserve,
    ring_frames: usize,
    floor_frames: u64,
    /// The calls of [`Pool::look_at`] at work.
    groups: AtomicU32,
    /// Bytes charged at creation: frame table, page-table estimate, floor.
    fixed_bytes: u64,
    accountant: Arc<MemoryAccountant>,
    data: Arc<Datafile>,
    health: Arc<Health>,
    durable_lsn: Arc<AtomicU64>,
    sink: Arc<dyn MetricsSink>,
    /// Hits, misses and same-statement re-reads already sent to the sink.
    published: Mutex<(u64, u64, u64)>,
    /// Frees memory held by a cache that can give it back (the plan
    /// cache, rmp #220) when the frames cannot: returns whether it freed
    /// any. Set once, after the engine's state exists
    /// ([`Pool::set_reclaim`]).
    reclaim: std::sync::OnceLock<Reclaim>,
    /// Tests only: runs in [`Pool::write_new_page`] after the data-file
    /// write, with the frame's exclusive latch held.
    #[cfg(test)]
    pub(crate) after_direct_write: Mutex<Option<super::wal::Hook>>,
    /// Tests only: page-copy reservations so far, and the 1-based number of
    /// the one that fails with [`Error::MemoryLimit`] (0: none), a fail
    /// point of TS-30 R10 for the TS-16 step 6 undo.
    #[cfg(test)]
    pub(crate) copy_calls: AtomicU64,
    #[cfg(test)]
    pub(crate) fail_copy: AtomicU64,
    #[cfg(test)]
    pub(crate) counts: Counts,
}

/// The most pages [`Pool::look_at`] holds at once.
///
/// PERF (rmp #681): in a prototype that touched the exact lines of each
/// search, groups of 8, 16 and 32 leaves made LDBC SNB SF1 IC9 9.6, 10.2 and
/// 11.1 % faster, and IC3 11.9, 12.1 and 12.6 %.
pub(crate) const GROUP: usize = 16;

/// Ends the count of one group in [`Pool::groups`].
struct Group<'a>(&'a AtomicU32);

impl Drop for Group<'_> {
    fn drop(&mut self) {
        // Relaxed: a bare count, which guards no memory.
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A pinned page. While it exists the frame is not evicted. Dropping it
/// unpins the frame.
pub(crate) struct PinnedPage<'a> {
    pool: &'a Pool,
    frame: u32,
    /// Its stripe in [`Pins`], or [`NO_STRIPE`].
    stripe: u32,
}

/// How a memory cap divides into pool slots and fixed charges.
pub(crate) struct Sizing {
    slots: u32,
    floor_frames: u64,
    per_shard: usize,
    /// Bytes charged at creation: frame table, page-table estimate, floor.
    pub(crate) fixed_bytes: u64,
}

impl Sizing {
    /// Sizes a pool for `cap` bytes with a floor of `floor_permille`
    /// thousandths of the cap, at least one page.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if the cap cannot hold the frame table and
    /// the floor, or exceeds 32 TiB.
    pub(crate) fn new(cap: u64, floor_permille: u64) -> Result<Sizing> {
        let slots = u32::try_from(cap / PAGE_BYTES)
            .map_err(|_| Error::InvalidArgument("memory_cap exceeds 32 TiB"))?;
        let floor_frames = (cap / 1000 * floor_permille / PAGE_BYTES).max(1);
        // Twice the mean occupancy per shard: a shard whose occupancy
        // fluctuates above its capacity rehashes, an allocation on the miss
        // path. Measured (lab::pool_fixed, 10 % cache, 30 000 misses under
        // heaptrack): 80 allocations with 1×, 0 with 2×.
        let per_shard = (slots as usize).div_ceil(SHARDS) * 2;
        // std's HashMap is hashbrown: per bucket one (u64, u32) entry, padded
        // to 16 bytes, and one control byte; buckets are a power of two at
        // most 7/8 full. This is an estimate of the allocation.
        let buckets = (per_shard * 8).div_ceil(7).next_power_of_two() as u64;
        let table_bytes = SHARDS as u64 * (buckets * 17 + 16);
        // Each slot: its frame, and its index in the list of empty slots.
        let frame_bytes = u64::from(slots) * (std::mem::size_of::<Frame>() + 4) as u64;
        let fixed_bytes =
            frame_bytes + table_bytes + Pins::heap_bytes() + floor_frames * PAGE_BYTES;
        if slots == 0 || fixed_bytes > cap {
            return Err(Error::InvalidArgument(
                "memory_cap is too small for the buffer pool",
            ));
        }
        Ok(Sizing {
            slots,
            floor_frames,
            per_shard,
            fixed_bytes,
        })
    }

    /// Bytes charged at creation other than the floor's page buffers: the
    /// frame table and the page-table estimate (the `bench` feature's
    /// `cap_for`, rmp #122).
    #[cfg(feature = "bench")]
    pub(crate) fn overhead_bytes(&self) -> u64 {
        self.fixed_bytes - self.floor_frames * PAGE_BYTES
    }
}

impl Pool {
    /// A pool for `data`, charging `accountant`. `floor_permille` is the
    /// floor in thousandths of the cap, at least one page.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidArgument`] if the cap cannot hold the frame table and
    /// the floor, or if the accountant cannot grant them.
    pub(crate) fn new(
        data: Arc<Datafile>,
        accountant: Arc<MemoryAccountant>,
        health: Arc<Health>,
        durable_lsn: Arc<AtomicU64>,
        sink: Arc<dyn MetricsSink>,
        floor_permille: u64,
    ) -> Result<Pool> {
        let sizing = Sizing::new(accountant.cap(), floor_permille)?;
        if !accountant.try_charge(sizing.fixed_bytes) {
            return Err(Error::InvalidArgument(
                "memory_cap is too small for the buffer pool",
            ));
        }
        let Sizing {
            slots,
            floor_frames,
            per_shard,
            fixed_bytes,
        } = sizing;
        let shards: Box<[Shard]> = (0..SHARDS)
            .map(|_| Shard {
                map: RwLock::new(PageMap::with_capacity_and_hasher(
                    per_shard,
                    BuildHasherDefault::default(),
                )),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                rereads: AtomicU64::new(0),
            })
            .collect();
        let frames: Box<[Frame]> = (0..slots).map(|_| Frame::empty()).collect();
        let eighth = slots as usize / 8;
        let pool = Pool {
            frames,
            shards,
            hand: AtomicUsize::new(0),
            cleaner_hand: AtomicUsize::new(0),
            growth: Mutex::new(Growth {
                buffers: 0,
                empty: (0..slots).rev().collect(),
                credit: None,
                need: 0,
            }),
            pins: Pins::new(),
            reserve: Reserve::new(RESERVE_FRAMES.min(eighth)),
            ring_frames: RING_FRAMES.min(eighth).max(1),
            floor_frames,
            groups: AtomicU32::new(0),
            fixed_bytes,
            accountant,
            data,
            health,
            durable_lsn,
            sink,
            published: Mutex::new((0, 0, 0)),
            reclaim: std::sync::OnceLock::new(),
            #[cfg(test)]
            after_direct_write: Mutex::new(None),
            #[cfg(test)]
            copy_calls: AtomicU64::new(0),
            #[cfg(test)]
            fail_copy: AtomicU64::new(0),
            #[cfg(test)]
            counts: Counts::default(),
        };
        Ok(pool)
    }

    /// Pages the pool keeps whatever other users reserve.
    pub(crate) fn floor_frames(&self) -> u64 {
        self.floor_frames
    }

    /// Frames that hold a page buffer now.
    pub(crate) fn buffer_frames(&self) -> u64 {
        self.lock_growth().buffers
    }

    fn lock_growth(&self) -> MutexGuard<'_, Growth> {
        self.growth.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn shard(&self, page_no: u64) -> &Shard {
        let h = page_no.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        &self.shards[(h >> 57) as usize % SHARDS]
    }

    /// A latch poisoned by a panic: the page may be half-changed, so the
    /// database becomes unusable.
    fn poisoned(&self) -> Error {
        self.health.fail(Error::Unusable)
    }

    /// Pins page `page_no`, reading it from the data file on a miss.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] after an earlier failure; [`Error::InvalidArgument`]
    /// for a page outside the data file; [`Error::Corruption`] or
    /// [`Error::Io`] if the read fails, which sets the unusable latch;
    /// [`Error::MemoryLimit`] if every frame is pinned or dirty with a page
    /// LSN that is not durable, or if a large commit's frame credit is set
    /// and the pin does not fit beside it (module documentation, Admission).
    pub(crate) fn fetch(&self, page_no: u64) -> Result<PinnedPage<'_>> {
        self.fetch_in(page_no, None)
    }

    /// [`Pool::fetch`], for a bulk read when `ring` is given (module
    /// documentation, Ring): a hit does not raise the page's usage, and a
    /// miss loads the page into the ring at usage 0, reusing the ring's
    /// oldest frame once the ring is full ([`Pool::take_ring_frame`]).
    ///
    /// # Errors
    ///
    /// As [`Pool::fetch`].
    pub(crate) fn fetch_in(&self, page_no: u64, ring: Option<&mut Ring>) -> Result<PinnedPage<'_>> {
        self.health.check()?;
        if page_no >= self.data.reserved_pages() {
            return Err(Error::InvalidArgument("page outside the data file"));
        }
        self.fetch_admitted(page_no, ring, self.ticket()?)
    }

    /// [`Pool::fetch_in`] of a page in the file, for a pin that `ticket`
    /// admits.
    fn fetch_admitted<'a>(
        &'a self,
        page_no: u64,
        ring: Option<&mut Ring>,
        ticket: Ticket<'a>,
    ) -> Result<PinnedPage<'a>> {
        let shard = self.shard(page_no);
        if let Some(frame) = self.pin_mapped_as(&read_map(shard), page_no, ring.is_none()) {
            self.mark_hit(shard, frame);
            shard.hits.fetch_add(1, Ordering::Relaxed);
            super::counters::hit();
            return Ok(PinnedPage {
                pool: self,
                frame,
                stripe: ticket.keep(),
            });
        }
        self.load(shard, page_no, ring, ticket)
    }

    /// The ticket of a pin the calling thread is about to take (module
    /// documentation, Admission): counted on the fast path without a
    /// credit; not counted for the credit's owner; otherwise counted if
    /// admitted, or if one more buffer from the accountant pays for it, a
    /// buffer then put on the free list.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the pin is not admitted and the accountant
    /// gives no buffer.
    fn ticket(&self) -> Result<Ticket<'_>> {
        let stripe = Pins::stripe();
        if let Some(t) = self.admitted_ticket(stripe) {
            return Ok(t);
        }
        let mut g = self.lock_growth();
        // The credit may have been cleared, or pins dropped, since.
        if self.pins.admit(&g, stripe) {
            return Ok(Ticket {
                pins: &self.pins,
                stripe,
            });
        }
        // The buffers and the pins grow by one together: the owner's reach
        // does not change.
        let Some(frame) = self.grow_locked(&mut g) else {
            #[cfg(test)]
            self.counts.refused.fetch_add(1, Ordering::Relaxed);
            return Err(Error::MemoryLimit {
                requested: PAGE_BYTES,
            });
        };
        self.pins.raise(stripe);
        drop(g);
        #[cfg(test)]
        self.counts.admitted.fetch_add(1, Ordering::Relaxed);
        let ticket = Ticket {
            pins: &self.pins,
            stripe,
        };
        self.fill_slot(frame);
        self.reserve.put(&self.frames[frame as usize], frame);
        Ok(ticket)
    }

    /// The ticket of the fast path, of the credit's owner, or of an
    /// admitted pin in `stripe`; `None` if the pin is not admitted.
    fn admitted_ticket(&self, stripe: u32) -> Option<Ticket<'_>> {
        if self.pins.count_unguarded(stripe) {
            return Some(Ticket {
                pins: &self.pins,
                stripe,
            });
        }
        if self.pins.owned() {
            return Some(Ticket {
                pins: &self.pins,
                stripe: NO_STRIPE,
            });
        }
        let g = self.lock_growth();
        let admitted = self.pins.admit(&g, stripe);
        drop(g);
        #[cfg(test)]
        if admitted {
            self.counts.admitted.fetch_add(1, Ordering::Relaxed);
        }
        // Built only if counted: dropping a ticket uncounts its pin.
        if admitted {
            Some(Ticket {
                pins: &self.pins,
                stripe,
            })
        } else {
            None
        }
    }

    /// The ticket of a pin exempt from admission: the integrity check's
    /// and an undo's (under the commit latch, so never beside another
    /// thread's credit) and the checkpoint pass's ([`SYSTEM_PINS`]).
    /// Counted only without a credit.
    fn exempt_ticket(&self) -> Ticket<'_> {
        let stripe = Pins::stripe();
        let counted = self.pins.count_unguarded(stripe);
        Ticket {
            pins: &self.pins,
            stripe: if counted { stripe } else { NO_STRIPE },
        }
    }

    /// Pins the frame that holds `page_no` in `map`, if any, and counts a
    /// use. `map` is borrowed from a held shard latch.
    fn pin_mapped(&self, map: &PageMap, page_no: u64) -> Option<u32> {
        self.pin_mapped_as(map, page_no, true)
    }

    /// [`Pool::pin_mapped`]; counts a use only if `used`.
    fn pin_mapped_as(&self, map: &PageMap, page_no: u64, used: bool) -> Option<u32> {
        let &frame = map.get(&page_no)?;
        let f = &self.frames[frame as usize];
        f.pins.fetch_add(1, Ordering::Acquire);
        let usage = f.usage.load(Ordering::Relaxed);
        if used && usage < MAX_USAGE {
            // A lost update between racing readers only undercounts a use.
            f.usage.store(usage + 1, Ordering::Relaxed);
        }
        Some(frame)
    }

    /// Accounts a hit on the page of pinned frame `frame` of `shard`
    /// (module documentation, Reuse accounting): a hit of the statement
    /// that mapped the page counts in the shard's same-statement re-reads;
    /// any other hit marks the page [`REUSED`]. One read of the thread's
    /// statement mark and one relaxed load on the frame the hit has just
    /// pinned; then a relaxed add, or a store on the page's first reuse:
    /// a hit takes no lock and allocates nothing. Relaxed suffices: the
    /// owner was set under the shard latch this hit pinned through, and the
    /// store happens before the hit's unpin (Release), which eviction's pin
    /// (Acquire) follows before it reads the owner. Only [`REUSED`] is
    /// stored here, so racing hits cannot undo a reuse.
    fn mark_hit(&self, shard: &Shard, frame: u32) {
        let f = &self.frames[frame as usize];
        let owner = f.owner.load(Ordering::Relaxed);
        if owner == REUSED {
            return;
        }
        let statement = counters::statement();
        if statement != counters::NO_STATEMENT && owner == statement {
            shard.rereads.fetch_add(1, Ordering::Relaxed);
        } else {
            f.owner.store(REUSED, Ordering::Relaxed);
        }
    }

    /// Miss path: takes a frame, from `ring` for a bulk read, maps it to
    /// `page_no`, and reads the page under the frame's write latch, so hits
    /// on the same page wait for the read and then see its result. A page
    /// loaded into a ring starts at usage 0, any other at 1.
    fn load<'a>(
        &'a self,
        shard: &Shard,
        page_no: u64,
        ring: Option<&mut Ring>,
        ticket: Ticket<'a>,
    ) -> Result<PinnedPage<'a>> {
        let bulk = ring.is_some();
        let frame = match ring {
            Some(r) => self.take_ring_frame(r)?,
            None => self.take_frame()?,
        };
        let f = &self.frames[frame as usize];
        // Uncontended: the frame is unmapped and pinned only by us.
        let mut buf = f.latch.write().map_err(|_| self.poisoned())?;
        {
            let mut map = write_map(shard);
            if let Some(other) = self.pin_mapped_as(&map, page_no, !bulk) {
                // Another thread loaded the page meanwhile; our frame stays
                // free for the sweep.
                drop(map);
                drop(buf);
                f.unpin();
                self.mark_hit(shard, other);
                shard.hits.fetch_add(1, Ordering::Relaxed);
                super::counters::hit();
                return Ok(PinnedPage {
                    pool: self,
                    frame: other,
                    stripe: ticket.keep(),
                });
            }
            map.insert(page_no, frame);
            f.page.store(page_no, Ordering::Relaxed);
            f.usage.store(u32::from(!bulk), Ordering::Relaxed);
            f.owner.store(counters::statement(), Ordering::Relaxed);
        }
        shard.misses.fetch_add(1, Ordering::Relaxed);
        super::counters::miss();
        if let Err(e) = self.data.read_page(page_no, &mut buf) {
            // `read_page` has set the unusable latch; threads waiting on this
            // frame see it once they get the latch.
            write_map(shard).remove(&page_no);
            f.page.store(NO_PAGE, Ordering::Relaxed);
            f.usage.store(0, Ordering::Relaxed);
            drop(buf);
            f.unpin();
            return Err(e);
        }
        drop(buf);
        Ok(PinnedPage {
            pool: self,
            frame,
            stripe: ticket.keep(),
        })
    }

    /// Pins page `page_no`, newly allocated, without reading it: its frame
    /// holds zeros except page LSN `lsn`, and is dirty; the caller
    /// initialises it. A page that is never written has no valid image on
    /// disk (#13), and a free page being reused has a stale one, so neither
    /// is read.
    ///
    /// The zeros and the page LSN are written under one exclusive latch, so
    /// no checkpoint or eviction can see the frame dirty with page LSN 0
    /// and write it before the group that will hold its image is durable
    /// (TS-09; the page LSN is set "in the same latched write that changes
    /// the page"). A resident frame of a page freed by a commit whose group
    /// is not yet durable would otherwise be overwritten on disk.
    ///
    /// # Errors
    ///
    /// As [`Pool::fetch`], except that no read can fail.
    pub(crate) fn create(&self, page_no: u64, lsn: u64) -> Result<PinnedPage<'_>> {
        self.health.check()?;
        if page_no >= self.data.reserved_pages() {
            return Err(Error::InvalidArgument("page outside the data file"));
        }
        let ticket = self.ticket()?;
        let shard = self.shard(page_no);
        let mapped = self.pin_mapped(&read_map(shard), page_no);
        let pinned = match mapped {
            Some(frame) => PinnedPage {
                pool: self,
                frame,
                stripe: ticket.keep(),
            },
            None => {
                let frame = self.take_frame()?;
                let f = &self.frames[frame as usize];
                let mut map = write_map(shard);
                if let Some(other) = self.pin_mapped(&map, page_no) {
                    drop(map);
                    f.unpin();
                    PinnedPage {
                        pool: self,
                        frame: other,
                        stripe: ticket.keep(),
                    }
                } else {
                    map.insert(page_no, frame);
                    f.page.store(page_no, Ordering::Relaxed);
                    f.usage.store(1, Ordering::Relaxed);
                    f.owner.store(counters::statement(), Ordering::Relaxed);
                    PinnedPage {
                        pool: self,
                        frame,
                        stripe: ticket.keep(),
                    }
                }
            }
        };
        {
            let mut g = pinned.write()?;
            g.fill(0);
            page::set_lsn(&mut g, lsn);
        }
        Ok(pinned)
    }

    /// [`Pool::fetch`] of a page the pool holds: `None`, having read and
    /// counted nothing, when it does not, when the pin is not admitted or
    /// when the database is unusable.
    pub(crate) fn fetch_cached(&self, page_no: u64) -> Option<PinnedPage<'_>> {
        self.health.check().ok()?;
        let ticket = self.admitted_ticket(Pins::stripe())?;
        let shard = self.shard(page_no);
        let frame = self.pin_mapped(&read_map(shard), page_no)?;
        self.mark_hit(shard, frame);
        shard.hits.fetch_add(1, Ordering::Relaxed);
        super::counters::hit();
        Some(PinnedPage {
            pool: self,
            frame,
            stripe: ticket.keep(),
        })
    }

    /// Calls `look` with those of `pages`, at most [`GROUP`], that the pool
    /// holds and whose shared latch is free, all at once. It counts no use
    /// and no request: the reader comes back for each page.
    ///
    /// **Latches.** The pages are pinned first and their latches only tried,
    /// so the caller waits for nothing while it holds one; it must hold none
    /// when it calls, and `look` must take none.
    ///
    /// **Pins.** Everywhere else a thread pins one page at a time, so that a
    /// pool at its floor serves as many threads as it has frames. The pins of
    /// all groups together take at most an eighth of the floor; with that many
    /// groups at work, `look` is not called. PostgreSQL limits the pins a
    /// backend takes ahead of its reads in the same way
    /// (`MaxProportionalPins`, module documentation, Admission).
    pub(crate) fn look_at(
        &self,
        pages: &[u64],
        look: impl FnOnce(&[Option<RwLockReadGuard<'_, Box<[u8]>>>]),
    ) {
        let most = self.floor_frames / (8 * GROUP as u64);
        let _group = Group(&self.groups);
        if u64::from(self.groups.fetch_add(1, Ordering::Relaxed)) >= most {
            return;
        }
        let mut pins: [Option<PinnedPage<'_>>; GROUP] = std::array::from_fn(|_| None);
        for (pin, &page_no) in pins.iter_mut().zip(pages) {
            let Some(ticket) = self.admitted_ticket(Pins::stripe()) else {
                return;
            };
            *pin = self
                .pin_mapped_as(&read_map(self.shard(page_no)), page_no, false)
                .map(|frame| PinnedPage {
                    pool: self,
                    frame,
                    stripe: ticket.keep(),
                });
        }
        let latched: [_; GROUP] =
            std::array::from_fn(|i| pins[i].as_ref()?.frame().latch.try_read().ok());
        look(&latched[..pages.len().min(GROUP)]);
    }

    /// Pins page `page_no` only if the pool holds it, and says whether it
    /// is dirty. Reads nothing and counts no use, so it changes nothing the
    /// clock sweep and the cleaner evict (for the integrity check, the undo
    /// of a failed batch, the bulk build's direct writes and the tests that
    /// observe residency; rmp #163).
    pub(crate) fn resident(&self, page_no: u64) -> Option<(PinnedPage<'_>, bool)> {
        let ticket = self.exempt_ticket();
        let frame = self.pin_mapped_as(&read_map(self.shard(page_no)), page_no, false)?;
        let dirty = self.frames[frame as usize].dirty.load(Ordering::Acquire);
        Some((
            PinnedPage {
                pool: self,
                frame,
                stripe: ticket.keep(),
            },
            dirty,
        ))
    }

    /// Tests only: the clock usage count of the frame that holds page
    /// `page_no`, read without pinning it.
    #[cfg(test)]
    pub(crate) fn usage_of(&self, page_no: u64) -> Option<u32> {
        let map = read_map(self.shard(page_no));
        let &frame = map.get(&page_no)?;
        Some(self.frames[frame as usize].usage.load(Ordering::Relaxed))
    }

    /// Tests only: sets the clock usage count of every resident page to 0
    /// and returns those pages.
    #[cfg(test)]
    pub(crate) fn clear_usage(&self) -> Vec<u64> {
        let mut pages = Vec::new();
        for shard in self.shards.iter() {
            for (&page_no, &frame) in read_map(shard).iter() {
                self.frames[frame as usize]
                    .usage
                    .store(0, Ordering::Relaxed);
                pages.push(page_no);
            }
        }
        pages
    }

    /// Writes `image`, sealed, as page `page_no` straight to the data file
    /// (the bulk build, `super::btree::bulk`). If the pool holds the page,
    /// a frame left by an undone batch, the write happens under that
    /// frame's exclusive latch, and the frame then gets `image` and becomes
    /// clean before the latch is released. Eviction and checkpoints write a
    /// frame only under its shared latch, so no older image the frame held
    /// can reach the data file after `image` (the eviction write path,
    /// [`Pool::flush`], does not even wait for a latched frame).
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] if the frame's latch is poisoned; an I/O error of
    /// the write, which sets the unusable latch.
    pub(crate) fn write_new_page(&self, page_no: u64, image: &[u8]) -> Result<()> {
        let Some((pin, _)) = self.resident(page_no) else {
            return self.data.write_page(page_no, image);
        };
        let mut g = pin.undo_latch()?;
        self.data.write_page(page_no, image)?;
        #[cfg(test)]
        super::wal::TestPoints::run(&self.after_direct_write);
        g.copy_from_slice(image);
        pin.frame().dirty.store(false, Ordering::Release);
        Ok(())
    }

    /// Tests only: the eviction write of page `page_no` if the pool holds
    /// it ([`Pool::flush`]); returns whether the frame is clean afterwards.
    #[cfg(test)]
    pub(crate) fn evict_write(&self, page_no: u64) -> Result<bool> {
        match self.resident(page_no) {
            Some((pin, _)) => self.flush(pin.frame()),
            None => Ok(true),
        }
    }

    /// Writes every dirty frame whose page LSN is durable, waiting for each
    /// frame's latch, and returns the number written. It does not sync the
    /// data file.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`]; an I/O error, which sets the unusable latch.
    pub(crate) fn write_dirty(&self) -> Result<u64> {
        let mut skipped = Vec::new();
        self.checkpoint_pass(None, &mut skipped)
    }

    /// The write loop of a checkpoint (TS-11 step 2). Writes each dirty
    /// frame whose page LSN is durable, waiting for each frame's latch, and
    /// returns the number written. Each dirty frame whose page LSN is not
    /// durable is left in `skipped` as `(page, page LSN)`. With `only`,
    /// just those pages are visited; a page no longer in the pool was
    /// written by eviction.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`]; an I/O error, which sets the unusable latch.
    pub(crate) fn checkpoint_pass(
        &self,
        only: Option<&[(u64, u64)]>,
        skipped: &mut Vec<(u64, u64)>,
    ) -> Result<u64> {
        self.health.check()?;
        skipped.clear();
        let mut written = 0;
        let mut visit = |page_no: u64| -> Result<()> {
            // Pin through the page table, so the frame cannot be evicted
            // or remapped while it is written.
            let ticket = self.exempt_ticket();
            let Some(frame) = self.pin_mapped(&read_map(self.shard(page_no)), page_no) else {
                return Ok(());
            };
            let pinned = PinnedPage {
                pool: self,
                frame,
                stripe: ticket.keep(),
            };
            let f = pinned.frame();
            let buf = f.latch.read().map_err(|_| self.poisoned())?;
            if !f.dirty.load(Ordering::Acquire) {
                return Ok(());
            }
            let lsn = page::lsn(&buf);
            if lsn > self.durable_lsn.load(Ordering::Acquire) {
                skipped.push((page_no, lsn));
                return Ok(());
            }
            let mut copy = [0u8; PAGE_SIZE];
            copy.copy_from_slice(&buf);
            page::seal(&mut copy, page_no);
            self.data.write_page(page_no, &copy)?;
            f.dirty.store(false, Ordering::Release);
            self.sink.counter(FLUSHES, 1);
            written += 1;
            Ok(())
        };
        match only {
            Some(pages) => {
                for &(p, _) in pages {
                    visit(p)?;
                }
            }
            None => {
                for f in &self.frames[..] {
                    let page_no = f.page.load(Ordering::Relaxed);
                    if page_no != NO_PAGE && f.dirty.load(Ordering::Acquire) {
                        visit(page_no)?;
                    }
                }
            }
        }
        Ok(written)
    }

    /// Returns a frame pinned once by the caller, unmapped, with a buffer:
    /// a new buffer if the accountant allows, else the clock's victim,
    /// clean or dirty with a durable page LSN, as in PostgreSQL's sweep.
    /// (Clean frames first applies only to reservations, [`Pool::reserve`]:
    /// on the miss path it would keep dirty frames until a checkpoint.)
    ///
    /// A frame of the cleaner's free list comes before both: it holds no
    /// page, so taking it evicts nothing now.
    fn take_frame(&self) -> Result<u32> {
        if let Some(frame) = self.reserve.take(&self.frames) {
            #[cfg(test)]
            self.counts.free_takes.fetch_add(1, Ordering::Relaxed);
            return Ok(frame);
        }
        if let Some(frame) = self.grow() {
            return Ok(frame);
        }
        #[cfg(test)]
        self.counts.sweeps.fetch_add(1, Ordering::Relaxed);
        if let Some(frame) = self.sweep(true)? {
            return Ok(frame);
        }
        if let Some(frame) = self.reserve.take(&self.frames) {
            return Ok(frame);
        }
        if let Some(frame) = self.grow_from_credit() {
            return Ok(frame);
        }
        Err(Error::MemoryLimit {
            requested: PAGE_BYTES,
        })
    }

    /// Sets `r` as the frame credit of the calling thread, which may need
    /// `frames` frames at once (rmp #135, #137). While it is set:
    ///
    /// - a miss of that thread that finds no free frame, no memory and no
    ///   victim grows a frame from the credit;
    /// - a pin by any other thread is admitted only if the owner still
    ///   reaches `frames` + [`SYSTEM_PINS`] frames beside it, and a
    ///   reservation of another user frees a buffer only under the same
    ///   condition (module documentation, Admission).
    ///
    /// Pins other threads took before the call count from the start: if
    /// they leave the owner short, the shortfall is first reserved from the
    /// accountant into the credit; else the call waits, about one second at
    /// most ([`ACTIVATION_POLLS`]), for them to go, while new pins are
    /// refused. PostgreSQL's `LockBufferForCleanup` waits the same way for
    /// the other pins on a buffer (R-PG @ `71e406c`
    /// `src/backend/storage/buffer/bufmgr.c:6722`).
    ///
    /// PostgreSQL pins and locks every buffer a WAL-logged action needs
    /// before its critical section, in which any error is a PANIC (R-PG @
    /// `71e406c` `src/backend/access/transam/README:438-446`); a large
    /// commit's apply runs after its commit point, so its frames are
    /// reserved before it the same way.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the owner is still short when the wait
    /// ends; the credit is then cleared and `r` released.
    pub(crate) fn set_frame_credit(&self, r: Reservation, frames: u64) -> Result<()> {
        let mut g = self.lock_growth();
        g.credit = Some(r);
        g.need = frames + SYSTEM_PINS;
        self.pins.arm();
        let mut polls = 0;
        loop {
            let pinned = self.pins.sum();
            if g.covers(pinned) {
                return Ok(());
            }
            let short = (g.need + pinned - g.buffers - g.credit_pages()) * PAGE_BYTES;
            if let Some(extra) = self.accountant.try_reserve(short) {
                g.credit.as_mut().expect("set above").absorb(extra);
                debug_assert!(g.covers(pinned));
                return Ok(());
            }
            if polls == ACTIVATION_POLLS {
                Self::clear_credit(&self.pins, &mut g);
                return Err(Error::MemoryLimit { requested: short });
            }
            polls += 1;
            drop(g);
            #[cfg(test)]
            self.counts.activation_waits.fetch_add(1, Ordering::Relaxed);
            crate::sync::thread::pause(ACTIVATION_PAUSE);
            g = self.lock_growth();
        }
    }

    /// Clears the frame credit ([`Pool::set_frame_credit`]): the frames
    /// grown from it become ordinary frames, charged to the accountant as
    /// any other, and its remaining bytes are released.
    pub(crate) fn clear_frame_credit(&self) {
        Self::clear_credit(&self.pins, &mut self.lock_growth());
    }

    fn clear_credit(pins: &Pins, g: &mut Growth) {
        pins.disarm();
        g.credit = None;
        g.need = 0;
    }

    /// Gives an empty slot a buffer charged to the calling thread's frame
    /// credit, if it owns one with a page left ([`Pool::set_frame_credit`]).
    fn grow_from_credit(&self) -> Option<u32> {
        if !self.pins.owned() {
            return None;
        }
        let mut g = self.lock_growth();
        if g.credit_pages() == 0 {
            return None;
        }
        let &frame = g.empty.last()?;
        let page = g.credit.as_mut().expect("checked above").split(PAGE_BYTES);
        // The page's bytes stay charged: they are the buffer's now, given
        // back by `shrink_one` as any other buffer's.
        page.into_charge();
        g.empty.pop();
        g.buffers += 1;
        drop(g);
        #[cfg(test)]
        self.counts.credit_grows.fetch_add(1, Ordering::Relaxed);
        self.fill_slot(frame);
        Some(frame)
    }

    /// Frames of a bulk read's ring: [`RING_FRAMES`], at most an eighth of
    /// the slots, at least one.
    pub(crate) fn ring_frames(&self) -> usize {
        self.ring_frames
    }

    /// Whether a bulk read of about `pages` pages goes through a ring:
    /// only when it is larger than a quarter of the pages the cap could
    /// hold (the frame table's slots); a smaller one reads through the
    /// pool, its pages kept for later statements. PostgreSQL's `initscan`
    /// takes its bulk-read ring only for a relation larger than a quarter
    /// of shared buffers (R-PG @ `e4c395d`
    /// `src/backend/access/heap/heapam.c:401, 430`; rmp #229).
    pub(crate) fn ring_for(&self, pages: u64) -> bool {
        pages > self.slots() / 4
    }

    /// The pages the cap could hold: the frame table's slots.
    pub(crate) fn slots(&self) -> u64 {
        self.frames.len() as u64
    }

    /// The frame for a bulk read's miss (module documentation, Ring),
    /// pinned once by the caller and unmapped. Until the ring is full, a
    /// frame from [`Pool::take_frame`] joins it. Then its oldest frame is
    /// reused if it is unpinned, at usage 0 (no other reader touched it
    /// since) and detachable: clean, or dirty with a durable page LSN, in
    /// which case it is written first ([`Pool::detach`]). Otherwise that
    /// frame leaves the ring, and a frame from [`Pool::take_frame`] takes
    /// its place, as PostgreSQL replaces a rejected ring buffer
    /// (`GetBufferFromRing`, `StrategyRejectBuffer`, R-PG @ `71e406c`
    /// `src/backend/storage/buffer/freelist.c:625-700, 751-770`).
    fn take_ring_frame(&self, ring: &mut Ring) -> Result<u32> {
        if ring.frames.len() >= self.ring_frames {
            let i = ring.frames[ring.next];
            let frame = if self.reuse(i)? {
                #[cfg(test)]
                self.counts.ring_reuses.fetch_add(1, Ordering::Relaxed);
                i
            } else {
                #[cfg(test)]
                self.counts.ring_drops.fetch_add(1, Ordering::Relaxed);
                let frame = self.take_frame()?;
                ring.frames[ring.next] = frame;
                frame
            };
            ring.next = (ring.next + 1) % ring.frames.len();
            return Ok(frame);
        }
        let frame = self.take_frame()?;
        ring.frames.push(frame);
        Ok(frame)
    }

    /// Claims ring frame `i` for reuse, as the sweep claims a victim:
    /// pinned once by the caller and detached. Returns whether it did. A
    /// frame that is pinned, on the free list, without a buffer or used by
    /// another reader is not claimed.
    fn reuse(&self, i: u32) -> Result<bool> {
        let f = &self.frames[i as usize];
        if f.usage.load(Ordering::Relaxed) != 0
            || f.pins
                .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
        {
            return Ok(false);
        }
        // A reader pins before it counts its use; ours is now the only pin,
        // so a use that is not seen here comes after a pin that `detach`
        // sees under the shard latch.
        if f.usage.load(Ordering::Relaxed) != 0 {
            f.unpin();
            return Ok(false);
        }
        match self.detach_as(f, true) {
            Ok(true) => Ok(true),
            Ok(false) => {
                f.unpin();
                Ok(false)
            }
            Err(e) => {
                f.unpin();
                Err(e)
            }
        }
    }

    /// Frames on the cleaner's free list.
    pub(crate) fn free_frames(&self) -> usize {
        self.reserve.len()
    }

    /// Wakes sent to the cleaner so far (tests).
    #[cfg(test)]
    pub(crate) fn cleaner_wakes(&self) -> u64 {
        self.reserve
            .wakes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The cleaner's target for its free list, as its last round set it.
    #[cfg(test)]
    pub(crate) fn reserve_target(&self) -> usize {
        self.reserve.target.load(Ordering::Relaxed)
    }

    /// The cleaner thread's loop (module documentation, Cleaner): a round
    /// ([`Pool::clean`]) at each wake and at least every
    /// [`CLEANER_PERIOD`], until [`Pool::stop_cleaner`]. An error of a
    /// round sets the unusable latch, as any failed write does (TS-12);
    /// the thread then only waits for the stop.
    pub(crate) fn run_cleaner(&self) {
        while self.reserve.wait(self.health.is_unusable()) {
            if self.health.is_unusable() {
                continue;
            }
            if let Err(e) = self.clean() {
                let e = self.health.fail(e);
                tracing::error!(
                    target: "lpg::background",
                    thread = "lpg-cleaner",
                    error = %e,
                    unusable = true,
                    "a round of the buffer cleaner failed"
                );
            }
        }
    }

    /// Stops [`Pool::run_cleaner`].
    pub(crate) fn stop_cleaner(&self) {
        self.reserve.stop();
    }

    /// Wakes the cleaner for a round (tests).
    #[cfg(test)]
    pub(crate) fn wake_cleaner(&self) {
        self.reserve.wake();
    }

    /// Frames the pool can still add without evicting: empty slots that
    /// the floor or the accountant would give a buffer.
    fn headroom(&self) -> usize {
        let g = self.lock_growth();
        let below_floor = self.floor_frames.saturating_sub(g.buffers);
        let spare = self.accountant.cap().saturating_sub(self.accountant.used()) / PAGE_BYTES;
        g.empty
            .len()
            .min(usize::try_from(below_floor + spare).unwrap_or(usize::MAX))
    }

    /// One round of the cleaner: fills the free list up to its target by
    /// its own clock hand, unless the pool can still grow (module
    /// documentation, Cleaner). As the sweep, it lowers the usage
    /// of each unpinned frame it passes, and takes an unpinned frame at
    /// usage 0, writing it first if it is dirty with a durable page LSN; a
    /// frame whose page LSN is not durable stays (WAL before data, TS-08).
    /// A round ends after one turn of the hand without a change of state.
    /// Returns the frames it put on the free list.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] for a poisoned latch; an I/O error of a write,
    /// which sets the unusable latch.
    pub(crate) fn clean(&self) -> Result<usize> {
        #[cfg(test)]
        self.counts.rounds.fetch_add(1, Ordering::Relaxed);
        let eighth = usize::try_from(self.lock_growth().buffers / 8).unwrap_or(usize::MAX);
        let target = self.reserve.max.min(eighth);
        self.reserve.target.store(target, Ordering::Relaxed);
        let need = target.saturating_sub(self.reserve.len());
        // While the pool can grow, misses take new buffers; a frame freed
        // now would drop a cached page and leave memory unused.
        if need == 0 || self.headroom() > 0 {
            return Ok(0);
        }
        let n = self.frames.len();
        let mut freed = 0;
        let mut idle = 0;
        while freed < need && idle < n {
            let i = self.cleaner_hand.fetch_add(1, Ordering::Relaxed) % n;
            let f = &self.frames[i];
            if f.pins.load(Ordering::Relaxed) != 0 {
                idle += 1;
                continue;
            }
            let usage = f.usage.load(Ordering::Relaxed);
            if usage > 0 {
                f.usage.store(usage - 1, Ordering::Relaxed);
                idle = 0;
                continue;
            }
            if f.pins
                .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                idle += 1;
                continue;
            }
            #[cfg(test)]
            let dirty = f.dirty.load(Ordering::Acquire);
            match self.detach(f) {
                Ok(true) => {
                    #[cfg(test)]
                    {
                        self.counts.cleaned.fetch_add(1, Ordering::Relaxed);
                        if dirty {
                            self.counts.cleaner_writes.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    self.reserve.put(f, i as u32);
                    freed += 1;
                    idle = 0;
                }
                Ok(false) => {
                    f.unpin();
                    idle += 1;
                }
                Err(e) => {
                    f.unpin();
                    return Err(e);
                }
            }
        }
        Ok(freed)
    }

    /// Gives an empty slot a buffer if the floor or the accountant covers
    /// it.
    fn grow(&self) -> Option<u32> {
        let frame = self.grow_locked(&mut self.lock_growth())?;
        self.fill_slot(frame);
        Some(frame)
    }

    /// Takes an empty slot for a buffer the floor or the accountant
    /// covers, with `g` the growth state under its mutex; the caller fills
    /// it ([`Pool::fill_slot`]).
    fn grow_locked(&self, g: &mut Growth) -> Option<u32> {
        let &frame = g.empty.last()?;
        if g.buffers >= self.floor_frames && !self.accountant.try_charge(PAGE_BYTES) {
            return None;
        }
        g.empty.pop();
        g.buffers += 1;
        Some(frame)
    }

    /// Gives the empty slot `frame`, just taken from the list of empty
    /// slots, its buffer, pinned once by the caller.
    fn fill_slot(&self, frame: u32) {
        let f = &self.frames[frame as usize];
        // The slot is ours alone: unmapped, and its pin count is `EMPTY`.
        let buf = slot_buffer(|| vec![0u8; PAGE_SIZE].into_boxed_slice());
        *f.latch.write().unwrap_or_else(PoisonError::into_inner) = buf;
        f.pins.store(1, Ordering::Release);
    }

    /// One clock sweep. Returns a victim pinned by the caller and detached
    /// from the page table, or `None` once a full turn of the clock finds no
    /// candidate.
    fn sweep(&self, allow_dirty: bool) -> Result<Option<u32>> {
        let n = self.frames.len();
        // Frames passed without a change of state; a usage decrement resets
        // it, as in PostgreSQL's `trycounter`.
        let mut idle = 0;
        while idle < n {
            let i = self.hand.fetch_add(1, Ordering::Relaxed) % n;
            let f = &self.frames[i];
            // A pinned frame, or an empty slot (`EMPTY`).
            if f.pins.load(Ordering::Relaxed) != 0 {
                idle += 1;
                continue;
            }
            let usage = f.usage.load(Ordering::Relaxed);
            if usage > 0 {
                f.usage.store(usage - 1, Ordering::Relaxed);
                idle = 0;
                continue;
            }
            if (!allow_dirty && f.dirty.load(Ordering::Acquire))
                || f.pins
                    .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_err()
            {
                idle += 1;
                continue;
            }
            match self.detach(f) {
                Ok(true) => return Ok(Some(i as u32)),
                Ok(false) => {
                    f.unpin();
                    idle += 1;
                }
                Err(e) => {
                    f.unpin();
                    return Err(e);
                }
            }
        }
        Ok(None)
    }

    /// Writes the pinned frame `f` if it is dirty and its page LSN is
    /// durable, then removes it from the page table if nobody else pinned or
    /// dirtied it meanwhile. Returns whether the frame is now free.
    fn detach(&self, f: &Frame) -> Result<bool> {
        self.detach_as(f, false)
    }

    /// [`Pool::detach`], for a bulk read's reuse of its own ring frame
    /// when `ring`: counted in `page_cache.ring_reuses`, not as an
    /// eviction (rmp #229; PostgreSQL counts a strategy ring's reuse as
    /// `IOOP_REUSE`, apart from `IOOP_EVICT`, R-PG @ `e4c395d`
    /// `src/backend/storage/buffer/bufmgr.c:2650-2665`).
    fn detach_as(&self, f: &Frame, ring: bool) -> Result<bool> {
        if f.dirty.load(Ordering::Acquire) && !self.flush(f)? {
            return Ok(false);
        }
        let page_no = f.page.load(Ordering::Relaxed);
        if page_no == NO_PAGE {
            return Ok(true);
        }
        let mut map = write_map(self.shard(page_no));
        // Pins are taken only under the shard latch, which we hold: if ours
        // is the only one, no reader can reach the frame any more.
        if f.pins.load(Ordering::Acquire) != 1 || f.dirty.load(Ordering::Acquire) {
            return Ok(false);
        }
        map.remove(&page_no);
        f.page.store(NO_PAGE, Ordering::Relaxed);
        drop(map);
        if ring {
            self.sink.counter(RING_REUSES, 1);
            return Ok(true);
        }
        self.sink.counter(EVICTIONS, 1);
        let reused = f.owner.load(Ordering::Relaxed) == REUSED;
        self.sink.counter(
            if reused {
                EVICTED_REUSED
            } else {
                EVICTED_UNUSED
            },
            1,
        );
        Ok(true)
    }

    /// Writes a dirty frame if its page LSN is durable (TS-08). Returns
    /// whether the frame is clean afterwards.
    fn flush(&self, f: &Frame) -> Result<bool> {
        // A conditional latch, as PostgreSQL's `GetVictimBuffer`
        // (`BufferLockConditional`, R-PG `bufmgr.c`): a frame latched by a
        // writer is not a good victim, and waiting for it buys nothing.
        let buf = match f.latch.try_read() {
            Ok(buf) => buf,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => return Err(self.poisoned()),
        };
        if !f.dirty.load(Ordering::Acquire) {
            return Ok(true);
        }
        // Acquire pairs with the WAL writer's Release store of the durable
        // LSN after its `sync_data`.
        if page::lsn(&buf) > self.durable_lsn.load(Ordering::Acquire) {
            return Ok(false);
        }
        // Seal a copy, as PostgreSQL's `PageSetChecksumCopy`: readers keep
        // the frame under the shared latch while it is written.
        let page_no = f.page.load(Ordering::Relaxed);
        let mut copy = [0u8; PAGE_SIZE];
        copy.copy_from_slice(&buf);
        page::seal(&mut copy, page_no);
        self.data.write_page(page_no, &copy)?;
        f.dirty.store(false, Ordering::Release);
        self.sink.counter(FLUSHES, 1);
        Ok(true)
    }

    /// The database's metrics sink: spill files report their bytes to it
    /// ([`super::spill`]).
    pub(crate) fn sink(&self) -> &Arc<dyn MetricsSink> {
        &self.sink
    }

    /// Reserves `bytes` for another user of the memory cap (TS-08). When
    /// the accountant refuses, the pool frees frames, clean ones first, then
    /// dirty ones whose page LSN is durable, down to its floor; then the
    /// reclaim function frees what it can. A request that the free bytes
    /// and the buffers above the floor cannot cover evicts no frame.
    ///
    /// # Errors
    ///
    /// [`Error::MemoryLimit`] if the bytes do not fit even then;
    /// [`Error::Unusable`]; an I/O error while writing a victim.
    pub(crate) fn reserve(&self, bytes: u64) -> Result<Reservation> {
        self.health.check()?;
        #[cfg(test)]
        if self.accountant.cranky_refuses(bytes) {
            return Err(Error::MemoryLimit { requested: bytes });
        }
        loop {
            if let Some(r) = self.accountant.try_reserve(bytes) {
                return Ok(r);
            }
            // PERF (rmp #244): a request that the free bytes and every
            // buffer above the floor cannot cover fails without evicting.
            // Shrinking first emptied the pool of pages for a reservation
            // that failed anyway: all 136 unused evictions of the reduced
            // traversal benchmark. SQLite's page cache refuses a new page
            // before it recycles one when the cache is nearly full
            // (R-SQLITE @ `1e167bc` `src/pcache1.c:913-923`, step 3 before
            // step 4). The reclaim, which drops no page, still runs first,
            // since what it frees is unknown here.
            let shrunk = self.could_fit(bytes) && self.shrink_one(true)?;
            if !shrunk && !self.reclaim.get().is_some_and(|f| f()) {
                return Err(Error::MemoryLimit { requested: bytes });
            }
        }
    }

    /// Whether `bytes` could fit in the cap if the pool gave back every
    /// buffer above its floor: an upper bound of what [`Pool::shrink_one`]
    /// can free, since pinned frames and a frame credit keep some. Bytes
    /// other users release meanwhile are seen by the next call.
    pub(crate) fn could_fit(&self, bytes: u64) -> bool {
        let above_floor = self.lock_growth().buffers.saturating_sub(self.floor_frames);
        let free = self.accountant.cap().saturating_sub(self.accountant.used());
        free.saturating_add(above_floor.saturating_mul(PAGE_BYTES)) >= bytes
    }

    /// Sets the function [`Pool::reserve`] calls when no frame can be
    /// freed; it must not reserve, and runs on the reserving thread.
    pub(crate) fn set_reclaim(&self, f: Reclaim) {
        let _ = self.reclaim.set(f);
    }

    /// Reserves one page for a page copy of a commit's apply step (TS-16
    /// step 6, TS-08 "Page copies"). When the accountant refuses, one frame
    /// is freed by the clock sweep of the miss path ([`Pool::take_frame`]),
    /// which takes the first unpinned frame at usage 0, clean or dirty with a
    /// durable page LSN, as PostgreSQL's `StrategyGetBuffer` does (R-PG
    /// `src/backend/storage/buffer/freelist.c:184-300`).
    ///
    /// [`Pool::reserve`]'s clean-only pass is not used: a copy is one page,
    /// like a miss, and on a pool of mostly dirty frames that pass ages and
    /// visits the whole frame table before it gives up. Measured before
    /// this method existed (laboratory report, #15 "Open point 5"): 80.6 %
    /// of the put samples at 10 % cache were in that sweep, and puts took
    /// +382 to +405 % against task #14.
    ///
    /// # Errors
    ///
    /// As [`Pool::reserve`].
    pub(crate) fn reserve_page_copy(&self) -> Result<Reservation> {
        self.health.check()?;
        #[cfg(test)]
        {
            let n = self.copy_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n == self.fail_copy.load(Ordering::SeqCst)
                || self.accountant.cranky_refuses(PAGE_BYTES)
            {
                return Err(Error::MemoryLimit {
                    requested: PAGE_BYTES,
                });
            }
        }
        loop {
            if let Some(r) = self.accountant.try_reserve(PAGE_BYTES) {
                return Ok(r);
            }
            if !self.shrink_one(false)? {
                return Err(Error::MemoryLimit {
                    requested: PAGE_BYTES,
                });
            }
        }
    }

    /// Frees one frame's buffer if the pool is above its floor and a victim
    /// exists. Returns whether it did. With `clean_first`, a sweep that
    /// takes only clean frames runs before one that also takes dirty frames
    /// whose page LSN is durable (TS-08 order for reservations); without
    /// it, only the second sweep runs, as on the miss path.
    fn shrink_one(&self, clean_first: bool) -> Result<bool> {
        // The victim's pin, taken by the sweep, passes admission like any
        // other while a frame credit is set (module documentation,
        // Admission).
        let Some(_ticket) = self.admitted_ticket(Pins::stripe()) else {
            return Ok(false);
        };
        if self.lock_growth().keeps(self.floor_frames, &self.pins) {
            return Ok(false);
        }
        // A free frame holds no page: giving its buffer back evicts nothing.
        let mut victim = self.reserve.take(&self.frames);
        let passes: &[bool] = if clean_first { &[false, true] } else { &[true] };
        for &allow_dirty in passes {
            if victim.is_some() {
                break;
            }
            victim = self.sweep(allow_dirty)?;
        }
        let Some(frame) = victim else {
            return Ok(false);
        };
        let f = &self.frames[frame as usize];
        {
            let mut g = self.lock_growth();
            if g.keeps(self.floor_frames, &self.pins) {
                drop(g);
                f.unpin(); // stays a free frame with a buffer
                return Ok(false);
            }
            g.buffers -= 1;
        }
        let old = std::mem::take(&mut *f.latch.write().unwrap_or_else(PoisonError::into_inner));
        slot_buffer(|| drop(old));
        f.usage.store(0, Ordering::Relaxed);
        // From our single pin straight to `EMPTY`: no sweep can claim it.
        f.pins.store(EMPTY, Ordering::Release);
        self.lock_growth().empty.push(frame);
        self.accountant.release(PAGE_BYTES);
        Ok(true)
    }

    /// Sends the hits, misses and same-statement re-reads counted since the
    /// last call to the metrics sink. The accounted bytes are published by the accountant on every
    /// change ([`MemoryAccountant`]).
    pub(crate) fn publish_metrics(&self) {
        let (hits, misses, rereads) = self.shards.iter().fold((0, 0, 0), |(h, m, r), s| {
            (
                h + s.hits.load(Ordering::Relaxed),
                m + s.misses.load(Ordering::Relaxed),
                r + s.rereads.load(Ordering::Relaxed),
            )
        });
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.sink.counter(HITS, hits - published.0);
        self.sink.counter(PAGE_FAULTS, misses - published.1);
        self.sink
            .counter(REREADS_SAME_STATEMENT, rereads - published.2);
        *published = (hits, misses, rereads);
    }

    /// Tests only: the page reads through [`Pool::fetch`] so far, hits and
    /// misses.
    #[cfg(test)]
    pub(crate) fn fetches(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.hits.load(Ordering::Relaxed) + s.misses.load(Ordering::Relaxed))
            .sum()
    }

    /// Tests only: the hits, the misses and the same-statement re-reads so
    /// far (`page_cache.hits`, `page_cache.page_faults` and
    /// `page_cache.rereads_same_statement` before publication).
    #[cfg(all(test, feature = "bench"))]
    pub(crate) fn reuse_counts(&self) -> (u64, u64, u64) {
        self.shards.iter().fold((0, 0, 0), |(h, m, r), s| {
            (
                h + s.hits.load(Ordering::Relaxed),
                m + s.misses.load(Ordering::Relaxed),
                r + s.rereads.load(Ordering::Relaxed),
            )
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let buffers = self.lock_growth().buffers;
        let charged = buffers.saturating_sub(self.floor_frames) * PAGE_BYTES;
        self.accountant.release(self.fixed_bytes + charged);
    }
}

fn read_map(shard: &Shard) -> RwLockReadGuard<'_, PageMap> {
    // A panic cannot leave the map half-updated: its operations are single
    // calls that either complete or abort the process on allocation failure.
    shard.map.read().unwrap_or_else(PoisonError::into_inner)
}

fn write_map(shard: &Shard) -> RwLockWriteGuard<'_, PageMap> {
    shard.map.write().unwrap_or_else(PoisonError::into_inner)
}

impl PinnedPage<'_> {
    fn frame(&self) -> &Frame {
        &self.pool.frames[self.frame as usize]
    }

    /// Takes the shared latch.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] if the database became unusable, for example
    /// because the read that loaded this page failed.
    pub(crate) fn read(&self) -> Result<RwLockReadGuard<'_, Box<[u8]>>> {
        let guard = self
            .frame()
            .latch
            .read()
            .map_err(|_| self.pool.poisoned())?;
        self.pool.health.check()?;
        Ok(guard)
    }

    /// Takes the exclusive latch and marks the page dirty. The writer sets
    /// the page LSN of its change; the checksum is set when the page is
    /// written.
    ///
    /// # Errors
    ///
    /// As [`PinnedPage::read`].
    pub(crate) fn write(&self) -> Result<RwLockWriteGuard<'_, Box<[u8]>>> {
        let guard = self
            .frame()
            .latch
            .write()
            .map_err(|_| self.pool.poisoned())?;
        self.pool.health.check()?;
        self.frame().dirty.store(true, Ordering::Release);
        Ok(guard)
    }
}

impl<'a> PinnedPage<'a> {
    /// Unpins this page, then pins page `page_no` as [`Pool::fetch_in`]
    /// does, under the admission of the pin just ended: a walk from page to
    /// page is admitted once and counts as one pin all along (module
    /// documentation, Admission). The count still bounds the frames pinned,
    /// since the first unpin comes before the second pin.
    ///
    /// PERF (rmp #670): a descent uncounted and counted its pin again on
    /// every level, two atomic updates each. PostgreSQL's
    /// `ReleaseAndReadBuffer` joins the two steps for its B-tree descent
    /// (R-PG @ `9d8a5ab` `src/backend/storage/buffer/bufmgr.c:3225-3271`).
    ///
    /// # Errors
    ///
    /// As [`Pool::fetch`], but for the admission.
    pub(crate) fn release_and_fetch(
        mut self,
        page_no: u64,
        ring: Option<&mut Ring>,
    ) -> Result<PinnedPage<'a>> {
        let pool = self.pool;
        // Dropping `self` unpins the frame and leaves the count to `ticket`.
        let ticket = Ticket {
            pins: &pool.pins,
            stripe: std::mem::replace(&mut self.stripe, NO_STRIPE),
        };
        drop(self);
        pool.health.check()?;
        if page_no >= pool.data.reserved_pages() {
            return Err(Error::InvalidArgument("page outside the data file"));
        }
        pool.fetch_admitted(page_no, ring, ticket)
    }
}

impl PinnedPage<'_> {
    /// The exclusive latch, without the unusable check: the undo of a
    /// failed batch restores its pages before it reports the failure
    /// (TS-16 step 6), also when the failure set the unusable latch.
    fn undo_latch(&self) -> Result<RwLockWriteGuard<'_, Box<[u8]>>> {
        self.frame().latch.write().map_err(|_| self.pool.poisoned())
    }

    /// Takes the exclusive latch and marks the page dirty, as
    /// [`PinnedPage::write`], and returns whether the page was dirty before,
    /// so that an undo can restore that state.
    ///
    /// # Errors
    ///
    /// As [`PinnedPage::write`].
    pub(crate) fn write_noting_dirty(&self) -> Result<(RwLockWriteGuard<'_, Box<[u8]>>, bool)> {
        let guard = self.undo_latch()?;
        self.pool.health.check()?;
        let was = self.frame().dirty.swap(true, Ordering::AcqRel);
        Ok((guard, was))
    }

    /// Undo of a failed batch: writes `image` back into the frame, with its
    /// dirty state `dirty` from before the batch. A frame that was clean
    /// holds the image on disk again, so it becomes clean. Works on an
    /// unusable database: nothing writes a page of an unusable database.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] if the latch is poisoned.
    pub(crate) fn undo_restore(&self, image: &[u8], dirty: bool) -> Result<()> {
        let mut g = self.undo_latch()?;
        g.copy_from_slice(image);
        self.frame().dirty.store(dirty, Ordering::Release);
        Ok(())
    }

    /// Undo of a failed batch for a page it took that was free before it,
    /// in the pool or not, and that is free again after the undo (TS-16 step 6 undo,
    /// item 3). A reader may have followed a link the batch wrote to this
    /// page, so the page must stay readable with the image the batch left in
    /// the frame until the reuse fence is lifted. The image on disk cannot
    /// serve: it is a reserve page never written, which fails its checksum,
    /// or an older image of a free page.
    ///
    /// The image is therefore made to reach the data file before the frame
    /// can be freed, under the WAL-before-data rule (TS-09) for `lsn`, the
    /// durable LSN at which every commit that freed the page is durable
    /// ([`super::wal::OpenGroup::joined_durable_lsn`]):
    ///
    /// - if `lsn` is durable, the image is written now and the frame becomes
    ///   clean, its page LSN unchanged;
    /// - otherwise the frame becomes dirty with page LSN `lsn`, so eviction
    ///   and checkpoints write it once that commit is durable. The page LSN
    ///   it had before the batch is on disk and so at most the durable LSN:
    ///   `lsn` is not below it.
    ///
    /// On an unusable database nothing is written (TS-12) and the frame
    /// becomes clean; no read can reach it.
    ///
    /// # Errors
    ///
    /// [`Error::Unusable`] if the latch is poisoned; [`Error::Io`] if the
    /// write fails, which sets the unusable latch.
    pub(crate) fn undo_keep(&self, lsn: u64) -> Result<()> {
        let mut g = self.undo_latch()?;
        let f = self.frame();
        if self.pool.health.is_unusable() {
            f.dirty.store(false, Ordering::Release);
            return Ok(());
        }
        if lsn <= self.pool.durable_lsn.load(Ordering::Acquire) {
            let page_no = f.page.load(Ordering::Relaxed);
            let mut copy = [0u8; PAGE_SIZE];
            copy.copy_from_slice(&g);
            page::seal(&mut copy, page_no);
            self.pool.data.write_page(page_no, &copy)?;
            f.dirty.store(false, Ordering::Release);
            self.pool.sink.counter(FLUSHES, 1);
        } else {
            page::set_lsn(&mut g, lsn);
            f.dirty.store(true, Ordering::Release);
        }
        Ok(())
    }
}

impl Drop for PinnedPage<'_> {
    fn drop(&mut self) {
        self.frame().unpin();
        // After the unpin: the count bounds the frames pinned (`Pins`).
        self.pool.pins.lower(self.stripe);
    }
}

#[cfg(test)]
mod tests;
