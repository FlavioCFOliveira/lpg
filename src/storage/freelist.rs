//! Free space (TS-05): the persisted free list and the reader registry
//! that decides when a freed page may be reused.
//!
//! **Persisted list.** A FIFO chain of trunk pages. Page 0 holds the head
//! and tail trunks and the number of listed pages ([`Cursors`],
//! [`super::datafile::Header`]). Each trunk holds free page numbers and the
//! next trunk, as SQLite's free-list trunks (R-SQLITE `src/btreeInt.h:206-215`).
//! Trunk layout after the page header, integers little-endian:
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 24 | 8 | next trunk (0: last) |
//! | 32 | 4 | entries in this trunk |
//! | 36 | 4 | entries already taken (non-zero only in the head trunk) |
//! | 40 | 8 | `max_batch`: the newest write batch that listed a page here |
//! | 48 | 8 × [`TRUNK_CAP`] | free page numbers |
//!
//! The list is a queue: a freed page is appended to the tail trunk, and
//! allocation takes from the head trunk. SQLite instead pushes and pops at
//! the first trunk, and turns a freed page into a new trunk at once
//! (`freePage2`, `src/btree.c`). Here a freed page may still be in a
//! reader's hands, so it never becomes a trunk: a new tail trunk is a page
//! of the reserve. Pages are freed in batch order, so `max_batch` never
//! decreases along the chain, and the pages the reuse rule allows are a
//! prefix of the queue: allocation needs no search.
//!
//! **No set in memory** (TS-05, design D5). The list's memory is its
//! [`Cursors`], the free-list fields of page 0. Allocation reads the head
//! trunk and freeing the tail trunk, through the pool; open reads only
//! those two ([`FreeList::load`]). LMDB likewise keeps its free pages on
//! disk, in a tree keyed by the freeing transaction, and reads only records
//! older than its oldest reader (R-LMDB @ `ba47717`
//! `libraries/liblmdb/mdb.c:2651-2665, 2808-2830`); redb keeps a table of
//! the pages each transaction freed and drains it in key order up to its
//! oldest reader (R-REDB @ `2007711` `docs/design.md:15, 390-394`,
//! `src/transactions.rs:2311-2375`).
//!
//! **Reuse** (TS-05). A page freed by the write batch numbered `c` enters
//! the persisted list in that batch, and may be reused once every tree read
//! operation registered in [`Readers`] has registered a value of at least
//! `c`. The rule is applied per trunk: the head trunk's pages are reusable
//! when its `max_batch` is at most the lowest registered value, so at most
//! one trunk waits longer than a per-page rule would make it. Snapshots do
//! not take part: a transaction holds no page number between two tree read
//! operations and no old version refers to a freed page, so snapshots bound
//! garbage collection only, through their own registry of this kind (TS-05
//! Reuse, TS-14 Snapshot registry). Batch numbers persist across opens: the
//! first batch after an open is numbered one above the tail trunk's
//! `max_batch`, and no reader exists at open, so every listed page is
//! reusable. A trunk page whose entries are all taken is reused at once:
//! readers never hold trunk pages.
//!
//! **Undo.** Trunks and page 0 are pages, restored from their page copies
//! when a batch is undone (TS-16 step 6); [`FreeList::rollback`] restores
//! the cursors that [`FreeList::begin`] saved.

use crate::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use crate::sync::{Arc, Mutex, PoisonError};
use std::cell::Cell;

use super::btree::PageWriter;
use super::datafile::Header;
use super::error::{Error, Result};
use super::memory::Reservation;
use super::page::{self, PAGE_SIZE, PageType};
use super::pool::Pool;

const NEXT: usize = page::HEADER_LEN;
const COUNT: usize = NEXT + 8;
const TAKEN: usize = COUNT + 4;
const MAX_BATCH: usize = TAKEN + 4;
const ENTRIES: usize = MAX_BATCH + 8;
/// Page numbers one trunk holds: 1 018.
pub(crate) const TRUNK_CAP: usize = (PAGE_SIZE - ENTRIES) / 8;

