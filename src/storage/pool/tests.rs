use crate::sync::Arc;
use crate::sync::atomic::Ordering;
use std::path::Path;

use rand::{RngExt, SeedableRng};

use super::*;
use crate::obs::names::cache::ACCOUNTED_BYTES;
use crate::obs::recording::RecordingSink;
use crate::storage::engine::{Engine, Tuning, data_name};
use crate::storage::fault::{Call, FaultStorage, Kind};
use crate::storage::page::{HEADER_LEN, PageType};
use crate::storage::{FsStorage, Storage};
use crate::test_support::{lpg_test, test_dirs};

/// Writes `n` sealed pages after page 0, each tagged with its number, and
/// syncs them. Returns their page numbers.
pub(crate) fn write_pages(data: &Datafile, n: u64) -> std::ops::Range<u64> {
    data.ensure(n).unwrap();
    let first = data.allocate().unwrap();
    for _ in 1..n {
        data.allocate().unwrap();
    }
    let mut buf = vec![0u8; PAGE_SIZE];
    for p in first..first + n {
        tagged(&mut buf, p);
        data.write_page(p, &buf).unwrap();
    }
    data.sync().unwrap();
    first..first + n
}

/// The sealed image of test page `p`.
fn tagged(buf: &mut [u8], p: u64) {
    page::init(buf, PageType::Leaf, p);
    for at in (HEADER_LEN..PAGE_SIZE - 8).step_by(776) {
        buf[at..at + 8].copy_from_slice(&p.to_le_bytes());
    }
    page::seal(buf, p);
}

/// Checks that `buf` is the intact image of test page `p`.
fn check(buf: &[u8], p: u64) {
    let mut expected = vec![0u8; PAGE_SIZE];
    tagged(&mut expected, p);
    assert!(buf == expected.as_slice(), "page {p} is not intact");
}

/// Marks dirty every page that create and open left in the pool (the
/// trees of TS-17 Creation, read at open), so that every frame a test does
/// not use is dirty with a durable page LSN, like the frames it dirties.
fn dirty_residents(e: &Engine) {
    for p in 0..e.data().page_count() {
        if let Some((pin, _)) = e.pool().resident(p) {
            drop(pin.write().unwrap());
        }
    }
}

fn engine(dir: &Path, storage: Arc<dyn Storage>, cap: u64) -> (Engine, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create(dir, storage, cap, crate::test_support::OWNER, sink.clone()).unwrap();
    (e, sink)
}

/// No periodic checkpoint or garbage collection during a test; the
/// cleaner runs if `cleaner`.
fn quiet(cleaner: bool) -> Tuning {
    Tuning {
        checkpoint_interval: std::time::Duration::from_secs(3600),
        checkpoint_commits: u64::MAX,
        checkpoint_wal_bytes: u64::MAX,
        gc_interval: std::time::Duration::from_secs(3600),
        cleaner,
    }
}

/// An engine with [`quiet`] tuning: tests that count every write or drive
/// the cleaner's rounds themselves turn the cleaner thread off.
fn quiet_engine(dir: &Path, storage: Arc<dyn Storage>, cap: u64, cleaner: bool) -> Engine {
    Engine::create_tuned(
        dir,
        storage,
        cap,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
        quiet(cleaner),
    )
    .unwrap()
}

/// Waits, for at most 30 s, until `done` holds, and returns whether it
/// did (a poll of another thread's progress, not a timing assertion).
fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(30) {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    done()
}

/// Fetches every page of `pages` once, so that the pool is full.
fn fill(e: &Engine, pages: std::ops::Range<u64>) {
    for p in pages {
        drop(e.pool().fetch(p).unwrap());
    }
}

/// The `write_at` calls made so far at the offsets of `pages`.
fn writes_at(fault: &FaultStorage, pages: &std::collections::HashSet<u64>) -> usize {
    fault
        .calls()
        .iter()
        .filter(|c| {
            matches!(c, Call::WriteAt { path, offset, .. }
                if path.ends_with(data_name(1)) && pages.contains(&(offset / PAGE_BYTES)))
        })
        .count()
}

/// rmp #197: every eviction is counted once as reused or unused.
fn assert_split(m: &crate::obs::recording::Metrics) {
    assert_eq!(
        m.counter(EVICTED_REUSED) + m.counter(EVICTED_UNUSED),
        m.counter(EVICTIONS),
        "{m}"
    );
}

/// Runs `f` as one statement: under a new statement mark (TS-08 Reuse
/// accounting). The calling thread must run no statement.
fn in_statement<R>(f: impl FnOnce() -> R) -> R {
    assert_eq!(counters::statement(), counters::NO_STATEMENT);
    let _g = counters::enter_statement(counters::statement_or_new());
    f()
}

/// A tuned engine with cap `cap`, the cleaner off, and its sink.
fn reuse_engine(dir: &Path, cap: u64) -> (Engine, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create_tuned(
        dir,
        crate::test_support::no_flush(),
        cap,
        crate::test_support::OWNER,
        sink.clone(),
        quiet(false),
    )
    .unwrap();
    (e, sink)
}

/// The pages of `pages` resident in the pool.
fn resident_count(e: &Engine, pages: impl Iterator<Item = u64>) -> u64 {
    pages.filter(|&p| e.pool().resident(p).is_some()).count() as u64
}

/// rmp #197 AC 1 and 2 (DECISION 1708): repeated point reads of a working
/// set below the cap, each read its own statement, evict nothing, so
/// `evicted_unused` stays 0, and are no same-statement re-reads; a scan
/// of pages worth four times the cap, one statement, then evicts every
/// hot page as reused (another statement read it), and every scanned
/// page it evicts as unused, so `evicted_unused` equals the pages it
/// loaded beyond what stayed resident, plus at most the pages that were
/// resident before it and never hit. The split adds up to the evictions
/// at each step.
#[test]
fn evictions_split_into_reused_and_unused() {
    const CAP: u64 = 2 << 20;
    let dir = test_dirs().remove(0);
    let (e, sink) = reuse_engine(dir.path(), CAP);
    let hot = write_pages(e.data(), 32);
    let cold = write_pages(e.data(), 4 * CAP / PAGE_BYTES);
    let before = e.data().page_count();
    let resident_before = resident_count(&e, 0..hot.start);
    let base = sink.snapshot();
    let mut rng = rand::rngs::ChaCha8Rng::seed_from_u64(197);
    for _ in 0..50 * hot.clone().count() {
        let p = rng.random_range(hot.clone());
        in_statement(|| check(&e.pool().fetch(p).unwrap().read().unwrap(), p));
    }
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_eq!(m.counter(EVICTED_UNUSED), 0, "{m}");
    assert_eq!(m.counter(EVICTIONS), 0, "{m}");
    assert_eq!(m.counter(REREADS_SAME_STATEMENT), 0, "{m}");
    assert_split(&m);
    // The scan.
    let base = sink.snapshot();
    in_statement(|| {
        for p in cold.clone() {
            drop(e.pool().fetch(p).unwrap());
        }
    });
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_split(&m);
    assert_eq!(m.counter(REREADS_SAME_STATEMENT), 0, "{m}");
    let stayed = resident_count(&e, cold.clone());
    let hot_left = resident_count(&e, hot.clone());
    let beyond = cold.clone().count() as u64 - stayed;
    let unused = m.counter(EVICTED_UNUSED);
    let reused = m.counter(EVICTED_REUSED);
    assert_eq!(hot_left, 0, "the plain scan evicts the hot set");
    assert!(reused >= hot.clone().count() as u64, "{m}");
    assert!(
        unused >= beyond,
        "{unused} unused, {beyond} loaded beyond the cap"
    );
    assert!(
        unused - beyond <= resident_before,
        "{unused} unused, {beyond} beyond, {resident_before} resident before"
    );
    assert_eq!(e.data().page_count(), before);
}

