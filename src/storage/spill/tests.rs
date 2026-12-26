use std::path::Path;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::gqlstatus::codes;
use crate::obs::recording::RecordingSink;
use crate::storage::FsStorage;
use crate::storage::btree::Write;
use crate::storage::engine::Engine;
use crate::storage::fault::{Fault, FaultStorage, Kind};
use crate::storage::sort::MIN_MEMORY;
use crate::test_support::{OWNER, graph_dir, lpg_test, no_flush};

const CAP: u64 = 16 << 20;

fn engine(dir: &Path, storage: Arc<dyn Storage>) -> (Engine, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let e = Engine::create(dir, storage, CAP, OWNER, sink.clone()).unwrap();
    (e, sink)
}

/// The names in the database's `tmp/`.
fn tmp_names(s: &dyn Storage, dir: &Path) -> Vec<String> {
    s.list(&dir.join(TMP))
        .unwrap()
        .into_iter()
        .map(|n| n.into_string().unwrap())
        .collect()
}

/// A write and its commit succeed and nothing set the unusable latch: the
/// database is usable.
fn assert_usable(e: &Engine) {
    e.check().expect("the database is usable");
    let t = e.create_trees(1).unwrap()[0];
    e.commit(
        &[Write {
            tree: t,
            key: b"k",
            value: Some(b"v"),
            stamp: 0,
        }],
        e.core().ids.current(),
    )
    .expect("a commit after the spill failure");
    let r = e.store().check().unwrap();
    assert!(r.is_ok(), "{:?}", r.problems);
}

/// rmp #74: create makes `tmp/`; a file left in it (by a crash) is removed
/// by the next open, and open accepts the existing directory
/// (`create_dir` reports `AlreadyExists`); a missing `tmp/` is created
/// again.
#[test]
fn open_removes_the_files_left_in_tmp() {
    let dir = graph_dir();
    let d = dir.path();
    let (e, _) = engine(d, no_flush());
    assert!(tmp_names(&FsStorage, d).is_empty());
    drop(e);
    for name in ["sort-0", "ws-17", "unknown"] {
        FsStorage
            .create(&d.join(TMP).join(name))
            .unwrap()
            .write_at(&[7; 100], 0)
            .unwrap();
    }
    let e = Engine::open(d, no_flush(), CAP, Arc::new(RecordingSink::default())).unwrap();
    assert!(tmp_names(&FsStorage, d).is_empty(), "open left spill files");
    drop(e);
    std::fs::remove_dir(d.join(TMP)).unwrap();
    let e = Engine::open(d, no_flush(), CAP, Arc::new(RecordingSink::default())).unwrap();
    assert!(d.join(TMP).is_dir());
    drop(e);
}

/// rmp #74: create empties a `tmp/` left in a location that holds no
/// database, so that no stale file collides with a spill file name.
#[test]
fn create_removes_the_files_left_in_tmp() {
    let dir = graph_dir();
    let d = dir.path();
    FsStorage.create_dir(&d.join(TMP)).unwrap();
    FsStorage.create(&d.join(TMP).join("sort-0")).unwrap();
    let (e, _) = engine(d, no_flush());
    assert!(tmp_names(&FsStorage, d).is_empty());
    // Runs long enough that the merge's first reads stop before their
    // third block, whatever the runs' number (rmp #241 round 2: entries
    // of 24 bytes made the runs shorter).
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    for i in 0..200_000u32 {
        sorter.push(&i.to_be_bytes(), &[0; 8]).unwrap();
    }
    assert!(sorter.runs() > 0, "precondition: the sort spills");
    assert!(tmp_names(&FsStorage, d).contains(&"sort-0".to_string()));
}

/// `n` records with distinct random keys of 1 to 40 bytes and values of 0
/// to 300 bytes, sorted by key.
fn sorted_records(n: usize, seed: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let mut m = std::collections::BTreeMap::new();
    while m.len() < n {
        let mut k = vec![0u8; rng.random_range(1..=40)];
        rng.fill(&mut k[..]);
        let v = vec![rng.random::<u8>(); rng.random_range(0..=300)];
        m.insert(k, v);
    }
    m.into_iter().collect()
}