fn u32_at(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().expect("4 bytes"))
}

fn u64_at(p: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(p[at..at + 8].try_into().expect("8 bytes"))
}

fn put_u32(p: &mut [u8], at: usize, v: u32) {
    p[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(p: &mut [u8], at: usize, v: u64) {
    p[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// The fixed fields of a trunk page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fields {
    next: u64,
    count: u32,
    taken: u32,
    max_batch: u64,
}

/// Reads the fixed fields of a trunk page, or describes why it is
/// malformed.
fn fields(p: &[u8]) -> std::result::Result<Fields, String> {
    if page::page_type(p) != Some(PageType::FreeListTrunk) {
        return Err("not a free-list trunk page".into());
    }
    let f = Fields {
        next: u64_at(p, NEXT),
        count: u32_at(p, COUNT),
        taken: u32_at(p, TAKEN),
        max_batch: u64_at(p, MAX_BATCH),
    };
    if f.count as usize > TRUNK_CAP || f.taken > f.count {
        return Err(format!("trunk counts {}/{} out of range", f.taken, f.count));
    }
    Ok(f)
}

fn corrupt_trunk(trunk: u64, what: &str) -> Error {
    Error::Corruption(format!("free-list trunk {trunk}: {what}"))
}

/// The fields of a trunk page and the pages it lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrunkView {
    /// Next trunk, 0 for the last.
    pub(crate) next: u64,
    /// Entries already taken.
    pub(crate) taken: u32,
    /// The newest write batch that listed a page in this trunk.
    pub(crate) max_batch: u64,
    /// Free pages listed and not yet taken.
    pub(crate) pages: Vec<u64>,
}

/// Decodes a trunk page, or describes why it is malformed.
pub(crate) fn decode_trunk(p: &[u8]) -> std::result::Result<TrunkView, String> {
    let f = fields(p)?;
    let pages = (f.taken as usize..f.count as usize)
        .map(|i| u64_at(p, ENTRIES + 8 * i))
        .collect();
    Ok(TrunkView {
        next: f.next,
        taken: f.taken,
        max_batch: f.max_batch,
        pages,
    })
}

/// The free-list fields of page 0 (TS-05): the whole in-memory state of
/// the free list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Cursors {
    /// The head trunk, where allocation takes pages; 0 if the list is empty.
    pub(crate) head: u64,
    /// The tail trunk, where freed pages are appended; 0 if the list is
    /// empty.
    pub(crate) tail: u64,
    /// Listed pages not yet taken, trunk pages not included.
    pub(crate) pages: u64,
}

impl Cursors {
    /// The cursors page 0 holds.
    pub(crate) fn of(h: &Header) -> Cursors {
        Cursors {
            head: h.free_list_head,
            tail: h.free_list_tail,
            pages: h.free_pages,
        }
    }
}

/// The free list of one database: the cursors of the persisted chain.
/// Changed only by the single writer.
#[derive(Debug, Default)]
pub(crate) struct FreeList {
    now: Cursors,
    /// The cursors at [`FreeList::begin`].
    saved: Cursors,
}

impl FreeList {
    /// Opens the list that page 0 (`h`) describes, reading its head and tail
    /// trunks and no other page (TS-05 Open). Returns it with the tail
    /// trunk's `max_batch`, the newest batch number the list holds, 0 if
    /// the list is empty: the batch counter continues from it.
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for a malformed head or tail trunk, a trunk at
    /// or above the page count, a tail that links on, or a page count that
    /// does not match the trunks; errors of [`Pool::fetch`].
    pub(crate) fn load(pool: &Pool, h: &Header) -> Result<(FreeList, u64)> {
        let c = Cursors::of(h);
        let bad = |what: String| Error::Corruption(format!("free list in page 0: {what}"));
        let list = FreeList { now: c, saved: c };
        if c.head == 0 {
            if c.tail != 0 || c.pages != 0 {
                return Err(bad(format!("{c:?} has a tail or pages but no head")));
            }
            return Ok((list, 0));
        }
        if c.tail == 0 || c.head >= h.page_count || c.tail >= h.page_count {
            return Err(bad(format!(
                "{c:?} out of range of the page count {}",
                h.page_count
            )));
        }
        let read = |t: u64| -> Result<Fields> {
            let pin = pool.fetch(t)?;
            let g = pin.read()?;
            fields(&g).map_err(|e| corrupt_trunk(t, &e))
        };
        let head = read(c.head)?;
        let tail = if c.tail == c.head {
            head
        } else {
            read(c.tail)?
        };
        let in_head = u64::from(head.count - head.taken);
        let consistent = tail.next == 0
            && if c.head == c.tail {
                c.pages == in_head
            } else {
                head.next != 0
                    && tail.taken == 0
                    && head.max_batch <= tail.max_batch
                    && c.pages >= in_head + u64::from(tail.count)
            };
        if !consistent {
            return Err(bad(format!(
                "{c:?} does not match head trunk {head:?} and tail trunk {tail:?}"
            )));
        }
        Ok((list, tail.max_batch))
    }

    /// Starts a new batch: saves the cursors for [`FreeList::rollback`].
    pub(crate) fn begin(&mut self) {
        self.saved = self.now;
    }

    /// Restores the cursors saved by [`FreeList::begin`]; the trunks and
    /// page 0 are restored from their page copies (TS-16 step 6 undo).
    pub(crate) fn rollback(&mut self) {
        self.now = self.saved;
    }

    /// The current cursors.
    pub(crate) fn cursors(&self) -> Cursors {
        self.now
    }

    /// Writes the cursors into the fields of page 0.
    pub(crate) fn set_header(&self, h: &mut Header) {
        h.free_list_head = self.now.head;
        h.free_list_tail = self.now.tail;
        h.free_pages = self.now.pages;
    }

    /// Takes a page: the head trunk if all its entries are taken, else the
    /// head trunk's next entry if its `max_batch` is at most `fence`, the
    /// lowest value a reader registered (`u64::MAX` if none), else the next
    /// reserved page of the data file. The caller initialises the page.
    ///
    /// A page freed by the batch in progress is never taken again in it
    /// (rmp #135): entries are taken in the order they were listed, so once
    /// the next entry is one, the reserve serves the rest of the batch. A
    /// batch thus copies only pages that existed before it, which the
    /// proven copy bound counts ([`crate::storage::btree::Store::batch_bounds`]);
    /// LMDB reuses within a transaction only pages it already holds a
    /// dirty copy of (R-LMDB `libraries/liblmdb/mdb.c:2406-2433`).
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for a malformed head trunk or an entry outside
    /// the file; ENOSPC if no page is free and no reserved page is left;
    /// page errors.
    pub(crate) fn allocate(&mut self, fence: u64, pw: &mut PageWriter<'_>) -> Result<u64> {
        let head = self.now.head;
        if head != 0 {
            let page_count = pw.page_count();
            let (f, entry) = {
                let pin = pw.fetch(head)?;
                let g = pin.read()?;
                let f = fields(&g).map_err(|e| corrupt_trunk(head, &e))?;
                let entry = (f.taken < f.count).then(|| u64_at(&g, ENTRIES + 8 * f.taken as usize));
                (f, entry)
            };
            if (f.next == 0) != (head == self.now.tail) || f.next >= page_count {
                return Err(corrupt_trunk(head, "chain does not end at the tail trunk"));
            }
            match entry {
                None => {
                    // The trunk is part of the list until this batch ends,
                    // and an undo puts it back: it is copied first, also
                    // when it is not in the pool (TS-16 step 6 undo).
                    pw.mark(head)?;
                    self.now.head = f.next;
                    if f.next == 0 {
                        self.now.tail = 0;
                    }
                    pw.header_changed();
                    return Ok(head);
                }
                Some(p) if f.max_batch <= fence && !pw.freed_in_batch(p) => {
                    if p == 0 || p >= page_count || self.now.pages == 0 {
                        return Err(corrupt_trunk(
                            head,
                            &format!("lists page {p} with {} listed", self.now.pages),
                        ));
                    }
                    let pin = pw.change(head)?;
                    put_u32(&mut pin.write()?, TAKEN, f.taken + 1);
                    self.now.pages -= 1;
                    pw.header_changed();
                    return Ok(p);
                }
                Some(_) => {}
            }
        }
        pw.allocate_reserved()
    }

    /// Appends `page`, freed by write batch `batch`, to the tail trunk and
    /// sets its `max_batch` to `batch`. A full or missing tail trunk is
    /// replaced by a new one taken from the reserve: a freed page never
    /// becomes a trunk (TS-05 Free).
    ///
    /// # Errors
    ///
    /// [`Error::Corruption`] for a malformed tail trunk; ENOSPC if the
    /// reserve cannot be extended; page errors.
    pub(crate) fn free(&mut self, page: u64, batch: u64, pw: &mut PageWriter<'_>) -> Result<()> {
        let tail = self.now.tail;
        if tail != 0 {
            let pin = pw.change(tail)?;
            let mut g = pin.write()?;
            let f = fields(&g).map_err(|e| corrupt_trunk(tail, &e))?;
            if (f.count as usize) < TRUNK_CAP {
                put_u64(&mut g, ENTRIES + 8 * f.count as usize, page);
                put_u32(&mut g, COUNT, f.count + 1);
                put_u64(&mut g, MAX_BATCH, batch);
                drop(g);
                self.now.pages += 1;
                pw.header_changed();
                return Ok(());
            }
        }
        let trunk = pw.allocate_reserved()?;
        {
            let pin = pw.create(trunk)?;
            let mut g = pin.write()?;
            page::init(&mut g, PageType::FreeListTrunk, 0);
            put_u32(&mut g, COUNT, 1);
            put_u64(&mut g, MAX_BATCH, batch);
            put_u64(&mut g, ENTRIES, page);
        }
        if tail == 0 {
            self.now.head = trunk;
        } else {
            // Already copied above.
            let pin = pw.change(tail)?;
            put_u64(&mut pin.write()?, NEXT, trunk);
        }
        self.now.tail = trunk;
        self.now.pages += 1;
        pw.header_changed();
        Ok(())
    }
}

/// The whole persisted free list, read trunk by trunk, for tests.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FreeState {
    /// The in-memory cursors.
    pub(crate) cursors: Cursors,
    /// `(page, taken, max_batch)` of each trunk, in chain order.
    pub(crate) trunks: Vec<(u64, u32, u64)>,
    /// Listed pages not yet taken, in queue order, each with its trunk's
    /// `max_batch`.
    pages: Vec<(u64, u64)>,
}