/// rmp #197 (DECISION 1708): hits of the statement that loaded a page are
/// same-statement re-reads, not reuse. One statement reads 32 pages ten
/// times each: 288 re-reads; a scan worth four times the cap, another
/// statement, then evicts them as unused, with every scanned page it
/// evicts, so `evicted_reused` is at most the pages resident before the
/// test. Outside any statement a second hit is a reuse, as before.
#[test]
fn same_statement_rereads_are_not_reuse() {
    const CAP: u64 = 2 << 20;
    let dir = test_dirs().remove(0);
    let (e, sink) = reuse_engine(dir.path(), CAP);
    let hot = write_pages(e.data(), 32);
    let cold = write_pages(e.data(), 4 * CAP / PAGE_BYTES);
    let resident_before = resident_count(&e, 0..hot.start);
    let base = sink.snapshot();
    in_statement(|| {
        for _ in 0..10 {
            for p in hot.clone() {
                check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
            }
        }
    });
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_eq!(m.counter(PAGE_FAULTS), 32, "{m}");
    assert_eq!(m.counter(REREADS_SAME_STATEMENT), 32 * 9, "{m}");
    assert_eq!(m.counter(HITS), 32 * 9, "{m}");
    let base = sink.snapshot();
    in_statement(|| {
        for p in cold.clone() {
            drop(e.pool().fetch(p).unwrap());
        }
    });
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_split(&m);
    assert_eq!(resident_count(&e, hot.clone()), 0, "{m}");
    let loaded = hot.clone().chain(cold.clone());
    let beyond = (hot.clone().count() + cold.clone().count()) as u64 - resident_count(&e, loaded);
    let (unused, reused) = (m.counter(EVICTED_UNUSED), m.counter(EVICTED_REUSED));
    assert!(reused <= resident_before, "{m}");
    assert!(unused >= beyond, "{unused} unused, {beyond} beyond the cap");
    assert!(unused - beyond <= resident_before, "{m}");
    // Outside a statement: the second read of a page is a reuse.
    let p = cold.start;
    drop(e.pool().fetch(p).unwrap());
    drop(e.pool().fetch(p).unwrap());
    let (pinned, _) = e.pool().resident(p).unwrap();
    let owner = e.pool().frames[pinned.frame as usize]
        .owner
        .load(Ordering::Relaxed);
    assert_eq!(owner, REUSED);
}

#[test]
fn hits_and_misses_are_counted_and_published() {
    for dir in test_dirs() {
        let (e, sink) = engine(dir.path(), crate::test_support::no_flush(), 16 << 20);
        // What open read (TS-13 step 7) was published by its checkpoint.
        let base = sink.snapshot();
        let pages = write_pages(e.data(), 100);
        for _ in 0..2 {
            for p in pages.clone() {
                check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
            }
        }
        e.pool().publish_metrics();
        let abs = sink.snapshot();
        let m = abs.since(&base);
        assert_eq!(m.counter(PAGE_FAULTS), 100);
        assert_eq!(m.counter(HITS), 100);
        assert_eq!(m.counter(EVICTIONS), 0);
        assert_split(&m);
        assert_eq!(m.gauge(ACCOUNTED_BYTES), Some(e.accountant().used()));
        e.pool().publish_metrics();
        assert_eq!(sink.snapshot().since(&abs).counter(HITS), 0, "deltas only");
    }
}

lpg_test! {
    /// FR-STO-001: data ten times larger than the memory cap is served intact,
    /// with accounted bytes within the cap.
    fn pages_worth_ten_times_the_cap_are_returned_intact(ctx) {
        const CAP: u64 = 2 << 20;
        for dir in test_dirs() {
            let (e, sink) = engine(dir.path(), crate::test_support::no_flush(), CAP);
            let base = sink.snapshot();
            let n = 10 * CAP / PAGE_BYTES;
            let pages = write_pages(e.data(), n);
            // The same stream in each directory.
            let mut rng = ctx.stream("fetches");
            for round in 0..3 {
                for i in pages.clone() {
                    let p = if round == 1 {
                        rng.random_range(pages.clone())
                    } else {
                        i
                    };
                    check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
                    assert!(e.accountant().used() <= CAP);
                }
            }
            assert!(e.accountant().peak() <= CAP);
            e.pool().publish_metrics();
            let m = sink.snapshot().since(&base);
            assert!(m.counter(EVICTIONS) > 2 * n, "{m}");
            assert_split(&m);
            assert_eq!(m.counter(HITS) + m.counter(PAGE_FAULTS), 3 * n);
        }
    }
}

