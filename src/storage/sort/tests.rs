use crate::sync::Arc;
use std::path::Path;

use rand::rngs::ChaCha8Rng;
use rand::{RngExt, SeedableRng};

use super::*;
use crate::obs::recording::RecordingSink;
use crate::storage::FsStorage;
use crate::storage::engine::Engine;
use crate::storage::fault::{Call, Fault, FaultStorage, Kind};
use crate::test_support::{lpg_test, test_dirs};

const CAP: u64 = 16 << 20;

fn engine(dir: &Path, storage: Arc<dyn Storage>) -> Engine {
    Engine::create(
        dir,
        storage,
        CAP,
        crate::test_support::OWNER,
        Arc::new(RecordingSink::default()),
    )
    .unwrap()
}

/// `n` records with random keys of 8 to 40 bytes and values of 0 to 60
/// bytes, from `seed`.
fn records(n: usize, seed: u64) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    (0..n)
        .map(|i| {
            let mut k = vec![0u8; rng.random_range(8..=40)];
            rng.fill(&mut k[..]);
            // A unique suffix, so that the expected order is total.
            k.extend_from_slice(&(i as u32).to_be_bytes());
            let v = vec![(i % 251) as u8; rng.random_range(0..=60)];
            (k, v)
        })
        .collect()
}

fn drain(sorted: &mut Sorted) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    while let Some((k, v)) = sorted.next_record().unwrap() {
        out.push((k.to_vec(), v.to_vec()));
    }
    out
}

lpg_test! {
    /// rmp #17: an input 20 times the sort's reservation spills runs to
    /// temporary files through the storage trait, merges them (in more than one
    /// pass here), returns every record in key order, never holds more than
    /// its reservation nor makes the accountant exceed the cap, and removes its
    /// files at the end.
    fn an_input_twenty_times_the_reservation_spills_runs_and_comes_back_sorted(ctx) {
        let dir = test_dirs().remove(0);
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        fault.skip_device_sync();
        let e = engine(dir.path(), fault.clone());
        let memory = MIN_MEMORY;
        let mut input = records(0, 0);
        let mut bytes = 0u64;
        let mut sd: u64 = ctx.rng().random();
        while bytes < 20 * memory {
            let more = records(1_000, sd);
            sd = sd.wrapping_add(1);
            bytes += more
                .iter()
                .map(|(k, v)| (HEAD + k.len() + v.len()) as u64)
                .sum::<u64>();
            input.extend(more);
        }
        let tmp = tempfile::tempdir_in(dir.path()).unwrap();
        let calls = fault.calls().len();
        let mut sorter = Sorter::new(fault.clone(), tmp.path(), "sort", e.pool(), memory).unwrap();
        assert_eq!(sorter.memory(), memory);
        for (k, v) in &input {
            sorter.push(k, v).unwrap();
            assert!(sorter.allocated() as u64 <= memory);
        }
        assert!(sorter.runs() >= 19, "{} runs", sorter.runs());
        // More runs than one merge can open: some are merged in an earlier pass.
        assert!(sorter.runs() > sorter_runs_bound());
        let mut sorted = sorter.finish().unwrap();
        assert_eq!(sorted.len(), input.len() as u64);
        let out = drain(&mut sorted);
        let mut expected = input.clone();
        expected.sort();
        assert!(out == expected, "the output is not the sorted input");
        assert!(e.accountant().peak() <= CAP);
        let log = &fault.calls()[calls..];
        let spilled =
            |c: &Call| matches!(c, Call::WriteAt { path, .. } if path.starts_with(tmp.path()));
        assert!(log.iter().filter(|c| spilled(c)).count() >= 20);
        drop(sorted);
        assert!(fault.list(tmp.path()).unwrap().is_empty(), "files left");
    }
}

/// The fan-in of the final merge at [`MIN_MEMORY`] with the records of
/// [`records`]: keys of at most 44 bytes, records of at most 112 bytes
/// (rmp #86: a heap entry charges the longest key, not 1 024 bytes).
fn sorter_runs_bound() -> usize {
    let heap = 44 + HEAP_EXTRA;
    (MIN_MEMORY as usize - heap) / ((HEAD + 44 + 60 + BLOCK).max(MIN_READ) + heap)
}

lpg_test! {
    /// A sort that fits its reservation writes no file.
    fn a_sort_that_fits_in_memory_writes_no_file(ctx) {
        let dir = test_dirs().remove(0);
        let e = engine(dir.path(), crate::test_support::no_flush());
        let tmp = tempfile::tempdir_in(dir.path()).unwrap();
        let input = records(500, ctx.rng().random::<u64>());
        let mut sorter = Sorter::new(Arc::new(FsStorage), tmp.path(), "s", e.pool(), 1 << 20).unwrap();
        for (k, v) in &input {
            sorter.push(k, v).unwrap();
        }
        let mut sorted = sorter.finish().unwrap();
        assert_eq!(sorted.files(), 0);
        let mut expected = input;
        expected.sort();
        assert!(drain(&mut sorted) == expected);
        assert!(FsStorage.list(tmp.path()).unwrap().is_empty());
    }
}