#[cfg(test)]
impl FreeState {
    /// Reads the chain of `list` from its head trunk.
    ///
    /// # Panics
    ///
    /// On a malformed trunk or a chain longer than its page count allows.
    pub(crate) fn read(pool: &Pool, list: &FreeList) -> FreeState {
        let mut s = FreeState {
            cursors: list.now,
            trunks: Vec::new(),
            pages: Vec::new(),
        };
        let mut t = list.now.head;
        while t != 0 {
            assert!(
                s.trunks.len() as u64 <= list.now.pages + 1,
                "free-list chain cycles"
            );
            let pin = pool.fetch(t).expect("fetch trunk");
            let v = decode_trunk(&pin.read().expect("read trunk")).expect("trunk");
            s.trunks.push((t, v.taken, v.max_batch));
            s.pages.extend(v.pages.iter().map(|&p| (p, v.max_batch)));
            t = v.next;
        }
        s
    }

    /// A copy, for comparisons.
    pub(crate) fn state(&self) -> FreeState {
        self.clone()
    }

    /// The head trunk; 0 if the list is empty.
    pub(crate) fn head(&self) -> u64 {
        self.cursors.head
    }

    /// Trunk pages in chain order.
    pub(crate) fn trunk_pages(&self) -> impl Iterator<Item = u64> + '_ {
        self.trunks.iter().map(|t| t.0)
    }

    /// Listed free pages in queue order.
    pub(crate) fn pages(&self) -> impl Iterator<Item = u64> + '_ {
        self.pages.iter().map(|p| p.0)
    }

    /// Listed pages that the reuse rule allows now, given `fence`, the
    /// lowest value a reader registered (`u64::MAX` if none).
    pub(crate) fn reusable(&self, fence: u64) -> u64 {
        self.pages.iter().take_while(|p| p.1 <= fence).count() as u64
    }
}