lpg_test! {
    /// TS-08: 16 threads fetching pages and reserving memory never push the
    /// accounted bytes above the cap; every successful reservation checks it.
    fn sixteen_threads_fetching_and_reserving_stay_within_the_cap(ctx) {
        const CAP: u64 = 4 << 20;
        let dir = test_dirs().remove(0);
        let (e, _) = engine(dir.path(), crate::test_support::no_flush(), CAP);
        let pages = write_pages(e.data(), 3 * CAP / PAGE_BYTES);
        let ok = AtomicU64::new(0);
        let refused = AtomicU64::new(0);
        std::thread::scope(|s| {
            for t in 0..16u64 {
                let (e, pages, ok, refused) = (&e, pages.clone(), &ok, &refused);
                let mut rng = ctx.stream(&format!("thread-{t}"));
                s.spawn(move || {
                    let mut held = Vec::new();
                    for i in 0..3000 {
                        let p = rng.random_range(pages.clone());
                        match e.pool().fetch(p) {
                            Ok(page) => check(&page.read().unwrap(), p),
                            // Other threads' reservations can leave the pool at
                            // its floor with every frame pinned.
                            Err(Error::MemoryLimit { .. }) => {
                                refused.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(other) => panic!("{other}"),
                        }
                        if i % 10 == 0 {
                            match e.pool().reserve(rng.random_range(1..=256 << 10)) {
                                Ok(r) => {
                                    assert!(e.accountant().used() <= CAP);
                                    ok.fetch_add(1, Ordering::Relaxed);
                                    held.push(r);
                                }
                                Err(Error::MemoryLimit { .. }) => {
                                    refused.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(other) => panic!("{other}"),
                            }
                            if held.len() > 3 {
                                drop(held.remove(0));
                            }
                        }
                        assert!(e.accountant().used() <= CAP);
                    }
                });
            }
        });
        assert!(
            e.accountant().peak() <= CAP,
            "peak {}",
            e.accountant().peak()
        );
        assert!(ok.load(Ordering::Relaxed) > 0);
        assert!(e.pool().buffer_frames() >= e.pool().floor_frames());
        eprintln!(
            "reservations: {} granted, {} refused; peak {} of {CAP}",
            ok.load(Ordering::Relaxed),
            refused.load(Ordering::Relaxed),
            e.accountant().peak()
        );
    }
}

/// FR-REC-005: a flipped bit fails the read; every later operation fails
/// until the database is reopened.
#[test]
fn flipped_bit_fails_the_read_and_every_later_operation_until_reopen() {
    for dir in test_dirs() {
        let d = dir.path();
        let (e, _) = engine(d, crate::test_support::no_flush(), 16 << 20);
        let pages = write_pages(e.data(), 10);
        let (good, bad) = (pages.start, pages.start + 5);
        check(&e.pool().fetch(good).unwrap().read().unwrap(), good);
        // Flip one bit of `bad` on disk; it is not in the pool.
        let file = FsStorage.open(&d.join(data_name(1))).unwrap();
        let at = bad * PAGE_BYTES + 4000;
        let mut b = [0u8];
        file.read_at(&mut b, at).unwrap();
        file.write_at(&[b[0] ^ 0x04], at).unwrap();
        file.sync_data().unwrap();

        let err = e.pool().fetch(bad).err().unwrap();
        assert!(matches!(err, Error::Corruption(_)), "{err}");
        assert!(matches!(e.pool().fetch(good), Err(Error::Unusable)));
        assert!(matches!(e.pool().fetch(bad), Err(Error::Unusable)));
        assert!(matches!(e.pool().reserve(1), Err(Error::Unusable)));
        assert!(matches!(e.data().ensure(1), Err(Error::Unusable)));
        assert!(matches!(e.check(), Err(Error::Unusable)));
        drop(e);

        let e = Engine::open(
            d,
            crate::test_support::no_flush(),
            16 << 20,
            Arc::new(RecordingSink::default()),
        )
        .unwrap();
        check(&e.pool().fetch(good).unwrap().read().unwrap(), good);
        assert!(matches!(e.pool().fetch(bad), Err(Error::Corruption(_))));
    }
}

/// A hit on a page that is still being read waits for the read, then fails
/// with the latch the failed read set.
#[test]
fn waiter_on_a_failed_load_fails() {
    let dir = test_dirs().remove(0);
    let (e, _) = engine(dir.path(), crate::test_support::no_flush(), 16 << 20);
    let pages = write_pages(e.data(), 2);
    // Page `pages.end` is reserved but never written: its read fails.
    let unwritten = pages.end;
    let first = e.pool().fetch(unwritten);
    assert!(matches!(first, Err(Error::Corruption(_))));
    assert!(matches!(e.pool().fetch(pages.start), Err(Error::Unusable)));
}

/// TS-08, TS-16: a frame whose page LSN is above the durable LSN is never
/// written, however much eviction pressure there is; once its LSN is
/// durable, eviction writes it, and the image on disk is valid.
#[test]
fn frame_with_lsn_above_durable_is_never_written() {
    const CAP: u64 = 1 << 20;
    for dir in test_dirs() {
        let d = dir.path();
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        let (e, _) = engine(d, fault.clone(), CAP);
        let pages = write_pages(e.data(), 4 * CAP / PAGE_BYTES);
        let target = pages.start + 3;
        let target_offset = target * PAGE_BYTES;
        e.durable_lsn().store(50, Ordering::Release);
        {
            let pinned = e.pool().fetch(target).unwrap();
            let mut w = pinned.write().unwrap();
            page::set_lsn(&mut w, 100);
            w[HEADER_LEN] = 0xAB;
        }
        let writes_to_target = || {
            fault
                .calls()
                .iter()
                .filter(|c| matches!(c, Call::WriteAt { offset, .. } if *offset == target_offset))
                .count()
        };
        let before = writes_to_target();
        for _ in 0..3 {
            for p in pages.clone() {
                if p != target {
                    drop(e.pool().fetch(p).unwrap().read().unwrap());
                }
            }
        }
        assert_eq!(
            writes_to_target(),
            before,
            "a non-durable page reached disk"
        );
        {
            let pinned = e.pool().fetch(target).unwrap();
            let r = pinned.read().unwrap();
            assert_eq!((page::lsn(&r), r[HEADER_LEN]), (100, 0xAB), "frame kept");
        }
        // Once the WAL is durable up to its LSN, eviction writes it.
        e.durable_lsn().store(100, Ordering::Release);
        for p in pages.clone() {
            if p != target {
                drop(e.pool().fetch(p).unwrap().read().unwrap());
            }
        }
        assert_eq!(writes_to_target(), before + 1);
        let mut buf = vec![0u8; PAGE_SIZE];
        e.data().read_page(target, &mut buf).unwrap();
        assert_eq!((page::lsn(&buf), buf[HEADER_LEN]), (100, 0xAB));
        assert!(e.check().is_ok());
    }
}

/// Pinned frames are never evicted; with every frame pinned a miss fails
/// with a memory-limit error and leaves the database usable.
#[test]
fn pinned_frames_stay_and_all_pinned_is_a_memory_limit() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let (e, _) = engine(dir.path(), crate::test_support::no_flush(), CAP);
    let pages = write_pages(e.data(), 2 * CAP / PAGE_BYTES);
    let mut pinned = Vec::new();
    let mut next = pages.clone();
    let err = loop {
        let p = next.next().unwrap();
        match e.pool().fetch(p) {
            Ok(page) => pinned.push(page),
            Err(err) => break err,
        }
    };
    assert!(matches!(err, Error::MemoryLimit { .. }), "{err}");
    for (i, page) in pinned.iter().enumerate() {
        check(&page.read().unwrap(), pages.start + i as u64);
    }
    e.check().unwrap();
    drop(pinned);
    let p = pages.end - 1;
    check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
}

/// TS-08: a reservation by another user makes the pool give back clean
/// frames, never below its floor, and the pool keeps serving pages.
#[test]
fn reserve_shrinks_the_pool_down_to_its_floor() {
    const CAP: u64 = 8 << 20;
    let dir = test_dirs().remove(0);
    let (e, _) = engine(dir.path(), crate::test_support::no_flush(), CAP);
    let pages = write_pages(e.data(), 2 * CAP / PAGE_BYTES);
    for p in pages.clone() {
        e.pool().fetch(p).unwrap();
    }
    let full = e.pool().buffer_frames();
    assert!(full > CAP / PAGE_BYTES * 9 / 10, "pool filled to {full}");
    let half = e.pool().reserve(CAP / 2).unwrap();
    assert!(e.pool().buffer_frames() < full);
    let mut held = vec![half];
    while let Ok(r) = e.pool().reserve(256 << 10) {
        held.push(r);
    }
    // The refused request evicted nothing (rmp #244): what is left above
    // the floor is smaller than it; requests of one page take the rest.
    assert!(
        (e.pool().buffer_frames() - e.pool().floor_frames()) * PAGE_BYTES < 256 << 10,
        "{} buffers",
        e.pool().buffer_frames()
    );
    while let Ok(r) = e.pool().reserve(PAGE_BYTES) {
        held.push(r);
    }
    assert_eq!(e.pool().buffer_frames(), e.pool().floor_frames());
    assert!(e.accountant().used() <= CAP);
    for p in pages.clone().step_by(7) {
        check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
    }
    drop(held);
    // Freed memory lets the pool grow again.
    for p in pages.clone() {
        e.pool().fetch(p).unwrap();
    }
    assert!(e.pool().buffer_frames() > e.pool().floor_frames());
}

/// A dirty frame whose LSN is durable is written before it is evicted by a
/// reservation, and clean frames go first.
#[test]
fn reserve_takes_clean_frames_before_dirty_ones() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    // Every write is counted: no cleaner.
    let e = quiet_engine(dir.path(), fault.clone(), CAP, false);
    dirty_residents(&e);
    let pages = write_pages(e.data(), CAP / PAGE_BYTES / 2);
    for p in pages.clone() {
        e.pool().fetch(p).unwrap();
    }
    let dirty = pages.start;
    drop(e.pool().fetch(dirty).unwrap().write().unwrap());
    let writes = || {
        fault
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::WriteAt { .. }))
            .count()
    };
    let before = writes();
    // Free a few clean frames' worth: no write needed.
    let spare = CAP - e.accountant().used();
    let r = e.pool().reserve(spare + 4 * PAGE_BYTES).unwrap();
    assert_eq!(writes(), before);
    drop(r);
    // With every frame dirty (LSN 0, durable), freeing four frames writes
    // four pages.
    for p in pages.clone() {
        drop(e.pool().fetch(p).unwrap().write().unwrap());
    }
    let before = writes();
    let spare = CAP - e.accountant().used();
    let held = e.pool().reserve(spare + 4 * PAGE_BYTES).unwrap();
    assert_eq!(writes(), before + 4);
    drop(held);
    let mut held = Vec::new();
    while let Ok(r) = e.pool().reserve(PAGE_BYTES) {
        held.push(r);
    }
    assert_eq!(e.pool().buffer_frames(), e.pool().floor_frames());
}

/// Task #15: a page copy's reservation takes the clock's first victim,
/// dirty or clean, as a miss does, and never runs the clean-only sweep,
/// which visited and aged the whole frame table on a pool of dirty frames
/// (80.6 % of put time at 10 % cache, laboratory report #15). Here the one
/// clean frame has the highest usage count: the clean-only sweep would age
/// every frame until it could take it, writing nothing; the miss-path
/// sweep takes a dirty frame at usage 0 first and writes it.
#[test]
fn a_page_copy_reservation_takes_the_first_victim_dirty_or_clean() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    // Every write is counted: no cleaner.
    let e = quiet_engine(dir.path(), fault.clone(), CAP, false);
    dirty_residents(&e);
    let pages = write_pages(e.data(), CAP / PAGE_BYTES / 2);
    for p in pages.clone() {
        e.pool().fetch(p).unwrap();
    }
    let clean = pages.start;
    for p in pages.clone().skip(1) {
        drop(e.pool().fetch(p).unwrap().write().unwrap());
    }
    for _ in 0..MAX_USAGE {
        e.pool().fetch(clean).unwrap();
    }
    let writes = || {
        fault
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::WriteAt { .. }))
            .count()
    };
    let spare = CAP - e.accountant().used();
    assert!(e.accountant().try_charge(spare));
    let before = writes();
    let copy = e.pool().reserve_page_copy().unwrap();
    assert_eq!(writes(), before + 1, "a dirty victim was written");
    assert!(e.pool().resident(clean).is_some(), "the clean frame stays");
    drop(copy);
    e.accountant().release(spare);
}