lpg_test! {
    /// rmp #17: the temporary files are removed when a sort fails, and its
    /// reservation is given back.
    fn a_failed_sort_removes_its_files_and_releases_its_memory(ctx) {
        let dir = test_dirs().remove(0);
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        fault.skip_device_sync();
        let e = engine(dir.path(), fault.clone());
        let tmp = tempfile::tempdir_in(dir.path()).unwrap();
        let used = e.accountant().used();
        let input = records(20_000, ctx.rng().random::<u64>());
        // The third run's first write fails.
        let mut sorter = Sorter::new(fault.clone(), tmp.path(), "s", e.pool(), MIN_MEMORY).unwrap();
        let mut armed = false;
        let mut err = None;
        for (k, v) in &input {
            if sorter.runs() == 2 && !armed {
                fault.fail_nth(
                    Kind::WriteAt,
                    fault.count(Kind::WriteAt) + 1,
                    Fault::NoSpace,
                );
                armed = true;
            }
            if let Err(x) = sorter.push(k, v) {
                err = Some(x);
                break;
            }
        }
        assert!(
            err.is_some_and(|x| x.is_no_space()),
            "the injected ENOSPC fails the sort"
        );
        assert!(
            !fault.list(tmp.path()).unwrap().is_empty(),
            "precondition: runs were written"
        );
        drop(sorter);
        assert!(fault.list(tmp.path()).unwrap().is_empty(), "files left");
        assert_eq!(e.accountant().used(), used);
    }
}

/// A reservation the cap cannot hold fails before anything is written.
#[test]
fn a_reservation_beyond_the_cap_fails() {
    let dir = test_dirs().remove(0);
    let e = engine(dir.path(), crate::test_support::no_flush());
    let r = Sorter::new(Arc::new(FsStorage), dir.path(), "s", e.pool(), 2 * CAP);
    assert!(matches!(r, Err(Error::MemoryLimit { .. })));
    assert!(matches!(
        Sorter::new(
            Arc::new(FsStorage),
            dir.path(),
            "s",
            e.pool(),
            MIN_MEMORY - 1
        ),
        Err(Error::InvalidArgument(_))
    ));
}

lpg_test! {
    /// Audit (2026-10-03), rmp #17 "a crash leaves no visible state": the run
    /// files are never synced and are removed only by `Drop`, so a process
    /// crash during a sort leaves `<prefix>-<n>` files in the sort directory.
    /// The next sort with the same prefix in that directory then fails on its
    /// first spill, because `Storage::create` refuses an existing name. Nothing
    /// removes the leftovers (PostgreSQL removes temporary files at startup,
    /// `RemovePgTempFiles`, R-PG `src/backend/postmaster/postmaster.c:1332`).
    /// Fails until a sort tolerates or removes files left by an earlier one.
    fn audit_a_run_file_left_by_a_crashed_sort_does_not_fail_the_next_sort(ctx) {
        let dir = test_dirs().remove(0);
        let e = engine(dir.path(), crate::test_support::no_flush());
        let tmp = tempfile::tempdir_in(dir.path()).unwrap();
        // What a sort killed after its first spill leaves.
        FsStorage
            .create(&tmp.path().join("s-0"))
            .unwrap()
            .write_at(&[1; 100], 0)
            .unwrap();
        let input = records(20_000, ctx.rng().random::<u64>());
        let mut sorter =
            Sorter::new(Arc::new(FsStorage), tmp.path(), "s", e.pool(), MIN_MEMORY).unwrap();
        for (k, v) in &input {
            sorter
                .push(k, v)
                .unwrap_or_else(|err| panic!("a leftover run file fails the sort: {err}"));
        }
        let mut sorted = sorter.finish().unwrap();
        assert_eq!(drain(&mut sorted).len(), input.len());
    }
}

/// rmp #54: the bytes a spilling sort writes and reads through the storage
/// trait are counted by the fault storage: both are non-zero, and the
/// bytes written equal the sum of its run files' lengths, measured through
/// the storage while the files exist (one merge pass, so no run is removed
/// before the merge). Printed for the laboratory report.
#[test]
fn the_temporary_file_bytes_of_a_spilling_sort_are_counted() {
    let dir = crate::test_support::graph_dir();
    let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
    fault.skip_device_sync();
    let e = engine(dir.path(), fault.clone());
    let mut sorter = e.sorter(MIN_MEMORY).unwrap();
    for (k, v) in records(3_000, 5) {
        sorter.push(&k, &v).unwrap();
    }
    let mut sorted = sorter.finish().unwrap();
    let runs = sorted.files();
    assert!(runs > 1, "precondition: the sort spills runs");
    let written = fault.bytes(Kind::WriteAt, SORT_TEMP);
    // The runs are spill files in the database's `tmp/` (rmp #74).
    let tmp = dir.path().join(crate::storage::spill::TMP);
    let lengths: u64 = fault
        .list(&tmp)
        .unwrap()
        .iter()
        .filter(|n| is_sort_temp(n))
        .map(|n| fault.open(&tmp.join(n)).unwrap().len().unwrap())
        .sum();
    assert_eq!(drain(&mut sorted).len(), 3_000);
    let read = fault.bytes(Kind::ReadAt, SORT_TEMP);
    println!(
        "SORT temp-file bytes: runs={runs} written={written} read={read} run_lengths={lengths}"
    );
    assert!(written > 0 && read > 0);
    assert_eq!(
        written, lengths,
        "bytes written against the run files' lengths"
    );
    // The merge reads every run back.
    assert_eq!(read, written);
}

use crate::storage::spill::tests::Quota;