/// A slot registry: the registry of running tree read operations (TS-05
/// Reuse), and with the same protocol the snapshot registry (TS-14,
/// [`crate::tx`]).
///
/// Each tree read operation registers, when it starts, the number of the
/// last write batch whose apply step has finished, and withdraws it when it
/// ends. Slots are atomics, each on its own cache line; a reader takes a
/// free slot with a compare-and-swap, starting from a per-thread hint, so
/// registering costs one uncontended atomic operation.
///
/// **No fixed cap** (FR-TX-006: reads never block). When one lap finds
/// every slot of the first block taken, the reader takes a free slot of
/// the overflow blocks, or appends a new block, under the overflow mutex;
/// the horizon reads the overflow blocks under the same mutex. Blocks are
/// never removed; their slots are reused. crossbeam-epoch registers
/// participants the same way, in an append-only list that every epoch
/// advance scans (`crossbeam-epoch` 0.9.18 `src/internal.rs:158, 235,
/// 316-330`), and Turso's MVCC keeps its running transactions in a growable
/// map whose minimum begin timestamp is the collector's low-water mark
/// (R-TURSO @ `8cc059b` `core/mvcc/database/mod.rs:4390, 7750-7762`).
/// PostgreSQL's fixed `ProcArray` refuses a backend beyond `MaxBackends`
/// (R-PG @ `1f22453` `src/backend/storage/ipc/procarray.c:441, 475-484`),
/// a connection cap that a registry of transactions cannot borrow.
///
/// **Overflow protocol.** A reader stores its value in an overflow slot
/// while it holds the overflow mutex; a horizon reads the overflow slots
/// under the same mutex, after its fence. If the horizon takes the mutex
/// after the reader released it, it reads the slot. Otherwise the reader
/// takes the mutex after the horizon released it, so everything the writer
/// did before its horizon (its unlink, or the snapshot registry's load of
/// the published timestamp) happens before the reader's next load: the
/// mutex orders what the fences order in the first block, and the reader
/// needs no fence. A `loom` model checks it.
///
/// **Memory** (TS-08, design D13). The first block has a fixed size and is
/// not charged. Each overflow block is charged [`BLOCK_BYTES`] through the
/// caller's [`Charge`], reserved before the block is allocated and held
/// for the registry's life, as the blocks are. A refused charge fails the
/// registration with the memory-limit error: the read fails, it never
/// waits (FR-TX-006). DuckDB reserves the memory of every non-buffer user
/// from its buffer pool the same way, evicting first and failing the
/// caller when eviction cannot make room (`EvictBlocksOrThrow`, R-DUCK @
/// `7d751a9` `src/storage/standard_buffer_manager.cpp:136-147, 806-813`).
pub(crate) struct Readers {
    slots: Box<[Slot]>,
    /// Hands out the per-thread starting slots.
    next_hint: AtomicUsize,
    /// Blocks appended when the first block was full, each with its
    /// charge.
    more: Mutex<Vec<Block>>,
}