lpg_test! {
    /// rmp #74: a run of 10⁵ records round-trips: every record comes back in
    /// order from a cursor at the smallest key; point lookups find present keys
    /// (sampled, with the first and last) with their values and miss absent
    /// ones; cursors from lower bounds between, at and beyond the keys start at
    /// the right record. The writer's and reader's memory is reserved and
    /// given back; the files are removed when the run is dropped.
    fn a_run_of_100_000_records_round_trips_with_lookups_and_cursors(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let d = dir.as_path();
        let (e, _) = engine(d, no_flush());
        let sd: u64 = ctx.rng().random();
        let recs = sorted_records(100_000, sd);
        let used = e.accountant().used();
        let mut sd_dir = e.spill_dir("ws");
        let mut w = RunWriter::new(&mut sd_dir, e.pool()).unwrap();
        assert!(e.accountant().used() >= used + RUN_WRITER_MEMORY as u64);
        for (k, v) in &recs {
            w.add(k, v).unwrap();
        }
        assert!(matches!(
            w.add(&recs[0].0, b""),
            Err(Error::InvalidArgument(_))
        ));
        let file = w.finish().unwrap();
        assert_eq!(e.accountant().used(), used, "writer memory released");
        assert_eq!(
            tmp_names(&FsStorage, d).len(),
            1,
            "the offsets file is gone"
        );
        let mut r = RunReader::open(file, e.pool()).unwrap();
        assert_eq!(r.len(), recs.len() as u64);
        assert_eq!(
            r.bounds(),
            (recs[0].0.as_slice(), recs[recs.len() - 1].0.as_slice())
        );
        // Every record, in order.
        let (mut k, mut v) = (Vec::new(), Vec::new());
        let mut c = r.range(&[], e.pool()).unwrap();
        for (ek, ev) in &recs {
            assert!(c.next_into(&mut k, &mut v).unwrap());
            assert!(&k == ek && &v == ev, "a record differs");
        }
        assert!(!c.next_into(&mut k, &mut v).unwrap());
        drop(c);
        // Point lookups.
        let mut rng = ChaCha8Rng::seed_from_u64(sd ^ 1);
        let probe = |i: usize, r: &mut RunReader| {
            let mut got = Vec::new();
            assert!(r.get(&recs[i].0, &mut got).unwrap(), "key {i} not found");
            assert_eq!(got, recs[i].1);
            // An absent key just above it: the key with a 0 byte appended is
            // below every longer key that has it as a prefix and above it.
            let mut absent = recs[i].0.clone();
            absent.push(0);
            if recs.get(i + 1).is_none_or(|n| n.0 != absent) {
                assert!(!r.get(&absent, &mut got).unwrap());
            }
        };
        for i in [0, recs.len() - 1] {
            probe(i, &mut r);
        }
        for _ in 0..2_000 {
            probe(rng.random_range(0..recs.len()), &mut r);
        }
        let mut got = Vec::new();
        assert!(!r.get(&[], &mut got).unwrap());
        assert!(!r.get(&[0xFF; 41], &mut got).unwrap());
        // Cursors from lower bounds.
        for _ in 0..200 {
            let i = rng.random_range(0..recs.len());
            let mut lower = recs[i].0.clone();
            let want = if rng.random::<bool>() {
                i
            } else {
                lower.push(0);
                recs.partition_point(|(k, _)| k < &lower)
            };
            let mut c = r.range(&lower, e.pool()).unwrap();
            for (ek, ev) in recs.iter().skip(want).take(3) {
                assert!(c.next_into(&mut k, &mut v).unwrap());
                assert!(&k == ek && &v == ev);
            }
        }
        let mut c = r.range(&[0xFF; 41], e.pool()).unwrap();
        assert!(!c.next_into(&mut k, &mut v).unwrap());
        drop(c);
        drop(r);
        assert!(tmp_names(&FsStorage, d).is_empty(), "the run is removed");
        assert_eq!(e.accountant().used(), used);
    }
}

/// An empty run and a run with records spanning several blocks (values of
/// 10 000 bytes) round-trip.
#[test]
fn empty_runs_and_records_longer_than_a_block_round_trip() {
    let dir = graph_dir();
    let (e, _) = engine(dir.path(), no_flush());
    let mut sd = e.spill_dir("ws");
    let r = RunReader::open(
        RunWriter::new(&mut sd, e.pool()).unwrap().finish().unwrap(),
        e.pool(),
    )
    .unwrap();
    assert_eq!(r.len(), 0);
    let mut c = r.range(&[], e.pool()).unwrap();
    assert!(!c.next_into(&mut Vec::new(), &mut Vec::new()).unwrap());
    drop(c);
    let mut w = RunWriter::new(&mut sd, e.pool()).unwrap();
    for i in 0..20u8 {
        w.add(&[i], &vec![i; 10_000]).unwrap();
    }
    let mut r = RunReader::open(w.finish().unwrap(), e.pool()).unwrap();
    let mut v = Vec::new();
    assert!(r.get(&[13], &mut v).unwrap());
    assert_eq!(v, vec![13; 10_000]);
}

/// Flips one byte of `path` at `at`.
fn flip(path: &Path, at: u64) {
    let f = FsStorage.open(path).unwrap();
    let mut b = [0u8];
    f.read_at(&mut b, at).unwrap();
    f.write_at(&[b[0] ^ 0x10], at).unwrap();
}