/// The records of `sorted`, drained.
fn drain_all(mut sorted: Sorted) -> Vec<(Vec<u8>, Vec<u8>)> {
    drain(&mut sorted)
}

lpg_test! {
    /// rmp #86: a statement's sort takes keys longer than 1 024 bytes and
    /// longer than 65 535 bytes (a `u32` key length), sorts them correctly
    /// among short ones through spilled runs and a multi-run merge, while an
    /// index build's sort still rejects a key longer than 1 024 bytes.
    fn keys_longer_than_1024_and_65535_bytes_sort_in_a_statement_sort(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut rng = ctx.stream("rng");
        let mut input = records(3_000, rng.random());
        for i in 0..40u32 {
            let len = if i % 2 == 0 {
                rng.random_range(1_025..4_000)
            } else {
                rng.random_range(65_536..70_000)
            };
            let mut k = vec![0u8; len];
            rng.fill(&mut k[..]);
            // Long keys that share a long prefix compare past byte 65 535.
            if i % 4 == 1 {
                k[..65_536].fill(0x5A);
            }
            k.extend_from_slice(&(10_000 + i).to_be_bytes());
            input.push((k, vec![i as u8; 10]));
        }
        let mut b = Quota::new(e.pool(), 256 << 10);
        let mut sorter = e.op_sorter();
        for (k, v) in &input {
            sorter.push_in(k, v, &mut b).unwrap();
        }
        assert!(sorter.runs() > 2, "precondition: the sort spills");
        let out = drain_all(sorter.finish_in(&mut b).unwrap());
        let mut expected = input;
        expected.sort();
        assert!(out == expected, "long keys out of order");
        let mut index_sort = e.sorter(MIN_MEMORY).unwrap();
        assert!(matches!(
            index_sort.push(&[1; 1_025], b""),
            Err(Error::InvalidArgument(_))
        ));
        index_sort.push(&[1; 1_024], b"").unwrap();
    }
}

lpg_test! {
    /// rmp #86: a record larger than the sort's arena (values of 300 KiB and
    /// 1 MiB, under a budget of 128 KiB) is written as a run of its own and
    /// comes back in order; the merge asks for two buffers of the longest
    /// record past the quota. The files are removed afterwards.
    fn a_record_larger_than_the_arena_sorts(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut input = records(2_000, ctx.rng().random::<u64>());
        input.insert(500, (b"m-large".to_vec(), vec![3; 300 << 10]));
        input.insert(1_500, (b"a-larger".to_vec(), vec![4; 1 << 20]));
        let mut b = Quota::new(e.pool(), 128 << 10);
        let mut sorter = e.op_sorter();
        for (k, v) in &input {
            sorter.push_in(k, v, &mut b).unwrap();
            assert!(sorter.allocated() as u64 <= sorter.granted());
        }
        assert!(
            sorter.granted() <= 128 << 10,
            "the arena stayed within the quota"
        );
        let musts = b.musts;
        let out = drain_all(sorter.finish_in(&mut b).unwrap());
        assert!(
            b.musts > musts,
            "the merge asked for its read buffers past the quota"
        );
        let mut expected = input;
        expected.sort();
        assert!(out == expected, "a large record is out of order or lost");
        let tmp = dir.as_path().join(crate::storage::spill::TMP);
        assert!(FsStorage.list(&tmp).unwrap().is_empty(), "files left");
    }
}

lpg_test! {
    /// rmp #86: a statement's sort grows its reservation as it needs it and
    /// never past the quota: a three-record sort is granted the 64 KiB
    /// minimum and writes no file; an input 20 times the quota spills, the
    /// budget's reservation never exceeds the quota (checked on the accountant
    /// after every record), the buffers never exceed what was granted, the
    /// merge passes call the status check once per record, and the output is
    /// sorted.
    fn a_statement_sort_grows_within_its_quota(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let base = e.accountant().used();
        let quota = 512 << 10;
        let mut b = Quota::new(e.pool(), quota);
        let mut small = e.op_sorter();
        for (k, v) in records(3, ctx.rng().random::<u64>()) {
            small.push_in(&k, &v, &mut b).unwrap();
        }
        assert_eq!(small.granted(), MIN_MEMORY);
        let sorted = small.finish_in(&mut b).unwrap();
        assert_eq!(sorted.files(), 0);
        drop(sorted);
        drop(b);
        let mut b = Quota::new(e.pool(), quota);
        let mut input = Vec::new();
        let mut sd: u64 = ctx.rng().random();
        while input.len() < 20 * quota as usize / 80 {
            input.extend(records(1_000, sd));
            sd = sd.wrapping_add(1);
        }
        let mut sorter = e.op_sorter();
        for (k, v) in &input {
            sorter.push_in(k, v, &mut b).unwrap();
            assert!(
                e.accountant().used() - base <= quota,
                "the reservation passed the quota"
            );
            assert!(sorter.allocated() as u64 <= sorter.granted());
        }
        assert!(sorter.runs() >= 10, "{} runs", sorter.runs());
        let runs = sorter.runs();
        let out = drain_all(sorter.finish_in(&mut b).unwrap());
        assert!(b.peak <= quota, "{} > {quota}", b.peak);
        println!(
            "statement sort: {} records, {runs} runs, {} merge-pass ticks",
            out.len(),
            b.ticks
        );
        let mut expected = input;
        expected.sort();
        assert!(out == expected);
        drop(b);
        assert_eq!(e.accountant().used(), base);
    }
}