/// Reserves the bytes of a new overflow block of a [`Readers`] registry
/// ([`super::pool::Pool::reserve`] in the engine). `None` for a registry
/// whose blocks are not charged: the unit tests and models of the
/// registry, which have no accountant.
pub(crate) type Charge<'a> = Option<&'a dyn Fn(u64) -> Result<Reservation>>;

/// Bytes charged for one overflow block: its slots, the `Arc` header and
/// its entry in the block list.
pub(crate) const BLOCK_BYTES: u64 =
    (SLOTS * std::mem::size_of::<Slot>()) as u64 + 2 * std::mem::size_of::<usize>() as u64 + 64;

/// An overflow block of a [`Readers`] registry and its charge.
type Block = (Arc<[Slot]>, Option<Reservation>);

#[repr(align(64))]
struct Slot(AtomicU64);

impl Slot {
    fn free() -> Slot {
        Slot(AtomicU64::new(FREE))
    }
}

/// Value of a free slot.
const FREE: u64 = u64::MAX;

/// Slots in the first block, and in each overflow block.
#[cfg(not(loom))]
const SLOTS: usize = 256;
/// Under `loom`, every slot is a modelled atomic that each horizon reads:
/// one per block keeps the explored state space small and lets a model
/// reach the overflow blocks with a second registration.
#[cfg(loom)]
const SLOTS: usize = 1;