/// rmp #74: a flipped byte in a spill file fails the statement that reads
/// it (a sort's merge, a run's lookup and cursor) with an `InvalidData`
/// error naming the CRC-32C, and leaves the database usable: nothing set
/// the unusable latch, and a commit afterwards succeeds.
#[test]
fn a_flipped_byte_fails_the_reader_with_a_crc_error_and_the_database_stays_usable() {
    let dir = graph_dir();
    let d = dir.path();
    let (e, _) = engine(d, no_flush());
    // A sort.
    // Runs long enough that the merge's first reads stop before their
    // third block, whatever the runs' number (rmp #241 round 2: entries
    // of 24 bytes made the runs shorter).
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    for i in 0..200_000u32 {
        sorter
            .push(&i.wrapping_mul(2_654_435_761).to_be_bytes(), &[1; 8])
            .unwrap();
    }
    let mut sorted = sorter.finish().unwrap();
    let paths = sorted.file_paths();
    assert!(!paths.is_empty(), "precondition: the sort spills");
    // A byte of the third block of each run: past what the merge has read.
    for p in &paths {
        flip(p, 2 * BLOCK as u64 + 100);
    }
    let err = loop {
        match sorted.next_record() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the merge read the damaged blocks without an error"),
            Err(x) => break x,
        }
    };
    assert!(
        matches!(&err, Error::Io(x) if x.kind() == io::ErrorKind::InvalidData),
        "{err:?}"
    );
    assert!(err.to_string().contains("CRC-32C"), "{err}");
    drop(sorted);
    assert!(tmp_names(&FsStorage, d).is_empty());
    assert_usable(&e);
    // A run: a damaged payload byte, then a damaged block header.
    for at in [BLOCK as u64 + 50, BLOCK as u64 + 1] {
        let mut sd = e.spill_dir("ws");
        let mut w = RunWriter::new(&mut sd, e.pool()).unwrap();
        for i in 0..2_000u32 {
            w.add(&i.to_be_bytes(), &[2; 20]).unwrap();
        }
        let file = w.finish().unwrap();
        flip(file.path(), at);
        let mut r = RunReader::open(file, e.pool()).unwrap();
        let mut v = Vec::new();
        let mut errs = 0;
        for i in 0..2_000u32 {
            match r.get(&i.to_be_bytes(), &mut v) {
                Ok(found) => assert!(found),
                Err(x) => {
                    assert!(x.to_string().contains("CRC-32C"), "{x}");
                    errs += 1;
                }
            }
        }
        assert!(errs > 0, "no lookup read the damaged block");
        // A full scan fails too, in the binary search for its start or
        // while it reads the damaged block.
        let (mut k, mut v) = (Vec::new(), Vec::new());
        let read = r.range(&[], e.pool()).and_then(|mut c| {
            while c.next_into(&mut k, &mut v)? {}
            Ok(())
        });
        assert!(read.is_err_and(|x| x.to_string().contains("CRC-32C")));
    }
    assert_usable(&e);
}

/// rmp #74: ENOSPC from the fault storage on a spill write fails the
/// statement with the storage-full error (an `Io` error of kind
/// `StorageFull`, GQLSTATUS 50N00 as every I/O error, `interfaces.md`
/// GQLSTATUS codes) and removes the file at once; the reservation is given
/// back and the database stays usable. Shown for a run and for a sort.
#[test]
fn enospc_on_a_spill_write_fails_with_storage_full_and_removes_the_file() {
    let dir = graph_dir();
    let d = dir.path();
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    fault.skip_device_sync();
    let (e, _) = engine(d, fault.clone());
    let used = e.accountant().used();
    // A run: the first flush of its 64 KiB buffer fails.
    let mut sd = e.spill_dir("ws");
    let mut w = RunWriter::new(&mut sd, e.pool()).unwrap();
    fault.fail_nth(
        Kind::WriteAt,
        fault.count(Kind::WriteAt) + 1,
        Fault::NoSpace,
    );
    let err = (0..10_000u32)
        .try_for_each(|i| w.add(&i.to_be_bytes(), &[3; 50]))
        .unwrap_err();
    assert!(err.is_no_space(), "{err:?}");
    assert_eq!(err.gqlstatus(), codes::C50N00);
    // The file whose write failed (the offsets file `ws-1`, whose 4 KiB
    // buffer fills first) is gone; the records file and the block-index
    // file remain until the writer is dropped.
    let mut names = tmp_names(&*fault, d);
    names.sort();
    assert_eq!(names, ["ws-0", "ws-2"]);
    drop(w);
    assert!(tmp_names(&*fault, d).is_empty());
    assert_eq!(e.accountant().used(), used);
    // A sort: the write of its second run fails.
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    let mut armed = false;
    let err = (0..40_000u32)
        .try_for_each(|i| {
            if sorter.runs() == 1 && !armed {
                fault.fail_nth(
                    Kind::WriteAt,
                    fault.count(Kind::WriteAt) + 1,
                    Fault::NoSpace,
                );
                armed = true;
            }
            sorter.push(&i.wrapping_mul(2_654_435_761).to_be_bytes(), &[4; 8])
        })
        .unwrap_err();
    assert!(err.is_no_space(), "{err:?}");
    assert_eq!(err.gqlstatus(), codes::C50N00);
    // ws-0, ws-1 and ws-2 took the first three names of this open.
    assert_eq!(
        tmp_names(&*fault, d),
        ["sort-3"],
        "the failed run's file is removed at once"
    );
    drop(sorter);
    assert!(tmp_names(&*fault, d).is_empty());
    assert_eq!(e.accountant().used(), used);
    assert_usable(&e);
}