lpg_test! {
    /// rmp #662: a sort that ends within fewer bytes than it was granted, in
    /// memory or after several runs, keeps no more than them, returns the same
    /// records, and leaves no file; one that was granted no more stays in
    /// memory.
    fn a_sort_ends_within_the_bytes_it_may_keep(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let most = 128 << 10;
        for (n, runs, large) in [(4_000, 0, false), (60_000, 2, false), (4_000, 1, true)] {
            let mut input = records(n, ctx.rng().random());
            if large {
                input.push((b"a-large".to_vec(), vec![4; 1 << 20]));
            }
            let mut b = Quota::new(e.pool(), 1 << 20);
            let mut sorter = e.op_sorter();
            for (k, v) in &input {
                sorter.push_in(k, v, &mut b).unwrap();
            }
            assert!(sorter.granted() > most && sorter.runs() >= runs, "precondition");
            let sorted = sorter.finish_within(most, &mut b).unwrap();
            assert!(sorted.files() > 0);
            assert!(sorted.granted() <= if large { 3 << 20 } else { most });
            input.sort();
            assert!(drain_all(sorted) == input, "{n} records");
        }
        let mut b = Quota::new(e.pool(), 1 << 20);
        let mut sorter = e.op_sorter();
        sorter.push_in(b"k", b"v", &mut b).unwrap();
        assert_eq!(sorter.finish_within(most, &mut b).unwrap().files(), 0);
        let tmp = dir.as_path().join(crate::storage::spill::TMP);
        assert!(FsStorage.list(&tmp).unwrap().is_empty(), "files left");
    }
}

/// A budget that grants up to `quota` bytes and only counts them: what a
/// sort asked for, without a reservation behind it.
struct Counted {
    quota: u64,
    granted: u64,
}

impl Budget for Counted {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        if self.granted + bytes > self.quota {
            return Ok(false);
        }
        self.granted += bytes;
        Ok(true)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        self.granted += bytes;
        Ok(())
    }
}

lpg_test! {
    /// rmp #133: every growth of a statement's sort is charged before its
    /// buffers move. The heap the sort holds during each push, measured with
    /// the allocation counter (whose `realloc` holds the old and the new
    /// buffer together, as a move does), never exceeds what the budget
    /// granted, across every doubling of the arena and the index from the
    /// 64 KiB minimum to several MiB.
    fn every_growth_of_a_statement_sort_is_charged_before_it_moves(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut b = Counted {
            quota: 64 << 20,
            granted: 0,
        };
        let mut sorter = e.op_sorter();
        let mut sd: u64 = ctx.rng().random();
        let mut bytes = 0usize;
        let mut growths = 0;
        let mut over = Vec::new();
        while bytes < 3 << 20 {
            for (k, v) in records(1_000, sd) {
                let held = sorter.allocated() as u64;
                let granted = sorter.granted();
                let info = allocation_counter::measure(|| sorter.push_in(&k, &v, &mut b).unwrap());
                let heap = held + info.bytes_max;
                if sorter.granted() > granted {
                    growths += 1;
                    println!(
                        "growth {growths}: heap {heap} B, charge {} B",
                        sorter.granted()
                    );
                }
                if heap > sorter.granted() {
                    over.push((growths, heap, sorter.granted()));
                }
                assert_eq!(sorter.granted(), b.granted);
                bytes += HEAD + k.len() + v.len();
            }
            sd = sd.wrapping_add(1);
        }
        assert_eq!(sorter.runs(), 0, "the input fits the budget");
        assert!(growths >= 6, "{growths} growth steps");
        assert!(
            over.is_empty(),
            "(growth, heap B, charge B) where the heap passed the charge: {over:?}"
        );
    }
}

/// Sorts records of [`records`] in `dir` with `memory` bytes through a
/// [`HandleTrackingStorage`] that refuses more than `limit` open files,
/// until at least `runs` runs are written; checks that at most one file is
/// open while the sort takes input and that the output equals the input
/// sorted in memory, then that every file is closed and removed. Returns
/// the runs written.
fn sort_with_open_limit(dir: &Path, seed: u64, memory: u64, limit: usize, runs: usize) -> usize {
    use crate::test_support::storage::{HandleTrackingStorage, Handles};
    let e = engine(dir, crate::test_support::no_flush());
    let tmp = tempfile::tempdir_in(dir).unwrap();
    let handles = Arc::new(Handles::new(limit));
    let storage = Arc::new(HandleTrackingStorage::new(
        Box::new(FsStorage),
        handles.clone(),
    ));
    let mut sorter = Sorter::new(storage.clone(), tmp.path(), "s", e.pool(), memory).unwrap();
    let mut input = Vec::new();
    let mut sd = seed;
    while sorter.runs() < runs {
        let more = records(1_000, sd);
        sd = sd.wrapping_add(1);
        for (k, v) in &more {
            sorter.push(k, v).unwrap();
            assert!(
                handles.count() <= 1,
                "{} files open during input",
                handles.count()
            );
        }
        input.extend(more);
    }
    let written = sorter.runs();
    let mut sorted = sorter.finish().unwrap();
    assert!(sorted.files() <= limit);
    let out = drain(&mut sorted);
    input.sort();
    assert!(out == input, "the output is not the input sorted in memory");
    drop(sorted);
    assert_eq!(handles.count(), 0, "files left open");
    assert!(storage.list(tmp.path()).unwrap().is_empty(), "files left");
    written
}