#[cfg(not(loom))]
crate::sync::thread_local! {
    static HINT: Cell<usize> = const { Cell::new(usize::MAX) };
}
// `loom`'s `thread_local!` takes no `const` initialiser (`loom` 0.7.2
// `src/lib.rs:395-410`).
#[cfg(loom)]
crate::sync::thread_local! {
    static HINT: Cell<usize> = Cell::new(usize::MAX);
}

impl Default for Readers {
    fn default() -> Self {
        Readers {
            slots: (0..SLOTS).map(|_| Slot::free()).collect(),
            next_hint: AtomicUsize::new(0),
            more: Mutex::new(Vec::new()),
        }
    }
}

/// A registered read operation; dropping it withdraws the registration.
pub(crate) struct Registered<'a> {
    slot: Taken<'a>,
}

/// The slot a registration holds.
enum Taken<'a> {
    /// A slot of the first block.
    First(&'a AtomicU64),
    /// Slot `.1` of an overflow block.
    More(Arc<[Slot]>, usize),
}

/// A registration that borrows nothing ([`Readers::enter_detached`]). It
/// must be passed to [`Readers::leave`] of the registry that made it;
/// dropping it instead leaves the slot taken.
#[must_use]
pub(crate) struct Detached {
    slot: Held,
}

/// The slot a detached registration holds.
enum Held {
    /// Slot `.0` of the first block.
    First(usize),
    /// Slot `.1` of an overflow block.
    More(Arc<[Slot]>, usize),
}

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        let slot = match &self.slot {
            Taken::First(s) => s,
            Taken::More(b, i) => &b[*i].0,
        };
        // Release: the reader's page reads happen before the writer sees
        // the slot free.
        slot.store(FREE, Ordering::Release);
    }
}