/// rmp #74 open point: the bytes of each spill file are added to the
/// counter `store.spill_bytes` when it is removed.
#[test]
fn removed_spill_files_report_their_bytes() {
    let dir = graph_dir();
    let (e, sink) = engine(dir.path(), no_flush());
    let before = sink.snapshot();
    let mut sd = e.spill_dir("ws");
    let mut w = SpillWriter::new(sd.create().unwrap(), Vec::with_capacity(BLOCK)).unwrap();
    w.write(&[5; 10_000]).unwrap();
    let (file, _) = w.finish().unwrap();
    // Two full blocks and one of 10 000 − 2 × 4 088 payload bytes.
    assert_eq!(
        file.len(),
        2 * BLOCK as u64 + 8 + 10_000 - 2 * PAYLOAD as u64
    );
    assert_eq!(file.payload_len(), 10_000);
    let len = file.len();
    drop(file);
    assert_eq!(sink.snapshot().since(&before).counter(SPILL_BYTES), len);
}

/// The spill files of one open get distinct names from one counter, and a
/// name that exists in `tmp/` is an error, never an overwrite.
#[test]
fn spill_names_come_from_one_counter_and_never_overwrite() {
    let dir = graph_dir();
    let d = dir.path();
    let (e, _) = engine(d, no_flush());
    let mut ws = e.spill_dir("ws");
    let mut sort = e.spill_dir("sort");
    let a = ws.create().unwrap();
    let b = sort.create().unwrap();
    assert_eq!(a.path(), d.join(TMP).join("ws-0"));
    assert_eq!(b.path(), d.join(TMP).join("sort-1"));
    FsStorage.create(&d.join(TMP).join("ws-2")).unwrap();
    let err = ws.create().err().unwrap();
    assert!(
        matches!(&err, Error::Io(x) if x.kind() == io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
}

/// A test budget over `pool`: grants up to `quota` bytes, reserving each
/// shortfall from the pool, and records the most it reserved at once;
/// [`Budget::must_grow`] ignores the quota, as an operator's minimum does.
pub(crate) struct Quota<'p> {
    pool: &'p Pool,
    pub(crate) quota: u64,
    res: Option<Reservation>,
    used: u64,
    /// The most bytes reserved at once.
    pub(crate) peak: u64,
    /// Calls of [`Budget::tick`].
    pub(crate) ticks: u64,
    /// Calls of [`Budget::must_grow`].
    pub(crate) musts: u64,
}

impl<'p> Quota<'p> {
    pub(crate) fn new(pool: &'p Pool, quota: u64) -> Quota<'p> {
        Quota {
            pool,
            quota,
            res: None,
            used: 0,
            peak: 0,
            ticks: 0,
            musts: 0,
        }
    }

    fn reserved(&self) -> u64 {
        self.res.as_ref().map_or(0, Reservation::bytes)
    }

    fn take(&mut self, want: u64) -> Result<()> {
        let have = self.reserved();
        if want > have {
            let r = self.pool.reserve(want - have)?;
            match &mut self.res {
                Some(h) => h.absorb(r),
                None => self.res = Some(r),
            }
        }
        self.peak = self.peak.max(self.reserved());
        self.used = want;
        Ok(())
    }
}

impl Budget for Quota<'_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        let want = self.used + bytes;
        if want > self.quota.max(self.reserved()) {
            return Ok(false);
        }
        match self.take(want) {
            Ok(()) => Ok(true),
            Err(Error::MemoryLimit { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        self.musts += 1;
        self.take(self.used + bytes)
    }

    fn tick(&mut self) -> Result<()> {
        self.ticks += 1;
        Ok(())
    }
}

/// `n` records of 0 to `max` random bytes, each led by its index, so that
/// a wrong order shows.
fn spool_records(n: usize, max: usize, rng: &mut ChaCha8Rng) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut r = (i as u32).to_be_bytes().to_vec();
            let len = rng.random_range(0..=max);
            r.extend((0..len).map(|_| rng.random::<u8>()));
            r
        })
        .collect()
}