/// TS-08 Cleaner, WAL before data (rmp #84): with the WAL's durable LSN
/// held back (the injected fault: a WAL group whose sync has not
/// completed), the cleaner thread and direct rounds write every dirty frame
/// whose page LSN is durable and never one whose page LSN is above it; each
/// image it wrote carries a durable page LSN. Once the WAL catches up, the
/// held frames are written too.
#[test]
fn the_cleaner_never_writes_a_page_whose_lsn_is_not_durable() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    let e = quiet_engine(dir.path(), fault.clone(), CAP, true);
    let pages = write_pages(e.data(), 4 * CAP / PAGE_BYTES);
    fill(&e, pages.clone());
    e.durable_lsn().store(50, Ordering::Release);
    // Every resident page becomes dirty: odd pages with page LSN 100, not
    // durable; even pages with page LSN 10, durable.
    let mut held = std::collections::HashSet::new();
    let mut durable = std::collections::HashSet::new();
    for p in pages.clone() {
        if let Some((pin, _)) = e.pool().resident(p) {
            let mut w = pin.write().unwrap();
            let lsn = if p % 2 == 1 { 100 } else { 10 };
            page::set_lsn(&mut w, lsn);
            w[HEADER_LEN] = 0xAB;
            if lsn == 100 {
                held.insert(p);
            } else {
                durable.insert(p);
            }
        }
    }
    assert!(
        held.len() > 10 && durable.len() > 10,
        "{held:?} {durable:?}"
    );
    let before_held = writes_at(&fault, &held);
    let before_durable = writes_at(&fault, &durable);
    // Misses drain the free list; the thread and direct rounds refill it.
    let other = write_pages(e.data(), 2 * CAP / PAGE_BYTES);
    for (i, p) in other.clone().enumerate() {
        drop(e.pool().fetch(p).unwrap());
        if i % 8 == 0 {
            e.pool().clean().unwrap();
        }
    }
    e.pool().wake_cleaner();
    let rounds = e.pool().counts.rounds.load(Ordering::Relaxed);
    assert!(eventually(|| e
        .pool()
        .counts
        .rounds
        .load(Ordering::Relaxed)
        > rounds));
    e.check().unwrap();
    assert_eq!(
        writes_at(&fault, &held),
        before_held,
        "a non-durable page was written"
    );
    assert!(
        e.pool().counts.cleaner_writes.load(Ordering::Relaxed) > 0,
        "the cleaner wrote nothing"
    );
    assert!(writes_at(&fault, &durable) > before_durable);
    let mut buf = vec![0u8; PAGE_SIZE];
    for &p in &durable {
        if e.pool().resident(p).is_none() {
            e.data().read_page(p, &mut buf).unwrap();
            assert_eq!((page::lsn(&buf), buf[HEADER_LEN]), (10, 0xAB), "page {p}");
        }
    }
    for &p in &held {
        let (pin, dirty) = e.pool().resident(p).expect("a held frame stays");
        assert!(dirty);
        assert_eq!(page::lsn(&pin.read().unwrap()), 100);
    }
    // Once the WAL is durable up to 100, the held frames are written.
    e.durable_lsn().store(100, Ordering::Release);
    for p in other {
        drop(e.pool().fetch(p).unwrap());
        e.pool().clean().unwrap();
    }
    assert!(writes_at(&fault, &held) > before_held);
    for &p in &held {
        if e.pool().resident(p).is_none() {
            e.data().read_page(p, &mut buf).unwrap();
            assert_eq!((page::lsn(&buf), buf[HEADER_LEN]), (100, 0xAB), "page {p}");
        }
    }
}

/// TS-08 Cleaner, TS-12: a write of the cleaner thread that fails sets the
/// unusable latch, and every later operation fails.
#[test]
fn a_cleaner_write_error_sets_the_unusable_latch() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    let e = quiet_engine(dir.path(), fault.clone(), CAP, true);
    let pages = write_pages(e.data(), 3 * CAP / PAGE_BYTES);
    let n = CAP / PAGE_BYTES;
    fill(&e, pages.start..pages.start + n);
    // The fault is armed while every frame is still clean, so no cleaner
    // write can come before it: a round that the fill woke may still run
    // while the frames below become dirty, and its first write is the
    // failing one.
    let sweeps = e.pool().counts.sweeps.load(Ordering::Relaxed);
    fault.fail_write(fault.count(Kind::WriteAt) + 1);
    // Every mapped frame becomes dirty with a durable page LSN (0), so the
    // cleaner can free a frame only by writing it. A write that has already
    // failed makes the latch refuse the rest.
    for p in 0..e.data().page_count() {
        if let Some((pin, _)) = e.pool().resident(p) {
            drop(pin.write());
        }
    }
    // Misses take only free frames, which they never write, and dirty
    // their page too; the cleaner, woken by each take, must write a frame
    // to refill the list. This thread is the only taker.
    let mut next = pages.start + n..pages.end;
    while e.pool().free_frames() > 0 && e.check().is_ok() {
        let p = next.next().expect("a page not yet loaded");
        match e.pool().fetch(p) {
            Ok(pin) => drop(pin.write()),
            Err(Error::Unusable) => break,
            Err(other) => panic!("{other}"),
        }
    }
    e.pool().wake_cleaner();
    assert!(eventually(|| e.check().is_err()), "the latch was not set");
    assert_eq!(e.pool().counts.sweeps.load(Ordering::Relaxed), sweeps);
    assert_eq!(e.pool().counts.cleaner_writes.load(Ordering::Relaxed), 0);
    assert!(matches!(e.pool().fetch(pages.start), Err(Error::Unusable)));
    assert!(matches!(e.pool().reserve(1), Err(Error::Unusable)));
}

/// TS-08 Cleaner: a round fills the free list up to its target only when
/// the pool cannot grow; while the list holds frames, every miss takes one
/// and runs no sweep; the miss after the last one sweeps.
#[test]
fn misses_take_free_frames_while_the_reserve_holds_some() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    // Rounds are driven here: no cleaner thread.
    let e = quiet_engine(dir.path(), crate::test_support::no_flush(), CAP, false);
    let pages = write_pages(e.data(), 3 * CAP / PAGE_BYTES);
    // A pool that can still grow keeps its pages: the round frees nothing.
    drop(e.pool().fetch(pages.start).unwrap());
    assert_eq!(e.pool().clean().unwrap(), 0);
    assert_eq!(e.pool().free_frames(), 0);
    let n = CAP / PAGE_BYTES;
    fill(&e, pages.start..pages.start + n);
    let cleaned = e.pool().clean().unwrap();
    let target = e.pool().reserve_target();
    // An eighth of the frames with a buffer, below `RESERVE_FRAMES` here.
    assert_eq!(target as u64, e.pool().buffer_frames() / 8);
    assert!(target > 8, "{target}");
    assert_eq!(cleaned, target);
    assert_eq!(e.pool().free_frames(), target);
    let c = &e.pool().counts;
    let (takes, sweeps) = (
        c.free_takes.load(Ordering::Relaxed),
        c.sweeps.load(Ordering::Relaxed),
    );
    let mut next = pages.start + n..pages.end;
    for _ in 0..target {
        let p = next.next().unwrap();
        check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
    }
    assert_eq!(c.free_takes.load(Ordering::Relaxed), takes + target as u64);
    assert_eq!(c.sweeps.load(Ordering::Relaxed), sweeps);
    assert_eq!(e.pool().free_frames(), 0);
    let p = next.next().unwrap();
    check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
    assert_eq!(c.sweeps.load(Ordering::Relaxed), sweeps + 1);
    assert_eq!(c.free_takes.load(Ordering::Relaxed), takes + target as u64);
}

/// TS-08 Cleaner: the thread wakes when misses leave the free list below
/// its target and refills it; a reservation gives back free frames before
/// it evicts a page; the pool serves every page intact meanwhile.
#[test]
fn the_cleaner_thread_refills_the_reserve_after_misses() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let e = quiet_engine(dir.path(), crate::test_support::no_flush(), CAP, true);
    let pages = write_pages(e.data(), 3 * CAP / PAGE_BYTES);
    for p in pages.clone() {
        check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
    }
    let target = (e.pool().buffer_frames() / 8) as usize;
    assert!(
        eventually(|| e.pool().free_frames() == target),
        "free list {} of {target}, headroom {}",
        e.pool().free_frames(),
        e.pool().headroom()
    );
    // With the reserve full, a miss takes a free frame first. A miss during
    // the reads above takes one only if the thread happened to run in
    // between, which depends on scheduling.
    let takes = e.pool().counts.free_takes.load(Ordering::Relaxed);
    let absent = pages
        .clone()
        .find(|&p| e.pool().resident(p).is_none())
        .expect("pages three times the cap are not all resident");
    check(&e.pool().fetch(absent).unwrap().read().unwrap(), absent);
    assert_eq!(
        e.pool().counts.free_takes.load(Ordering::Relaxed),
        takes + 1
    );
    // A reservation takes the free frames' buffers first: no page leaves.
    let resident = || {
        pages
            .clone()
            .filter(|&p| e.pool().resident(p).is_some())
            .count()
    };
    let before = resident();
    let spare = CAP - e.accountant().used();
    let r = e.pool().reserve(spare + PAGE_BYTES).unwrap();
    assert!(resident() <= before);
    drop(r);
    e.check().unwrap();
    assert!(e.accountant().peak() <= CAP);
}