impl Readers {
    /// Registers a read operation that starts now, with the value of
    /// `applied`, the number of the last batch whose apply has finished.
    /// The snapshot registry passes the highest published commit
    /// timestamp instead (TS-14 Snapshot registry). Never waits for
    /// another registration to end. `charge` reserves a new overflow
    /// block's bytes (the type's documentation, Memory).
    ///
    /// # Errors
    ///
    /// The error of `charge`, when a new overflow block is needed and its
    /// bytes do not fit the cap; nothing is registered.
    pub(crate) fn enter(&self, applied: &AtomicU64, charge: Charge<'_>) -> Result<Registered<'_>> {
        let slot = match self.enter_detached(applied, charge)?.slot {
            Held::First(i) => Taken::First(&self.slots[i].0),
            Held::More(b, i) => Taken::More(b, i),
        };
        Ok(Registered { slot })
    }

    /// [`Readers::enter`] for a registration that borrows nothing: an
    /// owned transaction keeps its snapshot registration this way (TS-02
    /// "Owned transactions") and withdraws it with [`Readers::leave`].
    ///
    /// # Errors
    ///
    /// As [`Readers::enter`].
    pub(crate) fn enter_detached(
        &self,
        applied: &AtomicU64,
        charge: Charge<'_>,
    ) -> Result<Detached> {
        let mut i = HINT.with(|h| {
            if h.get() == usize::MAX {
                h.set(self.next_hint.fetch_add(1, Ordering::Relaxed) % SLOTS);
            }
            h.get()
        });
        let value = applied.load(Ordering::SeqCst);
        for _ in 0..SLOTS {
            let slot = &self.slots[i].0;
            if slot
                .compare_exchange(FREE, value, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                // With the fence in `horizon`, a writer that misses this
                // registration has finished its unlink before the reader's
                // first page latch, so the reader cannot reach the page
                // (store-buffering with SeqCst fences on both sides).
                fence(Ordering::SeqCst);
                HINT.with(|h| h.set(i));
                return Ok(Detached {
                    slot: Held::First(i),
                });
            }
            i = (i + 1) % SLOTS;
        }
        // The overflow mutex orders it (the type's documentation).
        let (block, j) = self.enter_more(value, charge)?;
        Ok(Detached {
            slot: Held::More(block, j),
        })
    }

    /// Withdraws a registration of [`Readers::enter_detached`].
    pub(crate) fn leave(&self, d: Detached) {
        let slot = match &d.slot {
            Held::First(i) => &self.slots[*i].0,
            Held::More(b, i) => &b[*i].0,
        };
        // Release, as `Registered::drop`.
        slot.store(FREE, Ordering::Release);
    }

    /// Stores `value` in a free overflow slot, appending a block if none
    /// is free, under the overflow mutex. The new block's charge is
    /// reserved before the block is allocated, with the mutex released, so
    /// that a reservation that evicts pages holds no registry latch; the
    /// slots are searched again once it is taken back.
    fn enter_more(&self, value: u64, charge: Charge<'_>) -> Result<(Arc<[Slot]>, usize)> {
        let take = |more: &[Block]| {
            more.iter().find_map(|(block, _)| {
                block
                    .iter()
                    .position(|s| {
                        s.0.compare_exchange(FREE, value, Ordering::SeqCst, Ordering::Relaxed)
                            .is_ok()
                    })
                    .map(|j| (Arc::clone(block), j))
            })
        };
        let mut more = self.more.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = take(&more) {
            return Ok(found);
        }
        let mut reservation = None;
        if let Some(charge) = charge {
            drop(more);
            reservation = Some(charge(BLOCK_BYTES)?);
            more = self.more.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(found) = take(&more) {
                // Another registration appended a block meanwhile; the
                // reservation is released here.
                return Ok(found);
            }
        }
        let block: Arc<[Slot]> = (0..SLOTS).map(|_| Slot::free()).collect();
        block[0].0.store(value, Ordering::SeqCst);
        more.push((Arc::clone(&block), reservation));
        Ok((block, 0))
    }

    /// The lowest registered value, or `u64::MAX` if no reader is
    /// registered. The writer calls it after its page changes.
    pub(crate) fn horizon(&self) -> u64 {
        fence(Ordering::SeqCst);
        let first = self
            .slots
            .iter()
            .map(|s| s.0.load(Ordering::SeqCst))
            .min()
            .unwrap_or(FREE);
        let more = self.more.lock().unwrap_or_else(PoisonError::into_inner);
        more.iter()
            .flat_map(|(b, _)| b.iter())
            .map(|s| s.0.load(Ordering::SeqCst))
            .fold(first, u64::min)
    }

    /// The number of overflow blocks, for tests.
    #[cfg(test)]
    pub(crate) fn overflow_blocks(&self) -> usize {
        self.more
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

#[cfg(test)]
mod tests;