lpg_test! {
    /// rmp #86: a `RowSpool` returns its records in push order whether they
    /// stay in memory, cross from memory to its file at the refusal, or go to
    /// the file from the first record (a budget that grants nothing, so the
    /// minimum is asked past the quota); records longer than the write buffer
    /// included. The budget never reserves more than the quota beyond the
    /// minimum, the file is removed when the spool is dropped and the
    /// reservation is given back.
    fn a_row_spool_returns_records_in_push_order_across_memory_and_file(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let d = dir.as_path();
        let (e, _) = engine(d, no_flush());
        let sd: u64 = ctx.rng().random();
        let mut rng = ChaCha8Rng::seed_from_u64(sd);
        let used = e.accountant().used();
        // (quota, records, longest record): in memory; crossing; file only.
        for (quota, n, max) in [(1 << 20, 500, 300), (192 << 10, 3_000, 300), (0, 400, 300)] {
            let mut recs = spool_records(n, max, &mut rng);
            // Two records longer than the 64 KiB write buffer.
            recs[n / 3].resize(100_000, 7);
            recs[n / 2].resize(200_000, 9);
            let mut b = Quota::new(e.pool(), quota);
            let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
            let mut crossed_at = None;
            for (i, r) in recs.iter().enumerate() {
                spool.push(r, &mut b).unwrap();
                if spool.spilled() && crossed_at.is_none() {
                    crossed_at = Some(i);
                }
            }
            assert_eq!(spool.len(), n as u64);
            match quota {
                0 => assert_eq!(crossed_at, Some(0), "a spool without budget writes at once"),
                q if q == 1 << 20 => assert!(crossed_at.is_none(), "the spool stays in memory"),
                _ => assert!(
                    crossed_at.is_some_and(|i| i > 0),
                    "the spool crosses to its file"
                ),
            }
            if quota == 192 << 10 {
                assert!(b.peak <= quota, "{} > {quota}", b.peak);
            }
            let mut got = Vec::with_capacity(n);
            while let Some(r) = spool.next(&mut b).unwrap() {
                got.push(r.to_vec());
            }
            assert!(got == recs, "records out of push order (quota {quota})");
            assert!(spool.next(&mut b).unwrap().is_none());
            assert!(matches!(
                spool.push(b"late", &mut b),
                Err(Error::InvalidArgument(_))
            ));
            drop(spool);
            drop(b);
            assert!(
                tmp_names(&FsStorage, d).is_empty(),
                "the spool's file is removed"
            );
            assert_eq!(e.accountant().used(), used);
        }
    }
}

lpg_test! {
    /// rmp #570: a `RowSpool` that is written out while it takes records, or
    /// after some of them were read, returns the same records in the same
    /// order, again after a rewind, and gives back all of its grant but one
    /// buffer.
    fn a_row_spool_written_out_goes_on_where_it_was(ctx) {
        let (e, _) = engine(ctx.temp_dir(), no_flush());
        let mut rng = ChaCha8Rng::seed_from_u64(ctx.rng().random());
        let n = 600;
        let mut recs = spool_records(n, 300, &mut rng);
        recs[n / 2].resize(100_000, 7);
        // (records pushed, records read) at the time it is written out.
        for (pushed, read) in [(0, 0), (1, 0), (n / 3, 0), (n, 0), (n, 1), (n, n / 2 + 1), (n, n)] {
            let mut b = Quota::new(e.pool(), 4 << 20);
            let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
            for r in &recs[..pushed] {
                spool.push(r, &mut b).unwrap();
            }
            let mut got = Vec::with_capacity(n);
            for _ in 0..read {
                got.push(spool.next(&mut b).unwrap().unwrap().to_vec());
            }
            assert!(!spool.spilled());
            let held = spool.granted;
            let freed = spool.write_out(&mut b).unwrap();
            // Nothing is left to write before the first and after the last.
            let some = pushed > 0 && read < n;
            assert_eq!((freed > 0, spool.spilled()), (some, some), "{pushed} {read}");
            if some {
                let longest = recs[..pushed].iter().map(Vec::len).max().unwrap() + RECORD_HEAD;
                let buffer = (longest + BLOCK).max(WRITE_BUFFER) as u64;
                assert_eq!((spool.granted, freed), (buffer, held - buffer));
                assert_eq!(spool.write_out(&mut b).unwrap(), 0, "it is on disk");
            }
            for r in &recs[pushed..] {
                spool.push(r, &mut b).unwrap();
            }
            while let Some(r) = spool.next(&mut b).unwrap() {
                got.push(r.to_vec());
            }
            assert!(got == recs, "{pushed} pushed, {read} read");
            spool.rewind();
            got.clear();
            while let Some(r) = spool.next(&mut b).unwrap() {
                got.push(r.to_vec());
            }
            assert!(got == recs, "{pushed} pushed, {read} read, rewound");
        }
    }
}