/// TS-08 Ring (rmp #84): a bulk read of pages ten times the pool through a
/// ring keeps a hot set resident (resident-page count) and reuses its own
/// frames; the same read without a ring evicts the hot set.
#[test]
fn a_ring_keeps_the_hot_set_and_a_plain_read_does_not() {
    const CAP: u64 = 2 << 20;
    let dir = test_dirs().remove(0);
    // Without the thread, every eviction below is the read's own.
    let e = quiet_engine(dir.path(), crate::test_support::no_flush(), CAP, false);
    let ring_frames = e.pool().ring_frames();
    assert_eq!(ring_frames, RING_FRAMES);
    let hot = write_pages(e.data(), 16);
    let cold = write_pages(e.data(), 10 * CAP / PAGE_BYTES);
    for _ in 0..MAX_USAGE {
        fill(&e, hot.clone());
    }
    let resident = || {
        hot.clone()
            .filter(|&p| e.pool().resident(p).is_some())
            .count()
    };
    assert_eq!(resident(), hot.clone().count());
    let c = &e.pool().counts;
    let reuses = c.ring_reuses.load(Ordering::Relaxed);
    let mut ring = Ring::default();
    for _ in 0..2 {
        // The hot pages first: hits of the bulk read, outside its ring.
        for p in hot.clone().chain(cold.clone()) {
            let pin = e.pool().fetch_in(p, Some(&mut ring)).unwrap();
            check(&pin.read().unwrap(), p);
        }
    }
    assert_eq!(
        resident(),
        hot.clone().count(),
        "the ring evicted hot pages"
    );
    let n = cold.clone().count() as u64;
    assert!(
        c.ring_reuses.load(Ordering::Relaxed) - reuses >= 2 * n - ring_frames as u64,
        "{} reuses",
        c.ring_reuses.load(Ordering::Relaxed) - reuses
    );
    // A hit of the bulk read leaves the page's usage as it is; a plain hit
    // raises it.
    let usage = |pin: &PinnedPage<'_>| pin.frame().usage.load(Ordering::Relaxed);
    let pin = e.pool().fetch_in(hot.start, Some(&mut ring)).unwrap();
    pin.frame().usage.store(1, Ordering::Relaxed);
    drop(pin);
    let pin = e.pool().fetch_in(hot.start, Some(&mut ring)).unwrap();
    assert_eq!(usage(&pin), 1);
    drop(pin);
    assert_eq!(usage(&e.pool().fetch(hot.start).unwrap()), 2);
    // Control: the same read without a ring evicts the hot set.
    for p in cold.clone() {
        drop(e.pool().fetch(p).unwrap());
    }
    assert_eq!(resident(), 0, "the control read kept hot pages");
}

/// TS-08 Ring: once the ring is full, its oldest frame is reused after
/// its write when it is dirty with a durable page LSN; when its page LSN is
/// not durable, or another reader used it, it leaves the ring unwritten and
/// its page stays. The pool here can grow, so replacement frames come from
/// growth and no sweep interferes.
#[test]
fn a_dirty_or_shared_ring_frame_is_written_first_or_dropped() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    let e = quiet_engine(dir.path(), fault.clone(), CAP, false);
    let pages = write_pages(e.data(), 4 * CAP / PAGE_BYTES);
    let k = e.pool().ring_frames() as u64;
    let mut ring = Ring::default();
    let mut next = pages.clone();
    let loaded: Vec<u64> = (0..k).map(|_| next.next().unwrap()).collect();
    for &p in &loaded {
        drop(e.pool().fetch_in(p, Some(&mut ring)).unwrap());
    }
    e.durable_lsn().store(50, Ordering::Release);
    let (held, durable, shared) = (loaded[0], loaded[1], loaded[2]);
    for (p, lsn) in [(held, 100), (durable, 10)] {
        let (pin, _) = e.pool().resident(p).unwrap();
        page::set_lsn(&mut pin.write().unwrap(), lsn);
        // `resident` counts a use; the ring's own reader made none.
        pin.frame().usage.store(0, Ordering::Relaxed);
    }
    drop(e.pool().fetch(shared).unwrap());
    let c = &e.pool().counts;
    let (reuses, drops, sweeps) = (
        c.ring_reuses.load(Ordering::Relaxed),
        c.ring_drops.load(Ordering::Relaxed),
        c.sweeps.load(Ordering::Relaxed),
    );
    let one = |p: u64| std::collections::HashSet::from([p]);
    let (w_held, w_durable) = (
        writes_at(&fault, &one(held)),
        writes_at(&fault, &one(durable)),
    );
    for _ in 0..3 {
        let p = next.next().unwrap();
        check(
            &e.pool()
                .fetch_in(p, Some(&mut ring))
                .unwrap()
                .read()
                .unwrap(),
            p,
        );
    }
    assert_eq!(c.ring_drops.load(Ordering::Relaxed), drops + 2);
    assert_eq!(c.ring_reuses.load(Ordering::Relaxed), reuses + 1);
    assert_eq!(c.sweeps.load(Ordering::Relaxed), sweeps);
    // Not durable: dropped, unwritten, still resident and dirty.
    assert_eq!(writes_at(&fault, &one(held)), w_held);
    let (pin, dirty) = e.pool().resident(held).unwrap();
    assert!(dirty);
    assert_eq!(page::lsn(&pin.read().unwrap()), 100);
    drop(pin);
    // Durable: written once, then its frame reused.
    assert_eq!(writes_at(&fault, &one(durable)), w_durable + 1);
    assert!(e.pool().resident(durable).is_none());
    let mut buf = vec![0u8; PAGE_SIZE];
    e.data().read_page(durable, &mut buf).unwrap();
    assert_eq!(page::lsn(&buf), 10);
    // Used by another reader: dropped, its page stays.
    assert!(e.pool().resident(shared).is_some());
    e.check().unwrap();
}

/// `loom` model of the free-list hand-off (TS-08 Cleaner, TS-30 R11): a
/// cleaner claims frames as its sweep does and puts them on the free list
/// while two threads that miss take a free frame or, if none, claim one by
/// the sweep's compare-and-swap. Under every interleaving no frame has two
/// owners at once, every frame ends either on the list or with one owner,
/// and the wake of a taker is never lost: the cleaner, which waits for
/// exactly one wake, always finishes its round.
#[cfg(loom)]
#[test]
fn loom_free_list_hand_off_gives_each_frame_one_owner() {
    use crate::sync::atomic::AtomicU32;
    // Four threads, two mutexes and a condition variable: preemptions are
    // bounded as in the WAL models (`loom` 0.7.2 `src/model.rs`,
    // `preemption_bound`). The unbounded search also passes (623.7 s,
    // rmp #84 TEST comment).
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(3);
    b.check(|| {
        const N: usize = 2;
        let frames: Arc<[Frame]> = (0..N)
            .map(|_| {
                let f = Frame::empty();
                f.pins.store(0, Ordering::Relaxed);
                f
            })
            .collect();
        let owners: Arc<[AtomicU32]> = (0..N).map(|_| AtomicU32::new(0)).collect();
        let reserve = Arc::new(Reserve::new(N));
        let own = |owners: &[AtomicU32], i: usize| {
            assert_eq!(owners[i].fetch_add(1, Ordering::SeqCst), 0, "frame {i}");
        };
        let cleaner = {
            let (frames, owners, reserve) = (frames.clone(), owners.clone(), reserve.clone());
            loom::thread::spawn(move || {
                assert!(reserve.wait(false));
                for i in 0..N {
                    let f = &frames[i];
                    if f.pins
                        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        own(&owners, i);
                        owners[i].fetch_sub(1, Ordering::SeqCst);
                        reserve.put(f, i as u32);
                    }
                }
            })
        };
        let taker = |frames: Arc<[Frame]>, owners: Arc<[AtomicU32]>, reserve: Arc<Reserve>| {
            move || {
                if let Some(i) = reserve.take(&frames) {
                    own(&owners, i as usize);
                    return;
                }
                for i in 0..N {
                    if frames[i]
                        .pins
                        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        own(&owners, i);
                        return;
                    }
                }
            }
        };
        let a = loom::thread::spawn(taker(frames.clone(), owners.clone(), reserve.clone()));
        let b = loom::thread::spawn(taker(frames.clone(), owners.clone(), reserve.clone()));
        a.join().unwrap();
        b.join().unwrap();
        cleaner.join().unwrap();
        let listed = reserve.lock_list().clone();
        for i in 0..N {
            let on_list = listed.contains(&(i as u32));
            let owned = owners[i].load(Ordering::SeqCst);
            let pins = frames[i].pins.load(Ordering::SeqCst);
            assert!(
                (on_list && owned == 0 && pins == FREE)
                    || (!on_list && owned == 1 && pins == 1)
                    || (!on_list && owned == 0 && pins == 0),
                "frame {i}: listed {on_list}, owners {owned}, pins {pins}"
            );
        }
    });
}

/// Fills the cap of `e` with reservations, so that the pool shrinks to its
/// floor and the accountant has no free byte, then gives back `free`
/// pages. Returns the reservations.
fn starve(e: &Engine, free: u64) -> Vec<Reservation> {
    let mut hog = Vec::new();
    while let Ok(r) = e.pool().reserve(PAGE_BYTES) {
        hog.push(r);
    }
    assert_eq!(e.pool().buffer_frames(), e.pool().floor_frames());
    for _ in 0..free {
        drop(hog.pop().expect("a page to give back"));
    }
    hog
}

/// Need of the credits of the admission tests, in frames.
const NEED: u64 = 4;

