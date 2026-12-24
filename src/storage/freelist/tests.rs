use crate::sync::Arc;
use crate::sync::atomic::AtomicU64;

use super::*;
use crate::obs::recording::RecordingSink;
use crate::storage::btree::node::OVERFLOW_CAP;
use crate::storage::btree::tests::{adj_key, engine};
use crate::storage::btree::{Store, Tree, Write};
use crate::storage::engine::Engine;
use crate::storage::fault::Crash;
use crate::storage::page::PAGE_BYTES;
use crate::storage::{FsStorage, Storage};
use crate::test_support::{graph_dir, lpg_test, test_dirs};
use crate::tx::commit::Ids;
use crate::tx::commit::tests::{Model, assert_state, fault, sink};

fn put_all(s: &Store<'_>, tree: Tree, keys: &[Vec<u8>], v: &[u8]) {
    for chunk in keys.chunks(200) {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: Some(v),
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
}

fn delete_all(s: &Store<'_>, tree: Tree, keys: &[Vec<u8>]) {
    for chunk in keys.chunks(200) {
        let batch: Vec<Write<'_>> = chunk
            .iter()
            .map(|k| Write {
                tree,
                key: k,
                value: None,
                stamp: 0,
            })
            .collect();
        s.apply(&batch).unwrap();
    }
}

fn put<'a>(tree: Tree, key: &'a [u8], value: &'a [u8]) -> Write<'a> {
    Write {
        tree,
        key,
        value: Some(value),
        stamp: 0,
    }
}

fn del(tree: Tree, key: &[u8]) -> Write<'_> {
    Write {
        tree,
        key,
        value: None,
        stamp: 0,
    }
}

/// A value stored in `pages` overflow pages.
fn value_of(pages: usize, byte: u8) -> Vec<u8> {
    vec![byte; pages * OVERFLOW_CAP]
}

fn listed(s: &Store<'_>) -> (Vec<u64>, Vec<u64>) {
    let st = s.lock();
    let f = st.free_list();
    (f.pages().collect(), f.trunk_pages().collect())
}

fn header(e: &Engine) -> Header {
    let pin = e.pool().fetch(0).unwrap();
    Header::decode(&pin.read().unwrap()).unwrap()
}

fn reopen(e: Engine, dir: &std::path::Path) -> Engine {
    e.pool().write_dirty().unwrap();
    e.data().sync().unwrap();
    drop(e);
    Engine::open(
        dir,
        crate::test_support::no_flush(),
        32 << 20,
        Arc::new(RecordingSink::default()),
    )
    .unwrap()
}

#[test]
fn registry_horizon_is_the_lowest_registered_value() {
    let r = Readers::default();
    let applied = AtomicU64::new(5);
    assert_eq!(r.horizon(), u64::MAX);
    let a = r.enter(&applied, None).unwrap();
    applied.store(9, Ordering::SeqCst);
    let b = r.enter(&applied, None).unwrap();
    assert_eq!(r.horizon(), 5);
    drop(a);
    assert_eq!(r.horizon(), 9);
    drop(b);
    assert_eq!(r.horizon(), u64::MAX);
    // More registrations than slots from many threads: all are released.
    std::thread::scope(|sc| {
        for _ in 0..8 {
            sc.spawn(|| {
                for _ in 0..10_000 {
                    let _g = r.enter(&applied, None).unwrap();
                    assert!(r.horizon() <= 9);
                }
            });
        }
    });
    assert_eq!(r.horizon(), u64::MAX);
}