lpg_test! {
    /// rmp #142: a sort of at least 1 000 runs at the minimum memory never
    /// holds more spill files open than its merge fan-in (the storage
    /// refuses one more with `EMFILE`, which would fail the sort), and its
    /// output equals the input sorted in memory. Before #142 every run
    /// stayed open until the merge: 1 000 files.
    fn a_sort_of_a_thousand_runs_holds_at_most_its_fan_in_open(ctx) {
        let fan_in = sorter_runs_bound();
        assert!(fan_in < MAX_FAN_IN, "precondition: the memory sets the fan-in");
        let seed = ctx.rng().random::<u64>();
        let runs = sort_with_open_limit(ctx.temp_dir(), seed, MIN_MEMORY, fan_in, 1_000);
        assert!(runs >= 1_000, "{runs} runs");
    }
}

lpg_test! {
    /// rmp #142: with memory for more than [`MAX_FAN_IN`] read buffers, a
    /// merge still opens at most [`MAX_FAN_IN`] files, and a sort of more
    /// runs than that merges in more than one pass and comes back sorted.
    fn a_merge_opens_at_most_max_fan_in_files_whatever_the_memory(ctx) {
        let memory = 1 << 20;
        let heap = 44 + HEAP_EXTRA;
        let by_memory = (memory as usize - heap) / (HEAD + 44 + 60 + BLOCK + heap);
        assert!(by_memory > MAX_FAN_IN, "precondition: the cap sets the fan-in");
        let seed = ctx.rng().random::<u64>();
        let runs = sort_with_open_limit(ctx.temp_dir(), seed, memory, MAX_FAN_IN, MAX_FAN_IN + 2);
        assert!(runs > MAX_FAN_IN, "{runs} runs");
    }
}

lpg_test! {
    /// rmp #184: a sort that owns its budget writes runs that fill it. For
    /// reservations of 64 KiB, 256 KiB and 1 MiB, the record bytes of each
    /// run average at least half the reservation (they were at most a
    /// third at 128 KiB and 256 KiB while the buffers grew by doubling and
    /// each move held the old buffers beside the new ones); the buffers
    /// never hold more than the reservation, and the sort asks no memory
    /// past it.
    fn the_runs_of_a_sort_with_its_own_budget_fill_the_budget(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut seed: u64 = ctx.rng().random();
        for memory in [MIN_MEMORY, 256 << 10, 1 << 20] {
            let tmp = tempfile::tempdir_in(&dir).unwrap();
            let mut sorter =
                Sorter::new(Arc::new(FsStorage), tmp.path(), "s", e.pool(), memory).unwrap();
            // Record bytes pushed, and those in the runs written so far.
            let (mut pushed, mut spilled) = (0u64, 0u64);
            while sorter.runs() < 4 {
                for (k, v) in records(1_000, seed) {
                    let runs = sorter.runs();
                    sorter.push(&k, &v).unwrap();
                    if sorter.runs() > runs {
                        spilled = pushed;
                    }
                    pushed += (HEAD + k.len() + v.len()) as u64;
                    assert!(sorter.allocated() as u64 <= memory, "{memory}");
                }
                seed = seed.wrapping_add(1);
            }
            let mean = spilled / sorter.runs() as u64;
            assert!(
                2 * mean >= memory,
                "{memory}-byte sort: runs of {mean} record bytes on average"
            );
            assert_eq!(sorter.granted(), memory, "nothing asked past the reservation");
            drop(sorter);
        }
    }
}

/// rmp #216: a sort of unique keys returns the same records in the same
/// order on 1, 3 and 8 workers, spilled (runs sorted in parts and
/// written in key ranges, one file each) or in
/// memory (the parts merged as it is read), read directly or merged ahead
/// on a thread of its own ([`Records`]), whose `current` returns the
/// record read last; the merge-ahead reservation is released at the end.
#[test]
fn workers_and_merging_ahead_do_not_change_a_sort_of_unique_keys() {
    let dir = test_dirs().remove(0);
    let e = engine(dir.path(), Arc::new(FsStorage));
    let input = records(20_000, 216);
    let mut want = input.clone();
    want.sort();
    let base = e.accountant().used();
    for memory in [MIN_MEMORY, 512 << 10, 8 << 20] {
        for workers in [1, 3, 8] {
            for ahead in [false, true] {
                let tmp = tempfile::tempdir_in(dir.path()).unwrap();
                let mut s =
                    Sorter::new(Arc::new(FsStorage), tmp.path(), "sort", e.pool(), memory).unwrap();
                s.set_workers(workers);
                for (k, v) in &input {
                    s.push(k, v).unwrap();
                }
                assert_eq!(s.runs() > 0, memory < 8 << 20);
                // A spilled run of a sort with workers is written in key
                // ranges, one file each (rmp #216, #219).
                assert_eq!(
                    s.run_files() > s.runs(),
                    workers > 1 && memory < 8 << 20,
                    "memory {memory}, workers {workers}: {} files, {} runs",
                    s.run_files(),
                    s.runs()
                );
                let mut r = Records::new(s.finish().unwrap(), &e, ahead, 4096);
                assert_eq!(matches!(r, Records::Ahead(_)), ahead);
                let mut got = Vec::new();
                while let Some((k, v)) = r.next_record().unwrap() {
                    got.push((k.to_vec(), v.to_vec()));
                    let (ck, cv) = r.current().unwrap().expect("the record read last");
                    assert_eq!(got.last(), Some(&(ck.to_vec(), cv.to_vec())));
                }
                assert!(
                    got == want,
                    "memory {memory}, workers {workers}, ahead {ahead}"
                );
                drop(r);
                assert_eq!(e.accountant().used(), base);
            }
        }
    }
}