/// A starved engine, its reservations, a frame credit and its test pages
/// ([`credit_engine`]).
type CreditEngine = (
    tempfile::TempDir,
    Engine,
    Vec<Reservation>,
    Reservation,
    std::ops::Range<u64>,
);

/// A starved quiet engine at a 1 MiB cap with 64 test pages, and a frame
/// credit reserved for [`NEED`] frames and [`SYSTEM_PINS`] beyond the
/// floor, plus `spare` frames other threads may pin beside it; `free`
/// pages of the cap stay unreserved.
fn credit_engine(spare: u64, free: u64) -> CreditEngine {
    let dir = test_dirs().remove(0);
    let e = quiet_engine(dir.path(), crate::test_support::no_flush(), 1 << 20, false);
    let pages = write_pages(e.data(), 64);
    let floor = e.pool().floor_frames();
    let credit = NEED + SYSTEM_PINS + spare - floor;
    let hog = starve(&e, credit + free);
    let r = e.pool().reserve(credit * PAGE_BYTES).unwrap();
    (dir, e, hog, r, pages)
}

/// The owner of a credit pins `n` pages at once and then unpins them,
/// after its activation, so that the pool grows pages of the credit into
/// buffers that other threads can then pin (a large commit's apply leaves
/// its frames so). The owner is never refused within its need.
fn grow_credit(pool: &Pool, pages: &std::ops::Range<u64>, n: u64) {
    let held: Vec<_> = (pages.start + 40..pages.start + 40 + n)
        .map(|p| pool.fetch(p).unwrap())
        .collect();
    drop(held);
}

/// rmp #137: while a frame credit is set, another thread's pins are
/// admitted only while the owner still reaches its need: two pins fit
/// beside a credit with two spare frames, a third is refused with the
/// memory-limit error until one goes, and another user's reservation
/// cannot free a buffer. The owner meanwhile pins its [`NEED`] distinct
/// pages. Once the credit is cleared, the other thread pins freely again.
#[test]
fn a_frame_credit_admits_other_threads_pins_only_beside_its_need() {
    let (_dir, e, _hog, r, pages) = credit_engine(2, 0);
    e.pool().set_frame_credit(r, NEED).unwrap();
    let pool = e.pool();
    let frames = {
        let g = pool.lock_growth();
        g.buffers + g.credit_pages()
    };
    grow_credit(pool, &pages, frames);
    assert_eq!(pool.lock_growth().credit_pages(), 0);
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let start = pages.start;
    std::thread::scope(|s| {
        s.spawn(move || {
            let a = pool.fetch(start).unwrap();
            let b = pool.fetch(start + 1).unwrap();
            let refused = pool.fetch(start + 2).err().unwrap();
            assert!(matches!(refused, Error::MemoryLimit { .. }), "{refused}");
            assert!(matches!(
                pool.reserve(PAGE_BYTES),
                Err(Error::MemoryLimit { .. })
            ));
            drop(a);
            let c = pool.fetch(start + 2).unwrap();
            check(&c.read().unwrap(), start + 2);
            held_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            drop((b, c));
        });
        held_rx.recv().unwrap();
        // The owner, beside the other thread's two pins.
        let mine: Vec<_> = (10..10 + NEED)
            .map(|i| pool.fetch(pages.start + i).unwrap())
            .collect();
        for (i, pin) in mine.iter().enumerate() {
            check(&pin.read().unwrap(), pages.start + 10 + i as u64);
        }
        done_tx.send(()).unwrap();
    });
    assert_eq!(pool.counts.refused.load(Ordering::Relaxed), 1);
    assert!(pool.counts.admitted.load(Ordering::Relaxed) >= 3);
    assert_eq!(pool.pins.sum(), 0, "a pin was not uncounted");
    pool.clear_frame_credit();
    std::thread::scope(|s| {
        s.spawn(|| {
            let held: Vec<_> = (20..20 + NEED + 3)
                .map(|i| pool.fetch(pages.start + i).unwrap())
                .collect();
            drop(held);
        });
    });
    assert_eq!(pool.counts.refused.load(Ordering::Relaxed), 1);
    assert!(!e.core().health.is_unusable());
}

/// rmp #670: a walk from page to page holds one pin and one admission all
/// along. Beside a credit with one spare frame it passes over every page and
/// is never refused, while a second pin is; each page it leaves is unpinned,
/// and the count ends with the walk, also when the walk ends in an error or
/// began before the credit.
#[test]
fn a_walk_from_page_to_page_is_admitted_once() {
    let (_dir, e, _hog, r, pages) = credit_engine(1, 0);
    let pool = e.pool();
    let (began_tx, began_rx) = std::sync::mpsc::channel();
    let (set_tx, set_rx) = std::sync::mpsc::channel::<()>();
    let start = pages.start;
    std::thread::scope(|s| {
        s.spawn(move || {
            let mut pin = pool.fetch(start).unwrap();
            began_tx.send(()).unwrap();
            set_rx.recv().unwrap();
            for p in start + 1..start + 30 {
                let left = pin.frame;
                pin = pin.release_and_fetch(p, None).unwrap();
                check(&pin.read().unwrap(), p);
                assert_eq!(pool.pins.sum(), 1, "page {p}");
                assert!(
                    left == pin.frame
                        || pool.frames[left as usize].pins.load(Ordering::Relaxed) != 1
                );
                if p % 7 == 0 {
                    let refused = pool.fetch(start + 40).err().unwrap();
                    assert!(matches!(refused, Error::MemoryLimit { .. }), "{refused}");
                }
            }
            let misses = || -> u64 {
                pool.shards
                    .iter()
                    .map(|s| s.misses.load(Ordering::Relaxed))
                    .sum()
            };
            let before = misses();
            let err = pin.release_and_fetch(u64::MAX, None).err().unwrap();
            assert_eq!(misses(), before, "a page outside the file took a frame");
            assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
            assert_eq!(pool.pins.sum(), 0, "a failed walk kept its count");
        });
        began_rx.recv().unwrap();
        pool.set_frame_credit(r, NEED).unwrap();
        grow_credit(pool, &pages, NEED);
        set_tx.send(()).unwrap();
    });
    assert_eq!(pool.pins.sum(), 0);
    pool.clear_frame_credit();
    assert!(
        pool.frames
            .iter()
            .all(|f| matches!(f.pins.load(Ordering::Relaxed), 0 | FREE | EMPTY))
    );
}

/// rmp #137: a pin that does not fit beside a frame credit takes one more
/// buffer when the accountant has a free page, which pays for it, and is
/// refused once there is none.
#[test]
fn a_pin_beside_a_full_credit_takes_one_more_buffer_if_memory_is_free() {
    let (_dir, e, _hog, r, pages) = credit_engine(0, 1);
    let pool = e.pool();
    pool.set_frame_credit(r, NEED).unwrap();
    let before = pool.buffer_frames();
    std::thread::scope(|s| {
        s.spawn(|| {
            let a = pool.fetch(pages.start).unwrap();
            check(&a.read().unwrap(), pages.start);
            assert_eq!(pool.buffer_frames(), before + 1);
            let refused = pool.fetch(pages.start + 1).err().unwrap();
            assert!(matches!(refused, Error::MemoryLimit { .. }), "{refused}");
        });
    });
    assert_eq!(pool.counts.admitted.load(Ordering::Relaxed), 1);
    assert_eq!(pool.counts.refused.load(Ordering::Relaxed), 1);
    pool.clear_frame_credit();
}