lpg_test! {
    /// rmp #86: a `SpillMap` gives the lookups of a `BTreeMap` model under a
    /// seeded sequence of inserts (new keys and overwrites, values of 0 to 200
    /// bytes and, one in 40, of 5 000 bytes, longer than a block) and lookups that freezes 1, 2, 5, 8, 9, 13 and 20 runs, so that
    /// compaction above 8 runs is exercised once and twice. Every lookup of
    /// the sequence (a quarter of it, then 300 after the last run) and, at its
    /// end, every 7th key of the model and its last key give the model's
    /// answer: the newest value, or no value. Absent keys are not found. Files
    /// and memory are given back when the map is dropped.
    fn a_spill_map_equals_a_btreemap_model_with_1_to_20_runs(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let d = dir.as_path();
        let (e, _) = engine(d, no_flush());
        let sd: u64 = ctx.rng().random();
        let used = e.accountant().used();
        // A budget of the free space of a freeze, the readers of 9 runs and
        // 10 000 bytes of entries; a compaction asks past it.
        let quota = FREEZE + ((MAX_RUNS + 1) * RUN_READER_MEMORY) as u64 + 10_000;
        let mut written = Vec::new();
        for target in [1usize, 2, 5, 8, 9, 13, 20] {
            // Keys drawn from a range that grows with the target, so that
            // overwrites hit both the map and every run.
            let ops = 400 * target + 400;
            let mut rng = ChaCha8Rng::seed_from_u64(sd ^ target as u64);
            let mut b = Quota::new(e.pool(), quota);
            let mut map = SpillMap::new(e.spill_dir(OP_KIND));
            let mut model = std::collections::BTreeMap::<Vec<u8>, Vec<u8>>::new();
            let key = |rng: &mut ChaCha8Rng| -> Vec<u8> {
                let k: u32 = rng.random_range(0..(ops as u32));
                let mut v = k.to_be_bytes().to_vec();
                v.extend(std::iter::repeat_n(b'k', (k % 13) as usize));
                v
            };
            let mut got = Vec::new();
            // Operations until the target run count is written, then lookups
            // only.
            let mut after = 0;
            let mut steps = 0;
            while after < 300 {
                steps += 1;
                assert!(
                    steps < 100_000,
                    "{} runs after {steps} operations",
                    map.written
                );
                let k = key(&mut rng);
                if map.written == target {
                    after += 1;
                }
                if map.written == target || rng.random_range(0..4) == 0 {
                    let want = model.get(&k);
                    assert_eq!(map.get(&k, &mut got).unwrap(), want.is_some());
                    if let Some(v) = want {
                        assert_eq!(&got, v);
                    }
                } else {
                    // One value in 40 is longer than a block (rmp #131: a
                    // record that starts a block and crosses into the next).
                    let len = if rng.random_range(0..40) == 0 {
                        5_000
                    } else {
                        rng.random_range(0..=200)
                    };
                    let v: Vec<u8> = (0..len).map(|_| rng.random()).collect();
                    map.insert(&k, &v, &mut b).unwrap();
                    model.insert(k, v);
                }
            }
            written.push(map.written);
            assert!(map.runs() <= MAX_RUNS, "{} runs left", map.runs());
            // Every 7th key of the model, the first and the last: a lookup
            // reads up to 8 runs, each block checked against its CRC-32C.
            let last = model.len() - 1;
            for (i, (k, v)) in model.iter().enumerate() {
                if i % 7 == 0 || i == last {
                    assert!(map.get(k, &mut got).unwrap(), "a key is lost");
                    assert_eq!(&got, v, "a stale value");
                }
            }
            for k in 0..200u32 {
                let absent = (ops as u32 + k).to_be_bytes();
                assert!(!map.get(&absent, &mut got).unwrap());
            }
            // The merge cursor and `seek` (rmp #87) give the model's entries
            // in key order, the newest value of each key, from any bound.
            let mut c = map.cursor(&[], e.pool()).unwrap();
            let mut all = Vec::new();
            while let Some((k, v)) = c.next().unwrap() {
                all.push((k.to_vec(), v.to_vec()));
            }
            drop(c);
            assert!(
                all.iter().map(|(k, v)| (k, v)).eq(model.iter()),
                "{target} runs: cursor"
            );
            let mid = model.keys().nth(model.len() / 2).unwrap().clone();
            let mut c = map.cursor(&mid, e.pool()).unwrap();
            assert_eq!(
                c.next().unwrap().map(|(k, _)| k.to_vec()),
                Some(mid.clone())
            );
            drop(c);
            let (mut k, mut v) = (Vec::new(), Vec::new());
            let after = model
                .range((
                    std::ops::Bound::Excluded(mid.clone()),
                    std::ops::Bound::Unbounded,
                ))
                .next();
            assert_eq!(
                map.seek(&mid, false, &mut k, &mut v).unwrap(),
                after.is_some()
            );
            if let Some((ak, av)) = after {
                assert_eq!((&k, &v), (ak, av), "{target} runs: seek");
            }
            if target <= MAX_RUNS {
                assert!(b.peak <= b.quota, "{} > {}", b.peak, b.quota);
            }
            drop(map);
            drop(b);
            assert!(
                tmp_names(&FsStorage, d).is_empty(),
                "the map's runs are removed"
            );
            assert_eq!(e.accountant().used(), used);
        }
        println!("SpillMap runs written per sequence: {written:?}");
        assert_eq!(written, [1, 2, 5, 8, 9, 13, 20]);
    }
}