/// TS-05 Reuse: a page freed by batch `c` is not reused while a reader
/// that registered a value below `c` runs, and is reused once it ends.
#[test]
fn freed_pages_wait_for_older_readers() {
    for dir in test_dirs() {
        let e = engine(dir.path(), 32 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let keys: Vec<Vec<u8>> = (0..3000u64).map(|i| adj_key(i, 0, 0, i, i)).collect();
        put_all(&s, tree, &keys, &[3u8; 60]);
        let reader = s.reader();
        // Empty the leaves holding keys 1000..2000.
        delete_all(&s, tree, &keys[1000..2000]);
        let (freed, _) = listed(&s);
        assert!(freed.len() >= 5, "{} pages freed", freed.len());
        assert_eq!(s.lock().free_list().reusable(s.horizon()), 0);
        // Allocation now takes reserved pages, not the freed ones.
        let more: Vec<Vec<u8>> = (0..3000u64)
            .map(|i| adj_key(10_000 + i, 0, 0, i, i))
            .collect();
        let count0 = e.data().page_count();
        put_all(&s, tree, &more[..1500], &[4u8; 60]);
        assert!(e.data().page_count() > count0);
        assert_eq!(listed(&s).0, freed, "a page was reused under the reader");
        drop(reader);
        assert_eq!(
            s.lock().free_list().reusable(s.horizon()),
            freed.len() as u64
        );
        let count1 = e.data().page_count();
        // Fewer new leaves than freed pages: no reserved page is taken.
        put_all(&s, tree, &more[1500..1800], &[4u8; 60]);
        assert_eq!(
            e.data().page_count(),
            count1,
            "freed pages were not reused first"
        );
        assert!(listed(&s).0.len() < freed.len());
        // The rest exhausts the list, then takes reserved pages.
        put_all(&s, tree, &more[1800..], &[4u8; 60]);
        let (left, _) = listed(&s);
        assert!(left.is_empty() || e.data().page_count() == count1);
        assert!(s.check().unwrap().is_ok());
    }
}

/// The persisted list grows beyond one trunk, each new trunk taken from the
/// reserve, survives a reopen with page 0 describing it, and is consumed
/// again, trunks included. After the reopen every listed page is reusable
/// even under a reader that registers at once: batch numbers continue from
/// the tail trunk's `max_batch` (TS-05 Open).
#[test]
fn trunk_chain_grows_persists_and_is_consumed() {
    for dir in test_dirs() {
        let e = engine(dir.path(), 32 << 20);
        let s = e.store();
        let tree = s.create_tree().unwrap();
        let value: Vec<u8> = (0..100 * 8000).map(|i| (i % 253) as u8).collect();
        let keys: Vec<Vec<u8>> = (0..25u32).map(|i| i.to_be_bytes().to_vec()).collect();
        for k in &keys {
            s.apply(&[put(tree, k, &value)]).unwrap();
        }
        let peak = e.data().page_count();
        delete_all(&s, tree, &keys);
        let (pages, trunks) = listed(&s);
        assert!(pages.len() > 2 * TRUNK_CAP, "{} pages", pages.len());
        // No page is taken between the frees: each trunk but the last is
        // full, and every trunk is a page of the reserve.
        assert_eq!(trunks.len(), pages.len().div_ceil(TRUNK_CAP));
        assert!(trunks.iter().all(|&t| t >= peak), "{trunks:?} below {peak}");
        let r = s.check().unwrap();
        assert!(r.is_ok(), "{:?}", r.problems);
        assert_eq!(
            (r.free_pages, r.trunk_pages),
            (pages.len() as u64, trunks.len() as u64)
        );
        let last_batch = s.applied();
        let e = reopen(e, dir.path());
        let s = e.store();
        assert_eq!(listed(&s), (pages.clone(), trunks.clone()));
        let h = header(&e);
        assert_eq!(
            (h.free_list_head, h.free_list_tail, h.free_pages),
            (trunks[0], *trunks.last().unwrap(), pages.len() as u64)
        );
        assert_eq!(s.applied(), last_batch, "batch numbers continue");
        let reader = s.reader();
        assert_eq!(
            s.lock().free_list().reusable(s.horizon()),
            pages.len() as u64,
            "a listed page is fenced after the reopen"
        );
        let tree = s.tree(tree.id()).unwrap().unwrap();
        let before = e.data().page_count();
        s.apply(&[put(tree, &keys[0], &value)]).unwrap();
        assert_eq!(e.data().page_count(), before, "listed pages not reused");
        drop(reader);
        for k in &keys[1..] {
            s.apply(&[put(tree, k, &value)]).unwrap();
        }
        // The trunks came from the reserve, past the peak.
        assert!(
            e.data().page_count() <= peak + trunks.len() as u64 + 2,
            "free pages were not reused: {} pages, peak {peak}",
            e.data().page_count()
        );
        let (left, trunks_left) = listed(&s);
        assert!(
            left.len() < 2 * trunks.len() + 10,
            "{} pages still listed",
            left.len()
        );
        assert!(trunks_left.len() <= 1);
        let r = s.check().unwrap();
        assert!(r.is_ok(), "{:?}", r.problems);
        let mut out = Vec::new();
        for k in &keys {
            assert!(s.get(tree, k, &mut out).unwrap());
            assert_eq!(out, value);
        }
    }
}

/// TS-16 step 6 undo: a batch that moves both cursors (its frees fill the
/// tail trunk and start a new one, its allocations empty the head trunk and
/// take it) fails at each of its page copies in turn; every undo leaves
/// the persisted list, page 0 and the cursors as they were.
#[test]
fn undo_restores_both_cursors() {
    let dir = graph_dir();
    let e = engine(dir.path(), 32 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    // A full head trunk and a tail trunk with 100 entries.
    let x = value_of(TRUNK_CAP + 100, 1);
    s.apply(&[put(tree, b"x", &x)]).unwrap();
    let c = value_of(TRUNK_CAP - 50, 2);
    s.apply(&[put(tree, b"c", &c)]).unwrap();
    s.apply(&[del(tree, b"x")]).unwrap();
    let before = s.lock().free_list();
    assert_eq!(before.trunks.len(), 2, "precondition: {:?}", before.trunks);
    let h0 = header(&e);
    let pages0 = e.data().page_count();
    // The deletes overflow the tail trunk; the put empties the head trunk
    // and takes it, then a few entries of the next trunk, all freed before
    // this batch.
    let d = value_of(TRUNK_CAP + 30, 3);
    let batch = [del(tree, b"c"), put(tree, b"d", &d)];
    let mut failed = 0;
    for n in 1.. {
        let base = e.pool().copy_calls.load(Ordering::SeqCst);
        e.pool().fail_copy.store(base + n, Ordering::SeqCst);
        let r = s.apply(&batch);
        e.pool().fail_copy.store(0, Ordering::SeqCst);
        match r {
            Ok(()) => break,
            Err(Error::MemoryLimit { .. }) => {}
            Err(other) => panic!("copy {n}: {other:?}"),
        }
        failed += 1;
        assert_eq!(s.lock().free_list(), before, "copy {n}");
        assert_eq!(header(&e), h0, "copy {n}");
        assert_eq!(e.data().page_count(), pages0, "copy {n}");
        let r = s.check().unwrap();
        assert!(r.is_ok(), "copy {n}: {:?}", r.problems);
    }
    assert!(failed >= 3, "{failed} failure points");
    let after = s.lock().free_list().cursors;
    assert!(
        after.head != before.cursors.head && after.tail != before.cursors.tail,
        "precondition: the batch moves both cursors: {:?} -> {after:?}",
        before.cursors
    );
    let r = s.check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
}

/// Lists `free` pages in the closed database in `dir` by writing its data
/// file directly: trunks of consecutive batches appended past the page
/// count, then the listed pages, which stay unwritten (open reads none of
/// them). Returns the trunk pages.
fn synthesize_free_list(dir: &std::path::Path, free: u64) -> Vec<u64> {
    let file = FsStorage.open(&dir.join("data-1")).unwrap();
    let mut buf = vec![0u8; PAGE_SIZE];
    file.read_at(&mut buf, 0).unwrap();
    let mut h = Header::decode(&buf).unwrap();
    assert_eq!(h.free_list_head, 0, "precondition: no free list");
    let n = free.div_ceil(TRUNK_CAP as u64);
    let first = h.page_count;
    let trunks: Vec<u64> = (first..first + n).collect();
    let mut listed = first + n;
    file.set_len((listed + free) * PAGE_BYTES).unwrap();
    let mut left = free;
    let mut page = vec![0u8; PAGE_SIZE];
    for (i, &t) in trunks.iter().enumerate() {
        let k = left.min(TRUNK_CAP as u64);
        page::init(&mut page, PageType::FreeListTrunk, 0);
        put_u64(&mut page, NEXT, trunks.get(i + 1).copied().unwrap_or(0));
        put_u32(&mut page, COUNT, k as u32);
        put_u64(&mut page, MAX_BATCH, i as u64 + 1);
        for j in 0..k as usize {
            put_u64(&mut page, ENTRIES + 8 * j, listed);
            listed += 1;
        }
        left -= k;
        page::seal(&mut page, t);
        file.write_at(&page, t * PAGE_BYTES).unwrap();
    }
    h.free_list_head = trunks[0];
    h.free_list_tail = trunks[trunks.len() - 1];
    h.free_pages = free;
    h.page_count = listed;
    h.write_fields(&mut buf);
    page::seal(&mut buf, 0);
    file.write_at(&buf, 0).unwrap();
    file.sync_data().unwrap();
    trunks
}

/// TS-05 Open, FR-LIM-003: open reads page 0 and the head and tail trunks
/// only, and its heap does not grow with the free list. Two databases
/// differ only in their free lists, 10³ and 10⁶ pages (1 and 983 trunks);
/// for each, the free list's open reads at most two pages through the
/// pool, no other trunk is in the pool after the engine's open, and every
/// listed page is reusable. The heap the opening thread holds after the
/// open is the same for both. With an in-memory set of 8 bytes per page,
/// the second would hold about 8 MB more. Graph data in `/tmp/lpgram`: the
/// check measures process memory only, and the listed pages are sparse.
#[test]
fn open_reads_two_trunks_and_its_heap_does_not_grow_with_free_pages() {
    let mut held = Vec::new();
    for free in [1_000u64, 1_000_000] {
        let dir = graph_dir();
        engine(dir.path(), 32 << 20).close().unwrap();
        let trunks = synthesize_free_list(dir.path(), free);
        let mut opened = None;
        let info = allocation_counter::measure(|| {
            opened = Some(
                Engine::open(
                    dir.path(),
                    crate::test_support::no_flush(),
                    32 << 20,
                    sink(),
                )
                .unwrap(),
            );
        });
        let e = opened.unwrap();
        held.push(info.bytes_current);
        let resident: Vec<u64> = trunks
            .iter()
            .copied()
            .filter(|&t| e.pool().resident(t).is_some())
            .collect();
        let ends: Vec<u64> = [trunks[0], trunks[trunks.len() - 1]].into();
        assert!(
            resident.iter().all(|t| ends.contains(t)),
            "{free}: trunks {resident:?} read at open"
        );
        let h = header(&e);
        let reads = e.pool().fetches();
        let (list, last) = FreeList::load(e.pool(), &h).unwrap();
        let reads = e.pool().fetches() - reads;
        assert!(
            reads <= 2,
            "{free}: the free list's open read {reads} pages"
        );
        assert_eq!(last, trunks.len() as u64);
        assert_eq!(
            list.cursors(),
            Cursors {
                head: ends[0],
                tail: ends[1],
                pages: free
            }
        );
        // Every listed page is reusable: a new tree's root is the first.
        let s = e.store();
        let count = e.data().page_count();
        let reader = s.reader();
        let tree = s.create_tree().unwrap();
        assert_eq!(e.data().page_count(), count);
        assert_eq!(tree.root(), ends[0] + trunks.len() as u64);
        drop(reader);
    }
    let (small, large) = (held[0], held[1]);
    eprintln!("heap held after open: {small} B (10^3 free), {large} B (10^6 free)");
    assert!(
        small.abs_diff(large) <= 16 << 10,
        "heap after open: {small} B with 10^3 free pages, {large} B with 10^6"
    );
}

/// A tail trunk must end the chain: open refuses one that links on, as it
/// would a malformed head or tail trunk (FR-REC-003). A break in the middle
/// of the chain, which open does not read, is found by the integrity check,
/// which streams the chain.
#[test]
fn open_and_the_integrity_check_find_a_broken_chain() {
    let dir = graph_dir();
    let e = engine(dir.path(), 32 << 20);
    let s = e.store();
    let tree = s.create_tree().unwrap();
    let v = value_of(2 * TRUNK_CAP + 10, 7);
    s.apply(&[put(tree, b"k", &v)]).unwrap();
    s.apply(&[del(tree, b"k")]).unwrap();
    let (_, trunks) = listed(&s);
    assert_eq!(trunks.len(), 3, "precondition");
    let set_next = |t: u64, next: u64| {
        let pin = e.pool().fetch(t).unwrap();
        put_u64(&mut pin.write().unwrap(), NEXT, next);
    };
    // The middle trunk links back to the head: a cycle open never sees.
    set_next(trunks[1], trunks[0]);
    let r = s.check().unwrap();
    assert!(
        r.problems.iter().any(|p| p.contains("in two places")),
        "{:?}",
        r.problems
    );
    set_next(trunks[1], trunks[2]);
    assert!(s.check().unwrap().is_ok());
    // The tail links on.
    set_next(trunks[2], trunks[0]);
    e.pool().write_dirty().unwrap();
    e.data().sync().unwrap();
    drop(e);
    let r = Engine::open(
        dir.path(),
        crate::test_support::no_flush(),
        32 << 20,
        sink(),
    );
    assert!(matches!(r, Err(Error::Corruption(_))), "{:?}", r.err());
}

lpg_test! {
    /// FR-REC-001, TS-13: after a drop without close and a crash that tears
    /// the unsynced writes, the free list that recovery rebuilds from the WAL
    /// is the committed one: page 0 matches the trunks, the integrity check
    /// passes, every listed page is reusable at once, and reusing them keeps
    /// the data. The commits span three trunks and take pages from the head.
    /// Runs in the persistent lab directory when `LPG_LAB_EXT4` is set.
    fn the_free_list_survives_a_crash_and_is_reused(ctx) {
        let dir = test_dirs().remove(0);
        let d = dir.path();
        let fault = fault();
        let cap = 32 << 20;
        let e = Engine::create(d, fault.clone(), cap, crate::test_support::OWNER, sink()).unwrap();
        let tree = e.create_trees(1).unwrap()[0];
        let mut model = Model::new();
        fn commit(e: &Engine, w: &[Write<'_>]) {
            e.commit(w, Ids::default()).unwrap();
        }
        for (k, pages) in [(b"a", TRUNK_CAP), (b"b", TRUNK_CAP), (b"c", 200)] {
            let v = value_of(pages, k[0]);
            commit(&e, &[put(tree, k, &v)]);
            model.insert(k.to_vec(), v);
        }
        e.checkpoint().unwrap();
        commit(&e, &[del(tree, b"a"), del(tree, b"b"), del(tree, b"c")]);
        model.clear();
        // Take part of the head trunk.
        let v = value_of(300, 9);
        commit(&e, &[put(tree, b"d", &v)]);
        model.insert(b"d".to_vec(), v);
        let (pages, trunks) = listed(&e.store());
        assert_eq!(trunks.len(), 3, "precondition");
        let last_batch = e.store().applied();
        drop(e);
        fault.crash(Crash::Tear { seed: rand::RngExt::random(ctx.rng()) }).unwrap();
        let e = Engine::open(d, fault.clone(), cap, sink()).unwrap();
        assert!(e.recovered().groups > 0);
        assert_state(&e, tree, &model);
        let s = e.store();
        assert_eq!(listed(&s), (pages.clone(), trunks.clone()));
        assert!(s.applied() <= last_batch && s.applied() > 0);
        let _reader = s.reader();
        assert_eq!(
            s.lock().free_list().reusable(s.horizon()),
            pages.len() as u64
        );
        let before = e.data().page_count();
        let v = value_of(pages.len() - 10, 5);
        commit(&e, &[put(tree, b"e", &v)]);
        model.insert(b"e".to_vec(), v);
        assert_eq!(e.data().page_count(), before, "listed pages not reused");
        assert_state(&e, tree, &model);
    }
}

/// rmp #88 (TS-05 Registry, TS-08): each overflow block of a registry is
/// charged [`BLOCK_BYTES`] before it is allocated and for the registry's
/// life; the first block is not charged; a refused charge fails the
/// registration with nothing registered, and a later one that fits
/// succeeds.
#[test]
fn registry_overflow_blocks_are_charged() {
    use crate::storage::memory::MemoryAccountant;
    let acc = MemoryAccountant::new(BLOCK_BYTES + BLOCK_BYTES / 2);
    let charge = |b: u64| {
        acc.try_reserve(b)
            .ok_or(Error::MemoryLimit { requested: b })
    };
    let r = Readers::default();
    let applied = AtomicU64::new(3);
    // The first block: no charge.
    let first: Vec<_> = (0..SLOTS)
        .map(|_| r.enter(&applied, Some(&charge)).unwrap())
        .collect();
    assert_eq!((acc.used(), r.overflow_blocks()), (0, 0));
    // The next registration appends a charged block, which holds them all.
    let more: Vec<_> = (0..SLOTS)
        .map(|_| r.enter(&applied, Some(&charge)).unwrap())
        .collect();
    assert_eq!((acc.used(), r.overflow_blocks()), (BLOCK_BYTES, 1));
    // A second block does not fit the cap: refused, nothing registered.
    applied.store(1, Ordering::SeqCst);
    assert!(matches!(
        r.enter(&applied, Some(&charge)),
        Err(Error::MemoryLimit { .. })
    ));
    assert_eq!((acc.used(), r.overflow_blocks()), (BLOCK_BYTES, 1));
    assert_eq!(r.horizon(), 3, "the refused registration left no value");
    // A freed overflow slot is reused without a charge.
    drop(more);
    let again = r.enter(&applied, Some(&charge)).unwrap();
    assert_eq!((acc.used(), r.overflow_blocks()), (BLOCK_BYTES, 1));
    assert_eq!(r.horizon(), 1);
    drop((first, again));
    // The blocks stay, and so does their charge, until the registry goes.
    assert_eq!(acc.used(), BLOCK_BYTES);
    drop(r);
    assert_eq!(acc.used(), 0);
}