/// rmp #137: pins taken before a frame credit is set count from the
/// start. With no spare frame and no free memory, the activation waits
/// while such a pin stays and succeeds once it goes; if it stays, the
/// activation fails with the memory-limit error after about one second,
/// gives the credit's memory back and lets other threads pin freely.
#[test]
fn a_frame_credit_waits_for_earlier_pins_and_fails_if_they_stay() {
    let (_dir, e, _hog, r, pages) = credit_engine(0, 0);
    let pool = e.pool();
    let (pinned_tx, pinned_rx) = std::sync::mpsc::channel();
    std::thread::scope(|s| {
        s.spawn(|| {
            let pin = pool.fetch(pages.start).unwrap();
            pinned_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(pin);
        });
        pinned_rx.recv().unwrap();
        pool.set_frame_credit(r, NEED).unwrap();
    });
    assert!(pool.counts.activation_waits.load(Ordering::Relaxed) > 0);
    pool.clear_frame_credit();
    let r = pool
        .reserve((NEED + SYSTEM_PINS - pool.floor_frames()) * PAGE_BYTES)
        .unwrap();
    let used = e.accountant().used();
    let (pinned_tx, pinned_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let start = pages.start;
    std::thread::scope(|s| {
        s.spawn(move || {
            let pin = pool.fetch(start + 1).unwrap();
            pinned_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            drop(pin);
        });
        pinned_rx.recv().unwrap();
        let bytes = r.bytes();
        let err = pool.set_frame_credit(r, NEED).err().unwrap();
        assert!(matches!(err, Error::MemoryLimit { .. }), "{err}");
        assert_eq!(e.accountant().used(), used - bytes, "the credit was kept");
        done_tx.send(()).unwrap();
    });
    std::thread::scope(|s| {
        s.spawn(|| drop(pool.fetch(pages.start + 2).unwrap()));
    });
    assert_eq!(pool.counts.refused.load(Ordering::Relaxed), 0);
    assert!(!e.core().health.is_unusable());
}

/// `loom` model of pin admission against a credit's activation (rmp #137,
/// TS-30 R11): two threads pin on the fast path or through admission while
/// a third sets a credit that leaves one spare frame of three buffers.
/// Under every interleaving, once the activation succeeds the frames the
/// other threads hold never pass the spare one: a pin counted before the
/// guard is seen by the activation's sum, and one taken after goes through
/// admission.
#[cfg(loom)]
#[test]
fn loom_pin_admission_never_takes_a_credit_owners_frames() {
    use crate::sync::atomic::{AtomicBool, AtomicU64};
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(3);
    b.check(|| {
        const BUFFERS: u64 = 3;
        const NEED: u64 = 2;
        let pins = Arc::new(Pins::new());
        let growth = Arc::new(Mutex::new(Growth::with_buffers(BUFFERS)));
        let active = Arc::new(AtomicBool::new(false));
        let held = Arc::new(AtomicU64::new(0));
        let pinner = |stripe: u32| {
            let (pins, growth, active, held) =
                (pins.clone(), growth.clone(), active.clone(), held.clone());
            move || {
                let counted =
                    pins.count_unguarded(stripe) || pins.admit(&growth.lock().unwrap(), stripe);
                if counted {
                    held.fetch_add(1, Ordering::SeqCst);
                    // The frames held now, once the credit is active.
                    if active.load(Ordering::SeqCst) {
                        let n = held.load(Ordering::SeqCst);
                        assert!(n <= BUFFERS - NEED, "{n} frames pinned beside the credit");
                    }
                    held.fetch_sub(1, Ordering::SeqCst);
                    pins.lower(stripe);
                }
            }
        };
        let a = loom::thread::spawn(pinner(0));
        let b = loom::thread::spawn(pinner(1));
        {
            let mut g = growth.lock().unwrap();
            g.need = NEED;
            pins.arm();
            if g.covers(pins.sum()) {
                active.store(true, Ordering::SeqCst);
                // Pins already held are within the spare frame.
                assert!(held.load(Ordering::SeqCst) <= BUFFERS - NEED);
            } else {
                pins.disarm();
                g.need = 0;
            }
        }
        a.join().unwrap();
        b.join().unwrap();
        assert_eq!(pins.sum(), 0);
    });
}

/// `shuttle` schedules of pin admission in a real pool (rmp #137, TS-30):
/// a starved pool, a frame credit of [`NEED`] frames with one spare, two
/// threads that eight times pin and hold four pages each, and a third reserving memory for
/// another user, under 1 000 random schedules. Whenever the activation
/// succeeds, the owner pins [`NEED`] + [`SYSTEM_PINS`] pages at once,
/// growing its credit into buffers the other threads may then pin
/// ([`grow_credit`]), and then its [`NEED`] distinct pages, without a
/// refusal;
/// the other threads succeed or get the memory-limit error; the database
/// stays usable and no pin stays counted.
#[cfg(all(shuttle, not(loom)))]
#[test]
fn shuttle_pin_admission_keeps_a_credit_owners_frames() {
    crate::test_support::concurrent::check_random(
        || {
            let (_dir, e, hog, r, pages) = credit_engine(1, 0);
            let pool = e.pool();
            ::shuttle::thread::scope(|s| {
                for t in 0..2u64 {
                    let pages = pages.clone();
                    s.spawn(move || {
                        for _ in 0..8 {
                            let mut held = Vec::new();
                            for i in 0..4 {
                                match pool.fetch(pages.start + 20 + 4 * t + i) {
                                    Ok(pin) => held.push(pin),
                                    Err(Error::MemoryLimit { .. }) => {}
                                    Err(x) => panic!("{x}"),
                                }
                                ::shuttle::thread::yield_now();
                            }
                            for _ in 0..4 {
                                ::shuttle::thread::yield_now();
                            }
                        }
                    });
                }
                s.spawn(|| match pool.reserve(PAGE_BYTES) {
                    Ok(_) | Err(Error::MemoryLimit { .. }) => {}
                    Err(x) => panic!("{x}"),
                });
                match pool.set_frame_credit(r, NEED) {
                    Ok(()) => {
                        grow_credit(pool, &pages, NEED + SYSTEM_PINS);
                        let mine: Vec<_> = (0..NEED)
                            .map(|i| pool.fetch(pages.start + i).unwrap())
                            .collect();
                        drop(mine);
                        pool.clear_frame_credit();
                    }
                    Err(Error::MemoryLimit { .. }) => {}
                    Err(x) => panic!("{x}"),
                }
            });
            assert!(!e.core().health.is_unusable());
            assert_eq!(pool.pins.sum(), 0);
            drop(hog);
            e.close().unwrap();
        },
        1000,
    );
}

/// rmp #197 AC 1 (DECISION 1708): a query's scan of a node tree larger
/// than the cap. The scan re-reads each page many times after loading it
/// (a leaf per batch, a node record per row); those hits are
/// same-statement re-reads, so the pages it loads and evicts count as
/// unused: `evicted_unused` is close to the pages it loaded beyond the
/// pool's frames. The figures are printed (`--nocapture`) for the task's
/// log. The split adds up to the evictions.
#[test]
fn a_query_scan_beyond_the_cap_reports_its_evictions() {
    use crate::query::exec::tests::support::rows;
    const CAP: u64 = 4 << 20;
    let dir = test_dirs().remove(0);
    let (e, sink) = reuse_engine(dir.path(), CAP);
    let pad = "x".repeat(120);
    for chunk in 0..6 {
        rows(
            &e,
            &format!(
                "FOR i IN [{}] INSERT (:S {{k: i, v: '{pad}'}})",
                (chunk * 5000..(chunk + 1) * 5000)
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    e.checkpoint().unwrap();
    let base = sink.snapshot();
    let r = rows(&e, "MATCH (n:S) RETURN count(n.v) AS c");
    assert_eq!(r, vec![vec![crate::types::Value::Int(30_000)]]);
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_split(&m);
    let (faults, hits) = (m.counter(PAGE_FAULTS), m.counter(HITS));
    let rereads = m.counter(REREADS_SAME_STATEMENT);
    let (ev, unused, reused) = (
        m.counter(EVICTIONS),
        m.counter(EVICTED_UNUSED),
        m.counter(EVICTED_REUSED),
    );
    let frames = e.pool().buffer_frames();
    let beyond = faults.saturating_sub(frames);
    eprintln!(
        "SCAN cap {CAP} B, frames {frames}: page faults {faults}, hits {hits}, \
         rereads_same_statement {rereads}, evictions {ev}, evicted_unused {unused}, \
         evicted_reused {reused}, loaded beyond the frames {beyond}"
    );
    assert!(beyond > 0 && ev > 0, "the scan stayed within the cap: {m}");
    // Close: within 10 % of the pages loaded beyond the frames.
    assert!(
        unused.abs_diff(beyond) * 10 <= beyond,
        "{unused} unused, {beyond} loaded beyond the frames: {m}"
    );
    // Each page the scan loads is re-read many times by the scan (measured
    // 2026-12-14: 64 423 re-reads for 541 faults); the other hits are on
    // pages loaded by the inserts, before the scan, which count as reuse.
    assert!(rereads <= hits && rereads >= 10 * faults, "{m}");
}

/// rmp #197 AC 2 (DECISION 1708): repeated reads of a working set below
/// the cap, one statement each, evict nothing, so `evicted_unused` is 0;
/// the split adds up to the evictions.
#[test]
fn repeated_reads_across_statements_under_the_cap_evict_nothing() {
    use crate::query::exec::tests::support::rows;
    let dir = test_dirs().remove(0);
    let (e, sink) = reuse_engine(dir.path(), 16 << 20);
    rows(
        &e,
        "FOR i IN [0, 1, 2, 3, 4, 5, 6, 7, 8, 9] INSERT (:P {k: i})",
    );
    e.checkpoint().unwrap();
    let base = sink.snapshot();
    for i in 0..40 {
        let r = rows(
            &e,
            &format!("MATCH (n:P {{k: {}}}) RETURN n.k AS k", i % 10),
        );
        assert_eq!(r.len(), 1);
    }
    e.pool().publish_metrics();
    let m = sink.snapshot().since(&base);
    assert_split(&m);
    assert!(m.counter(HITS) > 0, "{m}");
    assert_eq!(m.counter(EVICTIONS), 0, "{m}");
    assert_eq!(m.counter(EVICTED_UNUSED), 0, "{m}");
}

lpg_test! {
    /// rmp #244: a reservation that the free bytes and every buffer above
    /// the floor cannot cover fails with the memory-limit error at once:
    /// the cached pages, the buffers, the accounted bytes and the eviction
    /// counters are unchanged. One that they can cover still shrinks the
    /// pool to its floor and succeeds.
    fn a_reservation_that_cannot_fit_evicts_nothing(ctx) {
        const CAP: u64 = 8 << 20;
        let dir = test_dirs().remove(0);
        let (e, sink) = reuse_engine(dir.path(), CAP);
        let pages = write_pages(e.data(), 2 * CAP / PAGE_BYTES);
        fill(&e, pages.clone());
        let buffers = e.pool().buffer_frames();
        assert!(buffers > e.pool().floor_frames() + 100, "{buffers}");
        let cached: Vec<u64> = pages
            .clone()
            .filter(|&p| e.pool().resident(p).is_some())
            .collect();
        let used = e.accountant().used();
        let fits = (e.accountant().cap() - used) + (buffers - e.pool().floor_frames()) * PAGE_BYTES;
        e.pool().publish_metrics();
        let base = sink.snapshot();
        let mut rng = ctx.stream("sizes");
        for _ in 0..8 {
            let bytes = fits + rng.random_range(1..=CAP);
            match e.pool().reserve(bytes) {
                Err(Error::MemoryLimit { requested }) => assert_eq!(requested, bytes),
                other => panic!("{bytes} bytes: {other:?}"),
            }
        }
        e.pool().publish_metrics();
        let m = sink.snapshot().since(&base);
        assert_eq!(m.counter(EVICTIONS), 0, "{m}");
        assert_eq!(m.counter(EVICTED_UNUSED), 0, "{m}");
        assert_eq!(e.pool().buffer_frames(), buffers);
        assert_eq!(e.accountant().used(), used);
        assert!(cached.iter().all(|&p| e.pool().resident(p).is_some()));
        // The largest request that fits at the floor still succeeds.
        let r = e.pool().reserve(fits).unwrap();
        assert_eq!(e.pool().buffer_frames(), e.pool().floor_frames());
        assert!(e.accountant().used() <= CAP);
        drop(r);
    }
}

/// rmp #244: a take wakes the cleaner when it leaves the free list at or
/// below half the last round's target (empty included), or finds it
/// empty, and never when
/// the highest target is 0; a take above the watermark sends no wake.
#[test]
fn takes_wake_the_cleaner_at_the_low_watermark_or_when_empty() {
    const N: usize = 16;
    let frames: Vec<Frame> = (0..N)
        .map(|_| {
            let f = Frame::empty();
            f.pins.store(1, Ordering::Relaxed);
            f
        })
        .collect();
    let reserve = Reserve::new(N);
    for (i, f) in frames.iter().enumerate() {
        reserve.put(f, i as u32);
    }
    let wakes = || reserve.wakes.load(std::sync::atomic::Ordering::Relaxed);
    // Each wake is consumed as the cleaner's round would, so that the next
    // one is sent rather than absorbed by a pending wake.
    let consume = || assert!(reserve.wait(false));
    // Takes that leave 15 to 9 frames: above half of 16.
    for _ in 0..N - N / 2 - 1 {
        assert!(reserve.take(&frames).is_some());
    }
    assert_eq!(wakes(), 0);
    // 8 left: at the watermark.
    assert!(reserve.take(&frames).is_some());
    assert_eq!(wakes(), 1);
    consume();
    // A stale target of 0 (a round of a smaller pool): only a take that
    // empties the list, or finds it empty, wakes.
    reserve.target.store(0, Ordering::Relaxed);
    for _ in 0..N / 2 - 1 {
        assert!(reserve.take(&frames).is_some());
    }
    assert_eq!(wakes(), 1);
    assert!(reserve.take(&frames).is_some());
    assert_eq!(wakes(), 2);
    consume();
    assert!(reserve.take(&frames).is_none());
    assert_eq!(wakes(), 3);
    consume();
    // No target at all: no wake, as before.
    let none = Reserve::new(0);
    assert!(none.take(&frames).is_none());
    assert_eq!(none.wakes.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// rmp #244: with the cleaner thread running, misses that drain the free
/// list below its watermark wake it, it refills the list, and every miss
/// meanwhile is served intact, taking a free frame or sweeping itself
/// when the list is empty, never waiting for the cleaner. Fewer wakes
/// than misses are sent.
#[test]
fn misses_below_the_watermark_wake_the_cleaner_and_never_wait() {
    const CAP: u64 = 1 << 20;
    let dir = test_dirs().remove(0);
    let e = quiet_engine(dir.path(), crate::test_support::no_flush(), CAP, true);
    let pages = write_pages(e.data(), 8 * CAP / PAGE_BYTES);
    let n = CAP / PAGE_BYTES;
    fill(&e, pages.start..pages.start + n);
    let target = (e.pool().buffer_frames() / 8) as usize;
    assert!(target > 8, "{target}");
    e.pool().wake_cleaner();
    assert!(eventually(|| e.pool().free_frames() == target));
    let wakes = e.pool().cleaner_wakes();
    let misses = pages.end - (pages.start + n);
    for p in pages.start + n..pages.end {
        check(&e.pool().fetch(p).unwrap().read().unwrap(), p);
    }
    let sent = e.pool().cleaner_wakes() - wakes;
    assert!(sent > 0, "no wake");
    assert!(sent < misses, "{sent} wakes for {misses} misses");
    assert!(
        eventually(|| e.pool().free_frames() > target / 2),
        "free list {} of {target}",
        e.pool().free_frames()
    );
    e.check().unwrap();
}

/// rmp #681: [`Pool::look_at`] gives the pages the pool holds, never waits
/// for a latch, holds no pin afterwards, and leaves out a group once all
/// groups together hold an eighth of the floor.
#[test]
fn pages_looked_at_together_are_never_waited_for_and_their_pins_are_bounded() {
    let dir = &test_dirs()[0];
    let e = quiet_engine(dir.path(), Arc::new(FsStorage), 512 << 20, false);
    let pages = write_pages(e.data(), 40);
    let held: Vec<u64> = pages.clone().take(20).collect();
    fill(&e, pages.start..pages.start + 20);
    let pool = e.pool();
    let (requests, pins) = (pool.fetches(), pool.pins.sum());
    let numbers = |pages: &[u64]| {
        let mut seen = None;
        pool.look_at(pages, |ps| {
            let number =
                |p: &[u8]| u64::from_le_bytes(p[HEADER_LEN..HEADER_LEN + 8].try_into().unwrap());
            seen = Some(
                ps.iter()
                    .map(|p| p.as_ref().map(|p| number(p)))
                    .collect::<Vec<_>>(),
            );
        });
        seen
    };
    let absent = pages.end - 1;
    let want = |ps: &[u64]| Some(ps.iter().map(|&p| Some(p)).collect::<Vec<_>>());
    assert_eq!(numbers(&held[..3]), want(&held[..3]));
    assert_eq!(numbers(&[held[0], absent]), Some(vec![Some(held[0]), None]));
    // At most a group.
    assert_eq!(numbers(&held), want(&held[..GROUP]));
    {
        // This thread holds the latch: waiting for it would never end.
        let pin = pool.fetch(held[1]).unwrap();
        let _g = pin.write().unwrap();
        assert_eq!(
            numbers(&held[..3]),
            Some(vec![Some(held[0]), None, Some(held[2])])
        );
    }
    assert_eq!(
        pool.fetches(),
        requests + 1,
        "a page looked at counted as a request"
    );
    assert_eq!(pool.pins.sum(), pins);
    assert!(pool.resident(absent).is_none(), "a page was read");

    // Groups inside groups, until one is left out.
    fn nest(pool: &Pool, page: u64, depth: u64) -> u64 {
        let mut deepest = depth;
        pool.look_at(&[page], |_| deepest = nest(pool, page, depth + 1));
        deepest
    }
    let most = pool.floor_frames() / (8 * GROUP as u64);
    assert!(most >= 2, "{most} groups");
    assert_eq!(nest(pool, held[0], 0), most);
    assert_eq!(nest(pool, held[0], 0), most, "the count did not go back");
    assert_eq!(pool.pins.sum(), pins);

    // A floor too small for one group.
    let dir = &test_dirs()[0];
    let e = quiet_engine(dir.path(), Arc::new(FsStorage), 16 << 20, false);
    e.pool()
        .look_at(&[0], |_| panic!("a group in a pool of a small floor"));
}
