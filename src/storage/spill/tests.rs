use std::path::Path;

use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::gqlstatus::codes;
use crate::obs::recording::RecordingSink;
use crate::storage::FsStorage;
use crate::storage::btree::Write;
use crate::storage::engine::Engine;
use crate::storage::fault::{Fault, FaultStorage, Kind};
use crate::storage::sort::MIN_MEMORY;
use crate::test_support::{OWNER, graph_dir, no_flush, seed};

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
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    for i in 0..20_000u32 {
        sorter.push(&i.to_be_bytes(), &[0; 8]).unwrap();
    }
    assert!(sorter.runs() > 0, "precondition: the sort spills");
    assert!(tmp_names(&FsStorage, d).contains(&"sort-0".to_string()));
}

/// `n` records with distinct random keys of 1 to 40 bytes and values of 0
/// to 300 bytes, sorted by key.
fn sorted_records(n: usize, seed: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut m = std::collections::BTreeMap::new();
    while m.len() < n {
        let mut k = vec![0u8; rng.random_range(1..=40)];
        rng.fill(&mut k[..]);
        let v = vec![rng.random::<u8>(); rng.random_range(0..=300)];
        m.insert(k, v);
    }
    m.into_iter().collect()
}

/// rmp #74: a run of 10⁵ records round-trips: every record comes back in
/// order from a cursor at the smallest key; point lookups find present keys
/// (sampled, with the first and last) with their values and miss absent
/// ones; cursors from lower bounds between, at and beyond the keys start at
/// the right record. The writer's and reader's memory is reserved and
/// given back; the files are removed when the run is dropped.
#[test]
fn a_run_of_100_000_records_round_trips_with_lookups_and_cursors() {
    let dir = graph_dir();
    let d = dir.path();
    let (e, _) = engine(d, no_flush());
    let sd = seed();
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
    let mut rng = StdRng::seed_from_u64(sd ^ 1);
    let probe = |i: usize, r: &mut RunReader<'_>| {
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
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    for i in 0..20_000u32 {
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
    // The file whose write failed (the offsets file, whose 4 KiB buffer
    // fills first) is gone; the other remains until the writer is dropped.
    assert_eq!(tmp_names(&*fault, d), ["ws-0"]);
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
    // ws-0 and ws-1 took the first two names of this open.
    assert_eq!(
        tmp_names(&*fault, d),
        ["sort-2"],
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