/// rmp #86: [`MAP_ENTRY`], the charge of a `SpillMap` entry besides its
/// key and value bytes, covers what a `BTreeMap<Vec<u8>, Vec<u8>>`
/// allocates per entry, measured with the counting allocator for small
/// and larger entries.
#[test]
fn the_map_entry_charge_covers_the_measured_bytes() {
    for (n, klen, vlen) in [
        (10_000usize, 8usize, 0usize),
        (10_000, 16, 8),
        (2_000, 64, 200),
    ] {
        let mut kept = None;
        let info = allocation_counter::measure(|| {
            let mut m = std::collections::BTreeMap::new();
            for i in 0..n as u32 {
                let mut k = vec![0u8; klen];
                k[..4].copy_from_slice(&i.to_be_bytes());
                m.insert(k, vec![1u8; vlen]);
            }
            kept = Some(m);
        });
        let per_entry = info.bytes_current as f64 / n as f64 - (klen + vlen) as f64;
        println!("SpillMap entry: key {klen} value {vlen}: {per_entry:.1} bytes besides them");
        assert!(per_entry <= MAP_ENTRY as f64, "{per_entry} > {MAP_ENTRY}");
        drop(kept);
    }
}

/// rmp #86: ENOSPC on the file of a `RowSpool` and on a run of a
/// `SpillMap` fails the operation with the storage-full error (GQLSTATUS
/// 50N00) and removes the file at once; dropping the primitive leaves
/// `tmp/` empty, gives the memory back, and the database stays usable.
#[test]
fn enospc_on_a_spool_or_a_map_fails_with_storage_full_and_leaves_tmp_empty() {
    let dir = graph_dir();
    let d = dir.path();
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    fault.skip_device_sync();
    let (e, _) = engine(d, fault.clone());
    let used = e.accountant().used();
    // A spool: its first flush fails.
    let mut b = Quota::new(e.pool(), 0);
    let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
    fault.fail_nth(
        Kind::WriteAt,
        fault.count(Kind::WriteAt) + 1,
        Fault::NoSpace,
    );
    let err = (0..10_000u32)
        .try_for_each(|i| spool.push(&[i as u8; 40], &mut b))
        .unwrap_err();
    assert!(err.is_no_space(), "{err:?}");
    assert_eq!(err.gqlstatus(), codes::C50N00);
    assert!(
        tmp_names(&*fault, d).is_empty(),
        "the failed file is removed"
    );
    drop(spool);
    drop(b);
    assert_eq!(e.accountant().used(), used);
    // A map: a write of its first freeze fails.
    let mut b = Quota::new(e.pool(), FREEZE + 40_000);
    let mut map = SpillMap::new(e.spill_dir(OP_KIND));
    let mut armed = false;
    let err = (0..20_000u32)
        .try_for_each(|i| {
            if !armed && map.mem_bytes > 30_000 {
                fault.fail_nth(
                    Kind::WriteAt,
                    fault.count(Kind::WriteAt) + 1,
                    Fault::NoSpace,
                );
                armed = true;
            }
            map.insert(&i.to_be_bytes(), &[3; 50], &mut b)
        })
        .unwrap_err();
    assert!(err.is_no_space(), "{err:?}");
    drop(map);
    drop(b);
    assert!(tmp_names(&*fault, d).is_empty(), "files left");
    assert_eq!(e.accountant().used(), used);
    assert_usable(&e);
}

/// rmp #86: a flipped byte in the file of a `RowSpool` or in a run of a
/// `SpillMap` fails the read with an `InvalidData` error naming the
/// CRC-32C, the files are removed when the primitives are dropped, and the
/// database stays usable.
#[test]
fn a_flipped_byte_in_a_spool_or_a_map_fails_the_read_and_the_database_stays_usable() {
    let dir = graph_dir();
    let d = dir.path();
    let (e, _) = engine(d, no_flush());
    let mut b = Quota::new(e.pool(), 0);
    let mut spool = RowSpool::new(e.spill_dir(OP_KIND));
    for i in 0..5_000u32 {
        spool.push(&[i as u8; 30], &mut b).unwrap();
    }
    assert!(spool.next(&mut b).unwrap().is_some());
    let path = spool.file_path().expect("the spool has a file");
    // A byte of a block the read has not reached (the first read takes 16
    // blocks).
    flip(&path, 20 * BLOCK as u64 + 100);
    let err = loop {
        match spool.next(&mut b) {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the spool read the damaged block without an error"),
            Err(x) => break x,
        }
    };
    assert!(
        matches!(&err, Error::Io(x) if x.kind() == io::ErrorKind::InvalidData),
        "{err:?}"
    );
    assert!(err.to_string().contains("CRC-32C"), "{err}");
    drop(spool);
    let mut b = Quota::new(e.pool(), FREEZE + 20_000);
    let mut map = SpillMap::new(e.spill_dir(OP_KIND));
    for i in 0..3_000u32 {
        map.insert(&i.to_be_bytes(), &[5; 20], &mut b).unwrap();
    }
    let paths = map.file_paths();
    assert!(!paths.is_empty(), "precondition: the map froze a run");
    flip(&paths[0], 100);
    let mut v = Vec::new();
    let errs = (0..3_000u32)
        .filter_map(|i| map.get(&i.to_be_bytes(), &mut v).err())
        .inspect(|x| assert!(x.to_string().contains("CRC-32C"), "{x}"))
        .count();
    assert!(errs > 0, "no lookup read the damaged block");
    drop(map);
    drop(b);
    assert!(tmp_names(&FsStorage, d).is_empty());
    assert_usable(&e);
}