/// A random key of 0 to `max` bytes over a small alphabet, so that equal
/// keys and shared prefixes are common.
fn small_key(rng: &mut impl RngExt, max: usize) -> Vec<u8> {
    let n = rng.random_range(0..=max);
    (0..n).map(|_| rng.random_range(0..3u8)).collect()
}

lpg_test! {
    /// rmp #241: the inline key comparison orders keys of every length,
    /// the shorter one at most 16 bytes (words, then bytes) or longer
    /// (`memcmp`), exactly as the slice order does, equal keys and
    /// prefixes included.
    fn key_cmp_is_the_byte_order(ctx) {
        let mut rng = ctx.stream("keys");
        for _ in 0..200_000 {
            let a = small_key(&mut rng, 40);
            let b = if rng.random_range(0..4) == 0 {
                a.clone()
            } else {
                small_key(&mut rng, 40)
            };
            assert_eq!(key_cmp(&a, &b), a.cmp(&b), "{a:?} {b:?}");
        }
        for (a, b) in [
            (&[][..], &[0u8][..]),
            (&[1, 2, 3, 4, 5, 6, 7, 8], &[1, 2, 3, 4, 5, 6, 7, 8, 0]),
            (&[0xff; 16], &[0xff; 17]),
            (&[0x80, 0, 0, 0, 0, 0, 0, 0, 1], &[0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2]),
        ] {
            assert_eq!(key_cmp(a, b), a.cmp(b));
            assert_eq!(key_cmp(b, a), b.cmp(a));
        }
    }
}

lpg_test! {
    /// rmp #241: the tree of losers merges sorted sources with many equal
    /// keys in the order of the binary heap it replaced: by key, then
    /// source, each source in its own order, for 0 to 70 sources (more
    /// than [`MAX_FAN_IN`]), empty sources included.
    fn the_tree_of_losers_merges_in_key_then_source_order(ctx) {
        let mut rng = ctx.stream("losers");
        for n in (0..=70).chain([MAX_FAN_IN, MAX_FAN_IN + 1, 128]) {
            let sources: Vec<Vec<(u8, u32)>> = (0..n)
                .map(|s| {
                    let len = rng.random_range(0..40);
                    let mut keys: Vec<u8> = (0..len).map(|_| rng.random_range(0..8u8)).collect();
                    keys.sort_unstable();
                    keys.into_iter()
                        .enumerate()
                        .map(|(i, k)| (k, (s * 1000 + i) as u32))
                        .collect()
                })
                .collect();
            let mut want: Vec<(u8, usize, u32)> = sources
                .iter()
                .enumerate()
                .flat_map(|(s, src)| src.iter().map(move |&(k, v)| (k, s, v)))
                .collect();
            want.sort_unstable();
            let mut at = vec![0usize; n];
            let gt = |at: &[usize], a: usize, b: usize| -> bool {
                match (sources[a].get(at[a]), sources[b].get(at[b])) {
                    (None, _) => true,
                    (_, None) => false,
                    (Some(x), Some(y)) => x.0.cmp(&y.0).then(a.cmp(&b)).is_gt(),
                }
            };
            let mut tree = Losers::new(n, |a, b| gt(&at, a, b));
            let mut got = Vec::new();
            while let Some(w) = tree.winner() {
                let Some(&(k, v)) = sources[w].get(at[w]) else {
                    break;
                };
                got.push((k, w, v));
                at[w] += 1;
                tree.replay(|a, b| gt(&at, a, b));
            }
            assert_eq!(got, want, "{n} sources");
        }
    }
}

/// A record: key and value.
type Rec = (Vec<u8>, Vec<u8>);

/// Sorts `input` with `memory` bytes and `workers` workers in a fresh
/// directory of `dir`; returns the output and the runs written, after
/// checking that every file was removed once the output was read.
fn sort_all(
    dir: &Path,
    e: &Engine,
    input: &[Rec],
    memory: u64,
    workers: usize,
) -> (Vec<Rec>, usize) {
    let tmp = tempfile::tempdir_in(dir).unwrap();
    let mut s = Sorter::new(Arc::new(FsStorage), tmp.path(), "s", e.pool(), memory).unwrap();
    s.set_workers(workers);
    for (k, v) in input {
        s.push(k, v).unwrap();
    }
    let runs = s.runs();
    let out = drain_all(s.finish().unwrap());
    assert!(FsStorage.list(tmp.path()).unwrap().is_empty(), "files left");
    (out, runs)
}