/// rmp #86: the spill primitives can be owned by a statement's operator,
/// which moves to a request thread (TS-20 Memory, Ownership).
#[test]
fn the_spill_primitives_are_send_and_static() {
    fn owned<T: Send + 'static>() {}
    owned::<RowSpool>();
    owned::<SpillMap>();
    owned::<crate::storage::sort::Sorter>();
    owned::<crate::storage::sort::Sorted>();
}

/// rmp #131 AC 1: over 8 spilled runs whose key ranges overlap, a point
/// lookup reads no block of a run whose filter excludes the key and at
/// most one block of each other run it reaches (block counter
/// [`spy::BLOCKS_READ`]); a present key reads at most one block of the run
/// that holds it. The filters' false-positive rate is recorded and
/// bounded by 2 % (10 bits per key, 6 probes: 0.84 % expected). Filters
/// and indexes are charged inside the map's grant.
#[test]
fn point_lookups_read_no_block_of_a_run_that_lacks_the_key() {
    use std::cell::Cell;
    const RUNS: u64 = 8;
    const PER_RUN: u64 = 4_000;
    let dir = graph_dir();
    let (e, _) = engine(dir.path(), no_flush());
    let used = e.accountant().used();
    let mut b = Quota::new(e.pool(), 64 << 20);
    let mut map = SpillMap::new(e.spill_dir(OP_KIND));
    // A write-set-like key: a tree identifier, 25 bytes, an identifier.
    let key = |id: u64| -> Vec<u8> {
        let mut k = 7u64.to_be_bytes().to_vec();
        k.extend_from_slice(&[1; 25]);
        k.extend_from_slice(&id.to_be_bytes());
        k
    };
    // Run r holds the even identifiers 2 (i * RUNS + r): every run spans
    // the whole key range.
    for r in 0..RUNS {
        for i in 0..PER_RUN {
            map.insert(&key(2 * (i * RUNS + r)), &[r as u8], &mut b)
                .unwrap();
        }
        map.freeze(&mut b).unwrap();
    }
    assert_eq!(map.runs(), RUNS as usize);
    assert!(map.runs.iter().all(RunReader::accelerated));
    let accel = map.accel();
    assert!(accel > 0 && map.used() <= map.granted && map.granted <= b.reserved());
    let blocks = || spy::BLOCKS_READ.with(Cell::get);
    let mut v = Vec::new();
    let (mut present_blocks, mut admitted, mut probes) = (0u64, 0u64, 0u64);
    for i in 0..2_000u64 {
        let id = (i * 7_919) % (RUNS * PER_RUN);
        let holder = (id % RUNS) as usize;
        // A present key: the runs newer than its holder are read only
        // where their filter admits it, one block each.
        let k = key(2 * id);
        let h = Bloom::hash(&k);
        let fp = map.runs[holder + 1..]
            .iter()
            .filter(|r| r.filter_admits(h))
            .count() as u64;
        let before = blocks();
        assert!(map.lookup(&k, &mut v).unwrap());
        assert_eq!(v, [holder as u8]);
        let read = blocks() - before;
        assert!(
            read <= 1 + fp,
            "present key: {read} blocks, {fp} false positives"
        );
        present_blocks += read;
        // An absent key between two present ones.
        let k = key(2 * id + 1);
        let h = Bloom::hash(&k);
        let fp = map.runs.iter().filter(|r| r.filter_admits(h)).count() as u64;
        let before = blocks();
        assert!(!map.lookup(&k, &mut v).unwrap());
        let read = blocks() - before;
        assert!(
            read <= fp,
            "absent key: {read} blocks, {fp} false positives"
        );
        admitted += fp;
        probes += RUNS;
    }
    // Outside every run's range: no block.
    let before = blocks();
    assert!(!map.lookup(&key(u64::MAX), &mut v).unwrap());
    assert!(!map.lookup(&[0; 4], &mut v).unwrap());
    assert_eq!(blocks(), before);
    let rate = admitted as f64 / probes as f64;
    println!(
        "8 runs: {:.3} blocks per present lookup; filter false positives {admitted} of {probes} \
         run probes ({:.2} %); filters and indexes {accel} B",
        present_blocks as f64 / 2_000.0,
        rate * 100.0
    );
    assert!(rate <= 0.02, "false-positive rate {rate}");
    drop(map);
    drop(b);
    assert_eq!(e.accountant().used(), used);
}