lpg_test! {
    /// rmp #241: a sort with many equal keys and keys shorter than,
    /// as long as and longer than 16 bytes returns its records with keys
    /// in order, every record once, in memory, spilled in a single merge,
    /// and spilled in more runs than [`MAX_FAN_IN`] (intermediate passes);
    /// the same input sorted twice comes back in the same order.
    fn equal_keys_sort_in_memory_and_spilled_past_the_fan_in(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut rng = ctx.stream("input");
        let input: Vec<Rec> = (0..150_000u32)
            .map(|i| (small_key(&mut rng, 24), i.to_le_bytes().to_vec()))
            .collect();
        let mut want = input.clone();
        want.sort();
        for (memory, spilled, past_fan_in) in
            [(12 << 20, false, false), (1 << 20, true, false), (MIN_MEMORY, true, true)]
        {
            let (out, runs) = sort_all(&dir, &e, &input, memory, 1);
            assert_eq!(runs > 0, spilled, "memory {memory}: {runs} runs");
            assert_eq!(runs > MAX_FAN_IN, past_fan_in, "memory {memory}: {runs} runs");
            assert!(out.windows(2).all(|w| w[0].0 <= w[1].0), "memory {memory}: keys out of order");
            let mut sorted = out.clone();
            sorted.sort();
            assert!(sorted == want, "memory {memory}: records lost or added");
            let (again, _) = sort_all(&dir, &e, &input, memory, 1);
            assert!(again == out, "memory {memory}: a second sort's order differs");
        }
    }
}

lpg_test! {
    /// rmp #241: a sort of unique keys, spilled in more runs than
    /// [`MAX_FAN_IN`], returns the input sorted on 1, 2 and 5 workers (runs
    /// sorted in parts and written in key ranges, merged by the tree of
    /// losers in several passes).
    fn unique_keys_past_the_fan_in_sort_on_every_worker_count(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut input = records(60_000, ctx.rng().random::<u64>());
        let mut rng = ctx.stream("short");
        // Keys of 9 and 16 bytes, as the projection's sorts have.
        for i in 0..60_000u64 {
            let mut k = vec![rng.random_range(0..3u8)];
            if i % 2 == 0 {
                k.extend_from_slice(&(i / 7).to_be_bytes()[1..]);
            }
            k.extend_from_slice(&i.to_be_bytes());
            input.push((k, Vec::new()));
        }
        let mut want = input.clone();
        want.sort();
        for workers in [1, 2, 5] {
            let (out, runs) = sort_all(&dir, &e, &input, MIN_MEMORY, workers);
            assert!(runs > MAX_FAN_IN, "workers {workers}: {runs} runs");
            assert!(out == want, "workers {workers}");
        }
    }
}

lpg_test! {
    /// rmp #241 round 2 (A3): a statement's sort told its input
    /// ([`Sorter::expect`]) sizes its buffers once, from what its budget
    /// grants: one growth, no run, the records in order; with a budget
    /// that grants less, its first sizing halves until the budget grants
    /// it, and the sort spills with the same output.
    fn a_declared_input_sizes_the_buffers_once(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let input = records(20_000, ctx.rng().random());
        let bytes: u64 = input.iter().map(|(k, v)| (HEAD + k.len() + v.len()) as u64).sum();
        let mut want = input.clone();
        want.sort();
        for quota in [64u64 << 20, 1 << 20] {
            let mut b = Counted { quota, granted: 0 };
            let mut sorter = e.op_sorter();
            sorter.expect(input.len() as u64, bytes);
            let mut growths = 0;
            let mut last = 0;
            for (k, v) in &input {
                sorter.push_in(k, v, &mut b).unwrap();
                if sorter.granted() != last {
                    growths += 1;
                    last = sorter.granted();
                }
            }
            assert!(sorter.granted() <= quota);
            if quota == 64 << 20 {
                assert_eq!(growths, 1, "sized once");
                assert_eq!(sorter.runs(), 0, "no run");
                assert!(sorter.allocated() as u64 <= sorter.granted());
            } else {
                assert!(sorter.runs() > 0, "spilled at the smaller grant");
            }
            let got = drain_all(sorter.finish_in(&mut b).unwrap());
            assert!(got == want, "quota {quota}");
        }
    }
}

lpg_test! {
    /// rmp #241 round 2 (A1): a sort merged ahead within a task budget
    /// whose tokens are all held by others merges on its reader instead,
    /// with the same records; with tokens free its tasks never exceed the
    /// budget.
    fn merging_ahead_within_a_full_budget_runs_on_the_reader(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let input = records(20_000, ctx.rng().random());
        let mut want = input.clone();
        want.sort();
        for held in [true, false] {
            let tasks = crate::workers::Tasks::new(2);
            let tokens: Vec<_> = if held {
                (0..2).filter_map(|_| tasks.try_take()).collect()
            } else {
                Vec::new()
            };
            let tmp = tempfile::tempdir_in(dir.as_path()).unwrap();
            let mut s =
                Sorter::new(Arc::new(FsStorage), tmp.path(), "sort", e.pool(), MIN_MEMORY).unwrap();
            s.set_tasks(tasks.clone());
            for (k, v) in &input {
                s.push(k, v).unwrap();
            }
            let Ok(mut p) = s.finish().unwrap().prefetch(&e, 4096, true, Some(&tasks)) else {
                panic!("merged ahead");
            };
            let mut got = Vec::new();
            while let Some((k, v)) = p.next_record().unwrap() {
                got.push((k.to_vec(), v.to_vec()));
            }
            drop(p);
            assert!(got == want, "tokens held: {held}");
            assert!(tasks.peak() <= 2, "peak {}", tasks.peak());
            drop(tokens);
        }
    }
}

lpg_test! {
    /// rmp #413: a merge task holds the engine's core only while it reserves
    /// memory for a record longer than a batch, and dropping the reader waits
    /// for the task. The database therefore closes and opens again at once
    /// after a reader is dropped wherever its task is.
    fn dropping_a_reader_merged_ahead_leaves_no_task_with_the_engine(ctx) {
        let dir = ctx.temp_dir().to_path_buf();
        let mut e = engine(&dir, crate::test_support::no_flush());
        for round in 0..24usize {
            let mut b = Counted {
                quota: 64 << 20,
                granted: 0,
            };
            let mut s = e.op_sorter();
            for i in 0..32u8 {
                // Every record is longer than a batch.
                s.push_in(&[i], &[i; 16 << 10], &mut b).unwrap();
            }
            let Ok(mut p) = s.finish_in(&mut b).unwrap().prefetch(&e, 4096, true, None) else {
                panic!("merged ahead");
            };
            for i in 0..round % 6 {
                let (k, _) = p.next_record().unwrap().unwrap();
                assert_eq!(k, [i as u8]);
            }
            drop(p);
            e.close().unwrap();
            e = Engine::open(
                &dir,
                crate::test_support::no_flush(),
                CAP,
                Arc::new(RecordingSink::default()),
            )
            .unwrap();
        }
    }
}

/// A budget that grants up to `quota` bytes and counts the bytes it is told
/// of, whose status check fails once they pass `stop`.
struct Stopping {
    quota: u64,
    granted: u64,
    walked: u64,
    stop: u64,
}

impl Stopping {
    fn new(quota: u64, stop: u64) -> Stopping {
        Stopping {
            quota,
            granted: 0,
            walked: 0,
            stop,
        }
    }
}

impl Budget for Stopping {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool> {
        if self.granted + bytes > self.quota {
            return Ok(false);
        }
        self.granted += bytes;
        Ok(true)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<()> {
        self.granted += bytes;
        Ok(())
    }

    fn walked(&mut self, bytes: u64) -> Result<()> {
        self.walked += bytes;
        if self.walked > self.stop {
            return Err(Error::Stopped(crate::tx::status::Reason::Cancelled));
        }
        Ok(())
    }
}

lpg_test! {
    /// rmp #417: the in-memory sort of long keys that tie in their prefixes
    /// tells its budget of the bytes it compares, and stops at the first
    /// comparison after the status check fails, whether the input ends or a
    /// run is spilled. Left alone, it returns the byte order, short keys and
    /// equal keys among the long ones. Keys of at most 1 024 bytes count
    /// nothing.
    fn a_sort_of_long_keys_stops_within_the_bytes_it_compares(ctx) {
        const KEY: usize = 128 << 10;
        const MIB: u64 = 1 << 20;
        let dir = ctx.temp_dir().to_path_buf();
        let e = engine(dir.as_path(), crate::test_support::no_flush());
        let mut rng = ctx.stream("keys");
        let mut input: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        for i in 0..64u8 {
            // The keys differ in their last bytes only; some are equal.
            let mut k = vec![b'k'; KEY];
            k[KEY - 1] = rng.random_range(0..32);
            input.push((k, vec![i]));
        }

        // In memory: the comparisons of the whole sort pass 8 MiB.
        let mut b = Stopping::new(1 << 30, 4 * MIB);
        let mut sorter = e.op_sorter();
        for (k, v) in &input {
            sorter.push_in(k, v, &mut b).unwrap();
        }
        assert_eq!((sorter.runs(), b.walked), (0, 0));
        let r = sorter.finish_in(&mut b).map(drop);
        assert!(matches!(r, Err(Error::Stopped(_))), "{r:?}");
        assert!(b.walked <= 4 * MIB + KEY as u64, "{} B", b.walked);

        // The sort of the first run, before it is written.
        let mut b = Stopping::new(4 * MIB, MIB / 2);
        let mut sorter = e.op_sorter();
        let r = input.iter().try_for_each(|(k, v)| sorter.push_in(k, v, &mut b));
        assert!(matches!(r, Err(Error::Stopped(_))), "{r:?}");
        assert_eq!(sorter.runs(), 0);
        assert!(b.walked <= MIB / 2 + KEY as u64, "{} B", b.walked);
        drop(sorter);

        // Left alone, with keys of every length among them.
        for _ in 0..500 {
            let mut k = vec![b'k'; rng.random_range(0..2_000)];
            if let Some(last) = k.last_mut() {
                *last = rng.random();
            }
            input.push((k, Vec::new()));
        }
        let mut b = Stopping::new(1 << 30, u64::MAX);
        let mut sorter = e.op_sorter();
        for (k, v) in &input {
            sorter.push_in(k, v, &mut b).unwrap();
        }
        let mut out = drain_all(sorter.finish_in(&mut b).unwrap());
        assert!(b.walked > 8 * MIB, "{} B", b.walked);
        assert!(out.is_sorted_by(|x, y| x.0 <= y.0));
        out.sort();
        input.sort();
        assert!(out == input);

        // Short keys count nothing.
        let mut b = Stopping::new(1 << 30, 0);
        let mut sorter = e.op_sorter();
        for i in 0..2_000u32 {
            let mut k = vec![b'k'; 1_020];
            k.extend(i.reverse_bits().to_be_bytes());
            sorter.push_in(&k, b"", &mut b).unwrap();
        }
        let out = drain_all(sorter.finish_in(&mut b).unwrap());
        assert!(out.len() == 2_000 && out.is_sorted());
        assert_eq!(b.walked, 0);
    }
}
