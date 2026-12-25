//! The fault-injection crash suite (TS-30 Durability, rmp #20).
//!
//! One harness drives every Sprint 1 write path ([`Workload`]): commits
//! (with one checkpoint and one segment created ahead of use), a
//! checkpoint that recycles a segment, the checkpoint at the end of
//! recovery, backup, restore, migration, and a bulk load (an external sort
//! that spills runs, then a bulk build and its install). Each runs on
//! [`FaultStorage`] over the file system, with a model of the commits that
//! returned.
//!
//! - **Crash-point sweep** (R1). A dry run counts the workload's crash
//!   points: its `write_at`, `sync_data`, `sync_dir`, `rename`, `create`,
//!   `remove` and `reserve` calls. Then, for every `k`, the workload runs again and
//!   the storage stops after its `k`-th call ([`FaultStorage::crash_after`]);
//!   the crash keeps nothing of the unsynced state, a seeded subset of it,
//!   or tears it at 512 bytes; the last two modes also keep a seeded prefix
//!   of the unsynced creations, renames and removals ([`Crash`]).
//! - **Failure sweep** (R2, R8). The `n`-th call of a kind fails with `EIO`
//!   or `ENOSPC` ([`FaultStorage::fail_nth`]): every `sync_data` and every
//!   kind with `EIO` in the commits workload; every reservation, creation
//!   and write with `ENOSPC` in every workload. A failed `sync_data` drops
//!   the file's unsynced writes from what can become durable (R8). In the
//!   commits workload, the `n`-th page-copy reservation of TS-16 step 6
//!   also fails, for every `n`, so that the undo of a batch that has
//!   already changed pages runs ([`Arm::FailCopy`]).
//! - **Oracle.** ENOSPC or a refused memory reservation fails only the
//!   commit that needed it, which leaves the database usable, readable and
//!   equal to the model of the commits that returned; any other failure
//!   makes it unusable. After a reopen, the database equals the model after
//!   a prefix of the attempted commits that includes every commit that
//!   returned, and passes the integrity check (TS-12). Every batch also
//!   inserts its own marker key first, so a failed batch that came back is
//!   seen even though later batches rewrite the same keys. For backup, restore
//!   and migration, each location opens as the old or the new database and
//!   matches that database's model; a restored one has a UUID that is not
//!   the source's, and opens twice with it (rmp #528); a backup without a
//!   valid `MANIFEST` is refused by restore. A target a restore left without `CONTROL`
//!   then takes, on alternate runs, a second restore or a create, whose
//!   database is empty and passes the integrity check.
//!
//! Corruption cases, misdirected and lost writes (R9) and the checkpoint
//! call order (R3) are separate tests below. The crash seeds come from the
//! test's seed (TS-30 Seed chain, R5).
//!
//! The method follows SQLite's crash and fault-injection tests: a VFS that
//! simulates a power loss after a chosen sync (R-SQLITE `src/test6.c`), and
//! a loop that fails the `N`-th operation for `N` = 1, 2, … until no fault
//! fires (R-LIBSQL `libsql-sqlite3/test/malloc_common.tcl:41-50,
//! 326-385`).

use crate::sync::Arc;
use crate::sync::atomic::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::suite_dirs;
use crate::obs::recording::RecordingSink;
use crate::ops::backup::{MANIFEST, MANIFEST_TMP};
use crate::ops::migrate::migrate_with;
use crate::ops::migrate::tests::{TEST_FORMATS, downgrade_to_format_0};
use crate::ops::restore::restore;
use crate::storage::btree::{Tree, Write};
use crate::storage::engine::{CONTROL, Engine, Tuning, data_name};
use crate::storage::error::Error;
use crate::storage::fault::{Call, Crash, Fault, FaultStorage, Kind};
use crate::storage::sort::{MIN_MEMORY, is_sort_temp};
use crate::storage::spill::TMP;
use crate::storage::wal::parse_segment_name;
use crate::storage::{FsStorage, Storage};
use crate::test_support::lpg_test;
use crate::test_support::random::stream_seed;
use crate::tx::Isolation;
use crate::tx::commit::Ids;

const CAP: u64 = 32 << 20;
/// Keys loaded before every workload: about 24 leaves of 400-byte values.
const KEYS: u32 = 400;
/// Keys between two keys of one batch, so that a batch changes 25 leaves.
const STRIDE: usize = 16;

type Model = BTreeMap<Vec<u8>, Vec<u8>>;

fn key(i: u32) -> Vec<u8> {
    format!("k{i:05}").into_bytes()
}

/// No periodic checkpoint: the workloads run their own.
fn tuning() -> Tuning {
    Tuning {
        checkpoint_interval: Duration::from_secs(3600),
        checkpoint_commits: u64::MAX,
        ..Tuning::default()
    }
}

/// Batch `c` of a workload: first its own marker key `m<c>`, so that a
/// failed batch that came back is visible even where later batches rewrite
/// its other keys; then the values of every `STRIDE`-th key become `c`;
/// every seventh batch also deletes one key.
fn batch(c: u32) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let mut b: Vec<(Vec<u8>, Option<Vec<u8>>)> = vec![(
        format!("m{c:05}").into_bytes(),
        Some(c.to_le_bytes().to_vec()),
    )];
    b.extend(
        (0..KEYS)
            .step_by(STRIDE)
            .map(|i| (key(i), Some(vec![c as u8; 400]))),
    );
    if c.is_multiple_of(7) {
        b.push((key(c % KEYS + 1), None));
    }
    b
}

fn apply(m: &mut Model, b: &[(Vec<u8>, Option<Vec<u8>>)]) {
    for (k, v) in b {
        match v {
            Some(v) => m.insert(k.clone(), v.clone()),
            None => m.remove(k),
        };
    }
}

fn commit(e: &Engine, tree: Tree, b: &[(Vec<u8>, Option<Vec<u8>>)]) -> Result<(), Error> {
    let writes: Vec<Write<'_>> = b
        .iter()
        .map(|(k, v)| Write {
            tree,
            key: k,
            value: v.as_deref(),
            stamp: 0,
        })
        .collect();
    e.commit(&writes, Ids::default()).map(drop)
}

fn sink() -> Arc<RecordingSink> {
    Arc::new(RecordingSink::default())
}

fn entries(e: &Engine, tree: Tree) -> Model {
    let mut out = Model::new();
    e.store()
        .scan_prefix(tree, b"", |k, v| {
            out.insert(k.to_vec(), v.to_vec());
            true
        })
        .unwrap();
    out
}

fn assert_intact(e: &Engine, what: &str) {
    // The trees the suite creates outside the catalog: the workload's,
    // then the side tree or the bulk-built tree ([`BULK_TREE`]).
    let raw = [crate::catalog::CREATED_TREES + 1, BULK_TREE];
    let p = e.check_integrity_except(&raw).unwrap();
    assert!(p.is_empty(), "{what}: {p:?}");
    // TS-17: after any open, the statistics are exact.
    let stats = e.core().catalog.stats().exact();
    assert!(
        stats == crate::storage::graph::recount(e.core(), &e.store()).unwrap(),
        "{what}: the statistics differ from a recount"
    );
}

/// The Sprint 1 write paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Workload {
    Commits,
    Checkpoint,
    RecoveryCheckpoint,
    Backup,
    Restore,
    Migration,
    /// An external sort of unsorted records in the database location, whose
    /// runs spill to files, then a bulk build from it and its install.
    BulkLoad,
    /// Sprint 2 paths (audit Round A, rmp #35): serializable and
    /// snapshot-isolation commits with delete stamps, a tree drop, and
    /// garbage-collection groups ([`tx_batch`]); a graph created with its
    /// nodes and edges, then dropped, node and edge property updates, a
    /// node deletion, and a checkpoint's statistics batch (rmp #31, #32;
    /// [`tx_graph`]); two online index builds (rmp #33; [`tx_indexes`]).
    Transactions,
    /// A fast initial load (rmp #58, TS-26 steps 1 to 7) of [`FAST_NODES`]
    /// nodes and [`FAST_EDGES`] edges into the default graph, which has a
    /// uniqueness constraint and a range index: its sorts, its bottom-up
    /// builds, its install commit and its report file. Oracle: after
    /// reopen the graph is empty or complete, never partial, and passes the
    /// integrity check.
    FastLoad,
    /// [`Workload::FastLoad`] on a data file with too few reserved pages
    /// for its first run ([`near_extent`]), so that the load extends the
    /// file (rmp #379).
    FastLoadExtent,
    /// Two online index builds ([`tx_indexes`]) on a data file with too few
    /// reserved pages for their first run ([`near_extent`]), so that a
    /// build extends the file and commits a page count past its old end
    /// (rmp #379). Oracle: after reopen both builds end and the database
    /// passes the integrity check.
    IndexExtent,
}

/// What a run arms before the workload.
#[derive(Debug, Clone, Copy)]
enum Arm {
    Nothing,
    CrashAfter(u64, Crash),
    Fail(Kind, u64, Fault),
    /// The `n`-th page-copy reservation of the workload fails with
    /// [`Error::MemoryLimit`] (TS-16 step 6).
    FailCopy(u64),
}

/// Records of the bulk-load workload: unsorted keys, small values and
/// every 400th value long enough for an overflow chain.
fn bulk_records() -> Vec<(Vec<u8>, Vec<u8>)> {
    const N: u32 = 3_000;
    (0..N)
        .map(|i| {
            let j = (i * 1_831) % N; // a permutation: 1 831 is prime to N
            let len = if j % 400 == 7 { 3_000 } else { 80 };
            (format!("b{j:05}").into_bytes(), vec![(j % 251) as u8; len])
        })
        .collect()
}

/// The tree of a bulk load: the next tree after the workload's own, which
/// follows the trees create makes (TS-17 Creation).
const BULK_TREE: u64 = crate::catalog::CREATED_TREES + 2;

/// The directories and storage of one run.
struct Run {
    db: tempfile::TempDir,
    target: tempfile::TempDir,
    restored: tempfile::TempDir,
    fault: Arc<FaultStorage>,
}

/// State carried from the setup to the oracle.
struct State {
    engine: Option<Engine>,
    tree: Tree,
    /// The model after the setup.
    base: Model,
    /// Batches the workload attempts, in order, after the setup.
    attempted: Vec<u32>,
    /// How many of `attempted` returned.
    acked: usize,
    /// Whether the bulk load returned.
    loaded: bool,
    /// [`Workload::Transactions`]: the tree it drops, and its entries.
    side: Option<(Tree, Model)>,
    /// [`Workload::Transactions`]: the rows of the default graph.
    rows: Option<Rows>,
    /// [`Workload::Transactions`]: whether both index creations returned.
    indexed: bool,
}

impl Run {
    fn new(base: &Path) -> Run {
        let fault = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        // FaultStorage models durability itself; the device flush adds only
        // its latency (DECISION 77 on rmp task #15).
        fault.skip_device_sync();
        Run {
            db: tempfile::tempdir_in(base).unwrap(),
            target: tempfile::tempdir_in(base).unwrap(),
            restored: tempfile::tempdir_in(base).unwrap(),
            fault,
        }
    }

    fn storage(&self) -> Arc<dyn Storage> {
        self.fault.clone()
    }

    fn create(&self) -> (Engine, Tree, Model) {
        let e = Engine::create_tuned(
            self.db.path(),
            self.storage(),
            CAP,
            crate::test_support::OWNER,
            sink(),
            tuning(),
        )
        .unwrap();
        let tree = e.create_trees(1).unwrap()[0];
        let load: Vec<(Vec<u8>, Option<Vec<u8>>)> =
            (0..KEYS).map(|i| (key(i), Some(vec![0; 400]))).collect();
        for half in load.chunks(load.len() / 2) {
            commit(&e, tree, half).unwrap();
        }
        let m = entries(&e, tree);
        (e, tree, m)
    }

    fn open(&self, dir: &Path) -> Result<Engine, Error> {
        Engine::open_tuned(dir, self.storage(), CAP, sink(), tuning())
    }
}

/// The oracle of a failed checkpoint: a checkpoint that fails and leaves
/// the database usable failed with ENOSPC or a refused memory reservation
/// in its statistics batch or in the creation of a segment for its group,
/// undone, with no `CONTROL` written (TS-11 Statistics batch failure);
/// every other failure, a failed write with ENOSPC included, leaves the
/// database unusable (TS-12). Returns whether the workload goes on.
fn checkpoint_failed(e: &Engine, err: &Error) -> bool {
    if e.check().is_err() {
        return false;
    }
    assert!(
        err.is_no_space() || matches!(err, Error::MemoryLimit { .. }),
        "a failed checkpoint left the database usable: {err}"
    );
    true
}

/// Prepares `w` without any fault armed.
fn setup(w: Workload, r: &Run) -> State {
    let (e, tree, mut base) = r.create();
    let mut s = State {
        engine: None,
        tree,
        base: Model::new(),
        attempted: Vec::new(),
        acked: 0,
        loaded: false,
        side: None,
        rows: None,
        indexed: false,
    };
    let pre = match w {
        Workload::Commits => 0,
        Workload::Checkpoint => 100,
        _ => 5,
    };
    for c in 1..=pre {
        let b = batch(c);
        commit(&e, tree, &b).unwrap();
        apply(&mut base, &b);
    }
    if w == Workload::Checkpoint {
        // Enough WAL to fill the first segment, with about 25 dirty pages:
        // a leaf change is a record of about 460 bytes (TS-09 Records), so
        // 18 commits each rewrite every batch key 80 times with its value.
        let again: Vec<(Vec<u8>, Option<Vec<u8>>)> = (0..80)
            .flat_map(|_| (0..KEYS).step_by(STRIDE))
            .map(|i| (key(i), base.get(&key(i)).cloned()))
            .collect();
        for _ in 0..18 {
            commit(&e, tree, &again).unwrap();
        }
    }
    // A segment created ahead of use is created now, not during the run.
    e.wal().precreate();
    s.base = base;
    match w {
        Workload::Commits | Workload::Checkpoint | Workload::Backup | Workload::BulkLoad => {
            s.engine = Some(e);
        }
        Workload::FastLoad => {
            fast_setup(&e);
            s.engine = Some(e);
        }
        Workload::FastLoadExtent => {
            fast_setup(&e);
            s.engine = Some(near_extent(r, e));
        }
        Workload::IndexExtent => {
            crate::tx::tests::pause_gc(&e);
            e.token(crate::catalog::TokenKind::Label, "L").unwrap();
            e.token(crate::catalog::TokenKind::EdgeType, "T").unwrap();
            e.token(crate::catalog::TokenKind::PropertyKey, "P")
                .unwrap();
            s.rows = Some(create_rows(&e));
            s.engine = Some(near_extent(r, e));
        }
        Workload::Transactions => {
            // The workload runs the collector's passes itself, so that its
            // calls are the same in every run; each internal batch of a
            // pass gets its own WAL group, which the WAL writer's timing
            // would otherwise decide (rmp #80).
            crate::tx::tests::pause_gc(&e);
            e.core().mvcc.gc_trace().settle = true;
            let side = e.create_trees(1).unwrap()[0];
            e.token(crate::catalog::TokenKind::Label, "L").unwrap();
            e.token(crate::catalog::TokenKind::EdgeType, "T").unwrap();
            e.token(crate::catalog::TokenKind::PropertyKey, "P")
                .unwrap();
            s.rows = Some(create_rows(&e));
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let mut m = Model::new();
            for i in 0..200u32 {
                let v = vec![i as u8; if i % 50 == 0 { 3_000 } else { 100 }];
                tx.put(side, &key(i), &v).unwrap();
                m.insert(key(i), v);
            }
            tx.commit().unwrap();
            e.wal().precreate();
            s.side = Some((side, m));
            s.engine = Some(e);
        }
        Workload::RecoveryCheckpoint => drop(e),
        Workload::Restore => {
            // Batches commit while the backup is paused after its
            // checkpoint, so that the backup's WAL holds groups after
            // `start` that a restore replays, and that a stale copy of it
            // would offer to a later database.
            use crate::sync::Mutex;
            use crate::sync::mpsc::channel;
            let (tx, rx) = channel::<()>();
            let (go_tx, go) = channel::<()>();
            let (tx, go) = (Mutex::new(tx), Mutex::new(go));
            *e.wal().points.backup_started.lock().unwrap() = Some(Box::new(move || {
                tx.lock().unwrap().send(()).unwrap();
                let _ = go.lock().unwrap().recv();
            }));
            std::thread::scope(|sc| {
                let b = sc.spawn(|| e.backup(r.target.path()).unwrap());
                rx.recv().unwrap();
                for c in pre + 1..=pre + 3 {
                    let b = batch(c);
                    commit(&e, tree, &b).unwrap();
                    apply(&mut s.base, &b);
                }
                // An overflow value takes new pages, so the log also holds
                // page 0, with the UUID of this database (rmp #528).
                let long = [(b"overflow".to_vec(), Some(vec![9; 3_000]))];
                commit(&e, tree, &long).unwrap();
                apply(&mut s.base, &long);
                go_tx.send(()).unwrap();
                let st = b.join().unwrap();
                assert!(
                    st.manifest.stop > st.manifest.start,
                    "precondition: commits in the backup's WAL"
                );
                assert!(
                    crate::ops::restore::tests::wal_names(r.target.path(), &st.manifest.uuid),
                    "precondition: page 0 in the backup's WAL"
                );
            });
            *e.wal().points.backup_started.lock().unwrap() = None;
            e.close().unwrap();
        }
        Workload::Migration => {
            e.close().unwrap();
            downgrade_to_format_0(r.db.path());
        }
    }
    s
}

/// Closes `e`, the database of `r`, cuts the reserved pages its data file
/// does not use but a few, and opens it again with its collector paused:
/// the next bulk build has to extend the file.
fn near_extent(r: &Run, e: Engine) -> Engine {
    use crate::storage::btree::bulk::MIN_RUN;
    use crate::storage::page::PAGE_BYTES;
    e.close().unwrap();
    let data = FsStorage.open(&r.db.path().join(data_name(1))).unwrap();
    let mut page = vec![0u8; PAGE_BYTES as usize];
    data.read_at(&mut page, 0).unwrap();
    let used = crate::storage::datafile::Header::decode(&page)
        .unwrap()
        .page_count;
    data.set_len((used + MIN_RUN / 2) * PAGE_BYTES).unwrap();
    drop(data);
    let e = r.open(r.db.path()).unwrap();
    crate::tx::tests::pause_gc(&e);
    let left = e.core().data.unused_pages();
    assert!(left < MIN_RUN, "precondition: {left} reserved pages left");
    e
}

/// Runs the write path of `w` with `arm` set. Checks the failure oracle as
/// it goes: a reservation ENOSPC leaves the database usable and readable;
/// any other failure leaves it unusable. ENOSPC from a write that is not a
/// reservation (a WAL group write) is "any other failure" (TS-12).
fn run(w: Workload, r: &Run, s: &mut State, arm: Arm) {
    let armed = !matches!(arm, Arm::Nothing);
    let reservation = matches!(
        arm,
        Arm::Fail(Kind::Reserve | Kind::Create, _, Fault::NoSpace)
    );
    match w {
        Workload::Commits => {
            let e = s.engine.as_ref().unwrap();
            for c in 1..=60 {
                if c == 10
                    && let Err(err) = e.checkpoint()
                    && !checkpoint_failed(e, &err)
                {
                    return;
                }
                let b = batch(c);
                s.attempted.push(c);
                match commit(e, s.tree, &b) {
                    Ok(()) => s.acked = s.attempted.len(),
                    Err(err)
                        if (err.is_no_space() && (reservation || e.check().is_ok()))
                            || matches!(err, Error::MemoryLimit { .. }) =>
                    {
                        // Undone, and the database stays usable (FR-REC-007)
                        // and equal to the commits that returned.
                        s.attempted.pop();
                        e.check().unwrap();
                        let mut m = s.base.clone();
                        for &c in &s.attempted {
                            apply(&mut m, &batch(c));
                        }
                        assert!(
                            entries(e, s.tree) == m,
                            "the failed batch {c} ({err}) left a trace"
                        );
                    }
                    Err(err) => {
                        assert!(armed, "unexpected failure: {err}");
                        assert!(e.check().is_err(), "{err} left the database usable");
                        assert!(
                            commit(e, s.tree, &batch(99)).is_err(),
                            "a later commit succeeded"
                        );
                        return;
                    }
                }
            }
        }
        Workload::Transactions => run_transactions(s, arm),
        Workload::Checkpoint => {
            let e = s.engine.as_ref().unwrap();
            if e.checkpoint().is_err() {
                assert!(
                    e.check().is_err(),
                    "a failed checkpoint left the database usable"
                );
            }
        }
        Workload::RecoveryCheckpoint => {
            s.engine = r.open(r.db.path()).ok();
        }
        Workload::Backup => {
            let e = s.engine.as_ref().unwrap();
            if let Err(err) = e.backup(r.target.path()) {
                assert!(armed, "unexpected failure: {err}");
                if matches!(arm, Arm::Fail(Kind::ReadAt, ..)) {
                    // A failed read of the database (TS-12).
                    assert!(e.check().is_err(), "a failed read left the database usable");
                }
            }
        }
        Workload::BulkLoad => {
            let e = s.engine.as_ref().unwrap();
            let load = || -> Result<(), Error> {
                let mut sorter = e.sorter(MIN_MEMORY)?;
                for (k, v) in bulk_records() {
                    sorter.push(&k, &v)?;
                }
                let mut sorted = sorter.finish()?;
                assert!(sorted.files() > 0, "precondition: the sort spills runs");
                let t = e.bulk_build(&mut sorted)?;
                assert_eq!(t.id(), BULK_TREE);
                Ok(())
            };
            match load() {
                Ok(()) => s.loaded = true,
                Err(err) => assert!(armed, "unexpected failure: {err}"),
            }
        }
        Workload::IndexExtent => {
            let e = s.engine.as_ref().unwrap();
            let before = e.core().data.reserved_pages();
            match tx_indexes(e) {
                Ok(()) => {
                    s.indexed = true;
                    assert!(
                        e.core().data.reserved_pages() > before,
                        "precondition: a build extends the data file"
                    );
                }
                Err(err) => {
                    assert!(armed, "unexpected failure: {err}");
                    let usable = err.is_no_space() || matches!(err, Error::MemoryLimit { .. });
                    assert!(
                        usable || e.check().is_err(),
                        "{err} left the database usable"
                    );
                }
            }
        }
        Workload::FastLoad | Workload::FastLoadExtent => {
            let e = s.engine.as_ref().unwrap();
            match run_fast_load(e, r.target.path()) {
                Ok(()) => s.loaded = true,
                Err(err) => assert!(armed, "unexpected failure: {err}"),
            }
        }
        Workload::Restore => {
            s.engine = restore(r.target.path(), r.restored.path(), r.storage(), CAP, sink()).ok();
        }
        Workload::Migration => {
            if let Err(err) = migrate_with(r.db.path(), &*r.fault, &TEST_FORMATS) {
                assert!(armed, "unexpected failure: {err}");
            }
        }
    }
}

/// The state of `dir` equals the model after a prefix of the attempted
/// batches that includes every acknowledged one, and passes the integrity
/// check.
fn assert_prefix(e: &Engine, s: &State, what: &str) {
    let got = entries(e, s.tree);
    let mut m = s.base.clone();
    let mut ok = got == m && s.acked == 0;
    for (i, &c) in s.attempted.iter().enumerate() {
        apply(&mut m, &batch(c));
        if got == m && i + 1 >= s.acked {
            ok = true;
        }
    }
    assert!(
        ok,
        "{what}: the state is not a prefix with every returned commit"
    );
    assert_intact(e, what);
}

/// The database UUID in the `MANIFEST` of the backup of `r`.
fn source(r: &Run) -> [u8; 16] {
    let b = std::fs::read(r.target.path().join(MANIFEST)).unwrap();
    crate::ops::backup::Manifest::decode(&b).unwrap().uuid
}

/// The oracle after the crash or failure (module documentation).
fn verify(w: Workload, r: &Run, s: &State, arm: Arm, what: &str) {
    let has = |dir: &Path, name: &str| FsStorage.list(dir).unwrap().iter().any(|n| n == name);
    match w {
        Workload::Transactions => {
            let e = super::open_held(r.db.path(), || r.open(r.db.path()))
                .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
            super::assert_no_stamp_above(&e, what);
            assert_tx_prefix(&e, s, what);
            // Each index is ONLINE, so the integrity check compares it with
            // the data; an index creation that returned is kept.
            let indexes = super::finish_builds(&e, what);
            assert!(
                !s.indexed || indexes.len() == 2,
                "{what}: a returned index creation is lost"
            );
            assert_intact(&e, what);
            // The open recovered: the collector's first pass finds the
            // delete stamps and the dropped tree in the garbage tree and
            // removes them; the result passes the integrity check.
            let (side, _) = s.side.as_ref().unwrap();
            crate::test_support::wait_until(&format!("{what}: the dropped tree is freed"), || {
                e.store()
                    .tree_status(side.id())
                    .unwrap()
                    .is_none_or(|(_, d)| d == 0)
            });
            super::assert_stamps_collected(&e, what);
            assert_intact(&e, what);
        }
        Workload::Commits
        | Workload::Checkpoint
        | Workload::RecoveryCheckpoint
        | Workload::Backup => {
            let e = r
                .open(r.db.path())
                .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
            assert_prefix(&e, s, what);
            drop(e);
            if w == Workload::Backup {
                let back = restore(r.target.path(), r.restored.path(), r.storage(), CAP, sink());
                if has(r.target.path(), MANIFEST) {
                    let e = back.unwrap_or_else(|e| panic!("{what}: restore: {e}"));
                    assert!(entries(&e, s.tree) == s.base, "{what}: restored state");
                    assert_intact(&e, what);
                } else {
                    assert!(
                        matches!(back, Err(Error::IncompleteBackup(_))),
                        "{what}: an incomplete backup was restored: {:?}",
                        back.err()
                    );
                }
            }
        }
        Workload::BulkLoad => {
            let e = r
                .open(r.db.path())
                .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
            assert_prefix(&e, s, what);
            // Through the fault storage, which hides the files it keeps to
            // undo an unsynced removal; `tmp/` is never synced (TS-05).
            let names = r.fault.list(&r.db.path().join(TMP)).unwrap();
            assert!(
                !names.iter().any(|n| is_sort_temp(n)),
                "{what}: open left sort files: {names:?}"
            );
            match e.store().tree(BULK_TREE).unwrap() {
                Some(t) => {
                    let want: Model = bulk_records().into_iter().collect();
                    assert!(
                        entries(&e, t) == want,
                        "{what}: the bulk-built tree differs"
                    );
                }
                None => assert!(!s.loaded, "{what}: a returned bulk load is lost"),
            }
            // The open released the pages of a build that did not finish:
            // no build record is left, and they are free again (integrity
            // check in `assert_prefix`); a new load works.
            assert!(
                e.store().build_records().unwrap().is_empty(),
                "{what}: a build record survives the open"
            );
            let mut sorter = e.sorter(MIN_MEMORY).unwrap();
            sorter.push(b"x", b"1").unwrap();
            drop(sorter.finish().unwrap());
        }
        Workload::IndexExtent => {
            let e = super::open_held(r.db.path(), || r.open(r.db.path()))
                .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
            let indexes = super::finish_builds(&e, what);
            assert!(
                !s.indexed || indexes.len() == 2,
                "{what}: a returned index creation is lost"
            );
            assert!(entries(&e, s.tree) == s.base, "{what}: the workload's tree");
            assert_intact(&e, what);
        }
        Workload::FastLoad | Workload::FastLoadExtent => {
            let e = super::open_held(r.db.path(), || r.open(r.db.path()))
                .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
            let loaded = fast_matches_model(&e, what);
            assert!(!s.loaded || loaded, "{what}: a returned fast load is lost");
            let names = r.fault.list(&r.db.path().join(TMP)).unwrap();
            assert!(
                !names.iter().any(|n| is_sort_temp(n)),
                "{what}: open left sort files: {names:?}"
            );
            assert!(
                e.store().build_records().unwrap().is_empty(),
                "{what}: a build record survives the open"
            );
            super::finish_builds(&e, what);
            assert_intact(&e, what);
        }
        Workload::Restore => {
            if has(r.restored.path(), CONTROL) {
                let e = r
                    .open(r.restored.path())
                    .unwrap_or_else(|e| panic!("{what}: open restored: {e}"));
                assert!(entries(&e, s.tree) == s.base, "{what}: restored state");
                assert_intact(&e, what);
                // Every file names one database, which is not the source: the
                // next open reads what this one wrote.
                let id = e.wal().database_uuid();
                assert_ne!(id, source(r), "{what}: the UUID of the source");
                drop(e);
                let e = r
                    .open(r.restored.path())
                    .unwrap_or_else(|e| panic!("{what}: open restored again: {e}"));
                assert_eq!(e.wal().database_uuid(), id, "{what}: another UUID");
                assert!(entries(&e, s.tree) == s.base, "{what}: restored state");
            } else {
                assert!(matches!(r.open(r.restored.path()), Err(Error::NoDatabase)));
                // A location without `CONTROL` holds no database (TS-05):
                // on alternate runs a create there, on the others the next
                // restore, overwrites what this restore left.
                let n = match arm {
                    Arm::CrashAfter(n, _) | Arm::Fail(_, n, _) | Arm::FailCopy(n) => n,
                    Arm::Nothing => 0,
                };
                if n % 2 == 1 {
                    let e = Engine::create_tuned(
                        r.restored.path(),
                        r.storage(),
                        CAP,
                        crate::test_support::OWNER,
                        sink(),
                        tuning(),
                    )
                    .unwrap_or_else(|e| panic!("{what}: create: {e}"));
                    assert_eq!(e.recovered().groups, 0, "{what}: create replayed WAL");
                    assert!(
                        e.store().tree(s.tree.id()).unwrap().is_none(),
                        "{what}: the created database holds a tree"
                    );
                    assert_intact(&e, what);
                } else {
                    let e = restore(r.target.path(), r.restored.path(), r.storage(), CAP, sink())
                        .unwrap_or_else(|e| panic!("{what}: second restore: {e}"));
                    assert!(entries(&e, s.tree) == s.base, "{what}: restored state");
                    assert_ne!(e.wal().database_uuid(), source(r), "{what}");
                }
            }
        }
        Workload::Migration => {
            let e = match r.open(r.db.path()) {
                Ok(e) => e,
                Err(Error::MigrationRequired { found: 0, .. }) => {
                    migrate_with(r.db.path(), &*r.fault, &TEST_FORMATS)
                        .unwrap_or_else(|e| panic!("{what}: second migration: {e}"));
                    r.open(r.db.path()).unwrap()
                }
                Err(e) => panic!("{what}: open after migration: {e}"),
            };
            assert!(entries(&e, s.tree) == s.base, "{what}: migrated state");
            assert_intact(&e, what);
        }
    }
}

/// One run of `w` in a new directory under `base`, with `arm`. Returns the
/// crash points the run's workload passed.
fn once(w: Workload, base: &Path, arm: Arm) -> u64 {
    let r = Run::new(base);
    let mut s = setup(w, &r);
    let p0 = r.fault.points();
    match arm {
        Arm::Nothing => {}
        Arm::CrashAfter(k, _) => r.fault.crash_after(k),
        Arm::Fail(kind, n, f) => r.fault.fail_nth(kind, r.fault.count(kind) + n, f),
        Arm::FailCopy(n) => {
            let pool = s.engine.as_ref().expect("an open engine").pool();
            pool.fail_copy
                .store(pool.copy_calls.load(Ordering::SeqCst) + n, Ordering::SeqCst);
        }
    }
    run(w, &r, &mut s, arm);
    let points = r.fault.points() - p0;
    drop(s.engine.take());
    let mode = match arm {
        Arm::CrashAfter(_, m) => m,
        _ => Crash::DropAll,
    };
    r.fault.crash(mode).unwrap();
    // The calls of a run vary with its background work, so a run may end
    // before the call that was to fail: the oracle must not meet the failure.
    r.fault.clear_faults();
    verify(w, &r, &s, arm, &format!("{w:?} {arm:?}"));
    points
}

/// What a dry run of `w` does: its crash-point calls, its calls of each
/// kind, and its page-copy reservations.
struct Dry {
    points: u64,
    counts: BTreeMap<Kind, u64>,
    copies: u64,
}

fn dry_counts(w: Workload, base: &Path) -> Dry {
    let r = Run::new(base);
    let mut s = setup(w, &r);
    let p0 = r.fault.points();
    let before: Vec<u64> = Kind::ALL.iter().map(|&k| r.fault.count(k)).collect();
    let copies = |s: &State| {
        s.engine
            .as_ref()
            .map_or(0, |e| e.pool().copy_calls.load(Ordering::SeqCst))
    };
    let c0 = copies(&s);
    run(w, &r, &mut s, Arm::Nothing);
    let counts = Kind::ALL
        .iter()
        .zip(before)
        .map(|(&k, b)| (k, r.fault.count(k) - b))
        .collect();
    Dry {
        points: r.fault.points() - p0,
        counts,
        copies: copies(&s) - c0,
    }
}

/// The values of `1..=n` a run visits: all of them in a full run, else at
/// most three, spread over the range.
fn sample(n: u64, full: bool) -> Vec<u64> {
    if full || n <= 3 {
        (1..=n).collect()
    } else {
        vec![1, n.div_ceil(2), n]
    }
}

/// The threads of one directory's sweep. Alone, the restore sweep on ext4
/// (one fixed seed, 16 cores, 2026-10-11) took 99.3 s on 1 thread, 56.6 s on
/// 2, 33.6 s on 4, 30.4 s on 8 and 37.4 s on 16, with 100, 113, 133, 241
/// and 565 CPU seconds, most of them in the kernel. In a full run on ext4
/// and XFS, where the kill suite and two other sweeps run beside it, 2
/// threads took 145.4 s and 4 threads 163.8 s
/// (docs/evidence/lab-sprint-3/test-speed.md).
const SWEEP_THREADS: usize = 2;

/// Runs [`once`] for every arm of `arms` in `base`, on at most
/// [`SWEEP_THREADS`] threads, and returns how many runs ended. Each run
/// has its own directories and fault storage
/// ([`Run::new`]) and shares nothing with the others, so the order and the
/// overlap of the runs change nothing a run sees; every arm runs exactly
/// once. The first panic stops the remaining runs and is raised again,
/// with its message, once every thread has stopped.
///
/// SQLite's test runner splits its suite into independent jobs run on as
/// many processes as there are cores (R-LIBSQL
/// `libsql-sqlite3/test/testrunner.tcl:165-200`).
fn run_all(w: Workload, base: &Path, arms: &[Arm]) -> usize {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(SWEEP_THREADS)
        .min(arms.len());
    let next = AtomicUsize::new(0);
    let ended = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let panics: Vec<Box<dyn std::any::Any + Send>> = std::thread::scope(|sc| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                sc.spawn(|| {
                    // Relaxed: the counters only hand out indexes and count
                    // ends; the scope's join orders every effect of a run
                    // before the counts are read.
                    while !stop.load(Ordering::Relaxed) {
                        let &arm = arms.get(next.fetch_add(1, Ordering::Relaxed))?;
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            once(w, base, arm)
                        }));
                        match r {
                            Ok(_) => {
                                ended.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(p) => {
                                stop.store(true, Ordering::Relaxed);
                                return Some(p);
                            }
                        }
                    }
                    None
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|h| h.join().expect("a sweep worker panicked outside a run"))
            .collect()
    });
    if let Some(p) = panics.into_iter().next() {
        std::panic::resume_unwind(p);
    }
    ended.into_inner()
}

/// The crash-point and failure sweeps of `w` in every suite directory;
/// with `copies`, also the page-copy failure sweep. The directories run in
/// parallel ([`super::each_dir`]), and so do the runs of one directory
/// ([`run_all`]); the counts printed are those of the runs that ended,
/// checked against the runs planned. The crash seeds of a directory come
/// from the stream `crash-<fs>` of the test's run seed `run` (TS-30 Seed
/// chain).
fn sweep(run: u64, w: Workload, failures: &[(Kind, Fault)], copies: bool) {
    let (dirs, full) = suite_dirs();
    super::each_dir(&dirs, |fs, base| {
        let sd = stream_seed(run, &format!("crash-{fs}"));
        sweep_dir(w, failures, copies, fs, base, full, sd);
    });
}

/// The sweeps of [`sweep`] in one suite directory.
fn sweep_dir(
    w: Workload,
    failures: &[(Kind, Fault)],
    copies: bool,
    fs: &str,
    base: &Path,
    full: bool,
    sd: u64,
) {
    let started = Instant::now();
    let Dry {
        points,
        counts,
        copies: copy_calls,
    } = dry_counts(w, base);
    assert!(points > 0, "{w:?}: the workload made no crash-point call");
    let ks = sample(points, full);
    let modes = [
        ("drop-all", Crash::DropAll),
        ("keep-random", Crash::KeepRandom { seed: sd }),
        ("tear-512", Crash::Tear { seed: sd ^ 0x5eed }),
    ];
    let mut arms = Vec::new();
    let mut lines = Vec::new();
    for (name, mode) in modes {
        arms.extend(ks.iter().map(|&k| Arm::CrashAfter(k, mode)));
        lines.push(format!("{name} {}", ks.len()));
    }
    let crash_runs = arms.len();
    for &(kind, fault) in failures {
        arms.extend(
            sample(counts[&kind], full)
                .into_iter()
                .map(|i| Arm::Fail(kind, i, fault)),
        );
    }
    let failed = arms.len() - crash_runs;
    if copies {
        assert!(copy_calls > 0, "{w:?}: the workload made no page copy");
        arms.extend(sample(copy_calls, full).into_iter().map(Arm::FailCopy));
    }
    let copy_runs = arms.len() - crash_runs - failed;
    let ended = run_all(w, base, &arms);
    assert_eq!(
        ended,
        crash_runs + failed + copy_runs,
        "{w:?}: runs that ended against runs planned"
    );
    println!(
        "SUITE fault fs={fs} workload={w:?} crash_points={points} runs: {} failure_runs={failed} \
         copy_failure_runs={copy_runs} seconds={:.1}{}",
        lines.join(", "),
        started.elapsed().as_secs_f64(),
        if full { "" } else { " (sample)" }
    );
}

/// Transaction batches of [`Workload::Transactions`].
const TX_BATCHES: u32 = 12;
/// The batch that drops the side tree.
const TX_DROP: u32 = 4;
/// The batch that also creates graph `g` with [`GRAPH_NODES`] nodes in a
/// chain of edges, and one node in the default graph (rmp #31, #32).
const TX_GRAPH: u32 = 8;
/// The batch that also drops graph `g`.
const TX_GRAPH_DROP: u32 = 11;
/// The nodes of graph `g`.
const GRAPH_NODES: usize = 40;
/// The batch after which the workload creates a range index on the rows'
/// nodes and one on their edges, and waits for both builds (rmp #33).
const TX_INDEX: u32 = 2;
/// The batch that deletes the last row's node with its edge (detach).
const TX_DELETE: u32 = 10;
/// The row nodes of the default graph.
const ROWS: usize = 8;

/// The rows of [`Workload::Transactions`] in the default graph, created by
/// the setup: [`ROWS`] nodes of label `L` with property `P` = 0, each
/// joined to the next by an edge of type `T` with `P` = 0.
struct Rows {
    nodes: Vec<u64>,
    edges: Vec<u64>,
}

/// The tokens of [`Workload::Transactions`]: label `L`, edge type `T`,
/// property key `P`, all created by the setup.
fn tx_tokens(e: &Engine) -> (u64, u64, u64) {
    use crate::catalog::TokenKind;
    let id = |kind, name| e.token_id(kind, name).expect("the setup's token");
    (
        id(TokenKind::Label, "L"),
        id(TokenKind::EdgeType, "T"),
        id(TokenKind::PropertyKey, "P"),
    )
}

/// Whether the `i`-th edge of a workload's graph is directed: every second
/// one, for each kind to pass every fault.
fn is_directed(i: usize) -> bool {
    i.is_multiple_of(2)
}

/// Creates the `i`-th edge, of type `ty`, between the two nodes `ends`.
fn add_edge(
    tx: &mut crate::tx::Transaction,
    g: &crate::storage::graph::Graph,
    i: usize,
    ends: &[u64],
    ty: u64,
    props: &[(u64, crate::types::Value)],
) -> Result<u64, Error> {
    if is_directed(i) {
        tx.create_edge(g, ends[0], ends[1], ty, props)
    } else {
        // Written against the order of the stored ends.
        tx.create_undirected_edge(g, ends[1], ends[0], ty, props)
    }
}

fn create_rows(e: &Engine) -> Rows {
    use crate::types::Value;
    let (l, t, p) = tx_tokens(e);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
    let nodes: Vec<u64> = (0..ROWS)
        .map(|_| tx.create_node(&g, &[l], &[(p, Value::Int(0))]).unwrap())
        .collect();
    let edges = nodes
        .windows(2)
        .enumerate()
        .map(|(i, w)| add_edge(&mut tx, &g, i, w, t, &[(p, Value::Int(0))]).unwrap())
        .collect();
    tx.commit().unwrap();
    Rows { nodes, edges }
}

/// The isolation level of batch `c`: every third batch runs under
/// snapshot isolation, the others serializable.
fn tx_isolation(c: u32) -> Isolation {
    if c.is_multiple_of(3) {
        Isolation::Snapshot
    } else {
        Isolation::Serializable
    }
}

/// The row node and row edge whose property `P` batch `c` sets to `c`;
/// never the ones [`TX_DELETE`] deletes.
fn row_targets(rows: &Rows, c: u32) -> (u64, u64) {
    (
        rows.nodes[c as usize % (ROWS - 1)],
        rows.edges[c as usize % (ROWS - 2)],
    )
}

/// The graph changes of [`tx_batch`] `c` in `tx`, with the label, edge
/// type and property key `tokens`.
fn tx_graph(
    tx: &mut crate::tx::Transaction,
    c: u32,
    tokens: (u64, u64, u64),
    rows: &Rows,
) -> Result<(), Error> {
    use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID};
    use crate::types::Value;
    if c == TX_GRAPH {
        let id = tx.create_graph(DEFAULT_SCHEMA_ID, "g", crate::test_support::OWNER, None)?;
        let g = tx.graph(id)?;
        let mut prev = None;
        for i in 0..GRAPH_NODES {
            let n = tx.create_node(&g, &[tokens.0], &[])?;
            if let Some(p) = prev {
                add_edge(tx, &g, i, &[p, n], tokens.1, &[])?;
            }
            prev = Some(n);
        }
        let d = tx.graph(DEFAULT_GRAPH_ID)?;
        tx.create_node(&d, &[tokens.0], &[])?;
    }
    if c == TX_GRAPH_DROP {
        tx.drop_object(DEFAULT_SCHEMA_ID, "g")?;
    }
    let d = tx.graph(DEFAULT_GRAPH_ID)?;
    let (node, edge) = row_targets(rows, c);
    tx.set_property(&d, node, tokens.2, Value::Int(c.into()))?;
    tx.set_edge(&d, edge, &[(tokens.2, Value::Int(c.into()))])?;
    if c == TX_DELETE {
        assert!(tx.delete_node(&d, rows.nodes[ROWS - 1], true)?);
    }
    Ok(())
}

/// What snapshots see of the graphs: graph `g`'s nodes, edges and adjacency
/// entries, if it exists; the default graph's node count and adjacency
/// entries; and property `P` of its row nodes and row edges, by identifier,
/// with whether the edge is directed.
#[derive(Debug, PartialEq, Eq)]
struct Graphs {
    g: Option<(usize, usize, usize)>,
    default_nodes: usize,
    default_adj: usize,
    nodes: BTreeMap<u64, i64>,
    edges: BTreeMap<u64, (i64, bool)>,
}

/// What the graph changes of the batches `done` leave ([`Graphs`]).
fn graph_model(rows: &Rows, done: &[u32]) -> Graphs {
    let created = done.contains(&TX_GRAPH);
    let dropped = done.contains(&TX_GRAPH_DROP);
    let deleted = done.contains(&TX_DELETE);
    let mut nodes: BTreeMap<u64, i64> = rows.nodes.iter().map(|&n| (n, 0)).collect();
    let mut edges: BTreeMap<u64, (i64, bool)> = (rows.edges.iter().enumerate())
        .map(|(i, &n)| (n, (0, is_directed(i))))
        .collect();
    for &c in done {
        let (n, e) = row_targets(rows, c);
        nodes.insert(n, c.into());
        edges.get_mut(&e).expect("a row edge").0 = c.into();
    }
    if deleted {
        nodes.remove(&rows.nodes[ROWS - 1]);
        edges.remove(&rows.edges[ROWS - 2]);
    }
    Graphs {
        // No edge is a self-loop: each has an entry at each end.
        g: (created && !dropped).then_some((GRAPH_NODES, GRAPH_NODES - 1, 2 * (GRAPH_NODES - 1))),
        default_adj: 2 * edges.len(),
        default_nodes: ROWS + usize::from(created) - usize::from(deleted),
        nodes,
        edges,
    }
}

/// What a snapshot sees of the graph changes ([`graph_model`]).
fn graph_visible(e: &Engine) -> Graphs {
    use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID};
    use crate::storage::graph::{decode_edge, element_of};
    use crate::types::Value;
    let (_, _, p) = tx_tokens(e);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let count = |tx: &mut crate::tx::Transaction, t: Tree| {
        let mut n = 0;
        tx.scan_prefix(t, b"", |_, _| {
            n += 1;
            true
        })
        .unwrap();
        n
    };
    let g = match tx.lookup(DEFAULT_SCHEMA_ID, "g").unwrap() {
        Some(o) => {
            let g = tx.graph(o.id).unwrap();
            Some((
                count(&mut tx, g.nodes),
                count(&mut tx, g.edges),
                count(&mut tx, g.adj),
            ))
        }
        None => None,
    };
    let d = tx.graph(DEFAULT_GRAPH_ID).unwrap();
    let default_adj = count(&mut tx, d.adj);
    let prop = |props: &[(u64, Value)]| {
        props.iter().find(|x| x.0 == p).map(|x| match x.1 {
            Value::Int(v) => v,
            ref v => panic!("property P is {v:?}"),
        })
    };
    let (mut default_nodes, mut nodes, mut edges) = (0, BTreeMap::new(), BTreeMap::new());
    tx.scan_prefix(d.nodes, b"", |k, v| {
        default_nodes += 1;
        let (_, props) = crate::types::record::decode(v).expect("a node record");
        if let Some(x) = prop(&props) {
            nodes.insert(element_of(k).unwrap(), x);
        }
        true
    })
    .unwrap();
    tx.scan_prefix(d.edges, b"", |k, v| {
        let r = decode_edge(v).expect("an edge record");
        if let Some(x) = prop(&r.props) {
            edges.insert(element_of(k).unwrap(), (x, r.directed));
        }
        true
    })
    .unwrap();
    tx.abort();
    Graphs {
        g,
        default_nodes,
        default_adj,
        nodes,
        edges,
    }
}

/// Transaction batch `c` (1-based) on the workload's tree: its marker key
/// `t<c>`, five puts and one delete, which leaves a delete stamp; batch
/// [`TX_DROP`] also drops the side tree.
fn tx_batch(c: u32) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    let mut b: Vec<(Vec<u8>, Option<Vec<u8>>)> = vec![(
        format!("t{c:05}").into_bytes(),
        Some(c.to_le_bytes().to_vec()),
    )];
    b.extend((0..5).map(|j| (key((c * 37 + j * 80) % KEYS), Some(vec![c as u8; 300]))));
    b.push((key((c * 53 + 11) % KEYS), None));
    b
}

/// Commits [`tx_batch`] `c` and its graph changes ([`tx_graph`]) as one
/// transaction at [`tx_isolation`]`(c)`.
fn tx_commit(e: &Engine, tree: Tree, side: Tree, rows: &Rows, c: u32) -> Result<(), Error> {
    let mut tx = e.begin(tx_isolation(c))?;
    tx_graph(&mut tx, c, tx_tokens(e), rows)?;
    for (k, v) in tx_batch(c) {
        match v {
            Some(v) => tx.put(tree, &k, &v)?,
            None => {
                tx.delete(tree, &k)?;
            }
        }
    }
    if c == TX_DROP {
        tx.drop_tree(side)?;
    }
    tx.commit().map(drop)
}

/// Creates a range index on property `P` of the nodes of label `L` and
/// one on the edges of type `T` in the default graph, and waits for each
/// build (TS-18 Online build).
fn tx_indexes(e: &Engine) -> Result<(), Error> {
    use crate::index::{Entity, SchemaKind};
    let (l, t, p) = tx_tokens(e);
    for (entity, token) in [(Entity::Node, l), (Entity::Edge, t)] {
        let id = e.create_index(
            crate::catalog::DEFAULT_GRAPH_ID,
            SchemaKind::Range,
            entity,
            token,
            &[p],
        )?;
        e.wait_index(id)?;
    }
    Ok(())
}

/// What a snapshot sees of `tree`; `None` if it is dropped.
fn visible(e: &Engine, tree: Tree) -> Option<Model> {
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let mut out = Model::new();
    match tx.scan_prefix(tree, b"", |k, v| {
        out.insert(k.to_vec(), v.to_vec());
        true
    }) {
        Ok(()) => Some(out),
        Err(Error::TreeDropped(_)) => None,
        Err(e) => panic!("visible: {e}"),
    }
}

/// The model of the trees after the batches `done`: the workload's tree,
/// and the side tree's entries or `None` once dropped.
fn tx_model(s: &State, done: &[u32]) -> (Model, Option<Model>) {
    let mut m = s.base.clone();
    for &c in done {
        apply(&mut m, &tx_batch(c));
    }
    let side = s.side.as_ref().unwrap();
    let dropped = done.contains(&TX_DROP);
    (m, (!dropped).then(|| side.1.clone()))
}

/// What snapshots see equals the model after a prefix of the attempted
/// batches that includes every acknowledged one.
fn assert_tx_prefix(e: &Engine, s: &State, what: &str) {
    let got = (
        visible(e, s.tree).expect("the workload's tree"),
        visible(e, s.side.as_ref().unwrap().0),
    );
    let graphs = graph_visible(e);
    let rows = s.rows.as_ref().unwrap();
    let ok = (s.acked..=s.attempted.len()).any(|i| {
        got == tx_model(s, &s.attempted[..i]) && graphs == graph_model(rows, &s.attempted[..i])
    });
    assert!(
        ok,
        "{what}: the visible state is not a prefix with every returned commit"
    );
}

/// [`Workload::Transactions`]: [`TX_BATCHES`] transactions, the index
/// builds after [`TX_INDEX`], and a garbage-collection pass made durable
/// after every sixth batch. The oracle of [`run`]: a usable failure (ENOSPC
/// of a reservation, a refused memory reservation) fails only that
/// transaction, build or pass, and leaves what snapshots see equal to the
/// returned commits; any other failure makes the database unusable.
fn run_transactions(s: &mut State, arm: Arm) {
    let armed = !matches!(arm, Arm::Nothing);
    let reservation = matches!(
        arm,
        Arm::Fail(Kind::Reserve | Kind::Create, _, Fault::NoSpace)
    );
    let e = s.engine.as_ref().unwrap();
    let side = s.side.as_ref().unwrap().0;
    let rows = s.rows.as_ref().unwrap();
    let usable = |err: &Error| {
        (err.is_no_space() && (reservation || e.check().is_ok()))
            || matches!(err, Error::MemoryLimit { .. })
    };
    for c in 1..=TX_BATCHES {
        s.attempted.push(c);
        match tx_commit(e, s.tree, side, rows, c) {
            Ok(()) => s.acked = s.attempted.len(),
            Err(err) if usable(&err) => {
                s.attempted.pop();
                e.check().unwrap();
                let want = tx_model(s, &s.attempted);
                let got = (visible(e, s.tree).unwrap(), visible(e, side));
                assert!(
                    got == want && graph_visible(e) == graph_model(rows, &s.attempted),
                    "the failed transaction {c} ({err}) left a trace"
                );
            }
            Err(err) => {
                assert!(armed, "unexpected failure: {err}");
                assert!(e.check().is_err(), "{err} left the database usable");
                return;
            }
        }
        if c == TX_INDEX {
            match tx_indexes(e) {
                Ok(()) => s.indexed = true,
                // The index stays POPULATING, or was not created.
                Err(err) if usable(&err) => e.check().unwrap(),
                Err(err) => {
                    assert!(armed, "unexpected failure: {err}");
                    assert!(e.check().is_err(), "{err} left the database usable");
                    return;
                }
            }
        }
        if c == TX_GRAPH + 1 {
            // A checkpoint whose statistics batch holds graph `g`'s counts
            // (TS-11).
            if let Err(err) = e.checkpoint() {
                assert!(armed, "unexpected failure: {err}");
                if !checkpoint_failed(e, &err) {
                    return;
                }
            }
        }
        if c % 6 == 0 {
            let r = crate::tx::gc::pass(e.core())
                .and_then(|p| p.group.map_or(Ok(()), |g| e.wal().wait_durable(g)));
            match r {
                Ok(()) => {}
                // Undone; the work stays queued.
                Err(err) if usable(&err) => e.check().unwrap(),
                Err(err) => {
                    assert!(armed, "unexpected failure: {err}");
                    assert!(e.check().is_err(), "{err} left the database usable");
                    return;
                }
            }
        }
    }
}

const NOSPACE: [(Kind, Fault); 3] = [
    (Kind::Reserve, Fault::NoSpace),
    (Kind::Create, Fault::NoSpace),
    (Kind::WriteAt, Fault::NoSpace),
];

lpg_test! {
    fn commits(ctx) {
        let mut f: Vec<(Kind, Fault)> = Kind::ALL.iter().map(|&k| (k, Fault::Eio)).collect();
        f.extend(NOSPACE);
        sweep(ctx.run_seed, Workload::Commits, &f, true);
    }
}

lpg_test! {
    /// Audit Round A: the Sprint 2 transaction paths under every crash point
    /// and failure.
    fn transactions(ctx) {
        let mut f: Vec<(Kind, Fault)> = Kind::ALL.iter().map(|&k| (k, Fault::Eio)).collect();
        f.extend(NOSPACE);
        sweep(ctx.run_seed, Workload::Transactions, &f, true);
    }
}

lpg_test! {
    fn bulk_load(ctx) {
        let mut f = NOSPACE.to_vec();
        f.extend([(Kind::SyncData, Fault::Eio), (Kind::WriteAt, Fault::Eio)]);
        sweep(ctx.run_seed, Workload::BulkLoad, &f, false);
    }
}

/// The nodes of [`Workload::FastLoad`].
const FAST_NODES: usize = 300;
/// The edges of [`Workload::FastLoad`].
const FAST_EDGES: usize = 400;

/// The default graph's constraint and index of [`Workload::FastLoad`]:
/// uniqueness of `uid` on label `L` and a range index on `L.p`.
fn fast_setup(e: &Engine) {
    use crate::catalog::{DEFAULT_GRAPH_ID, TokenKind};
    // The collector's passes commit at times of their own; paused, the
    // workload's calls are the same in every run.
    crate::tx::tests::pause_gc(e);
    use crate::index::{Entity, SchemaKind};
    let l = e.token(TokenKind::Label, "L").unwrap();
    let uid = e.token(TokenKind::PropertyKey, "uid").unwrap();
    let p = e.token(TokenKind::PropertyKey, "p").unwrap();
    e.create_constraint(
        DEFAULT_GRAPH_ID,
        SchemaKind::Unique,
        Entity::Node,
        l,
        &[uid],
    )
    .unwrap();
    let ix = e
        .create_index(DEFAULT_GRAPH_ID, SchemaKind::Range, Entity::Node, l, &[p])
        .unwrap();
    e.wait_index(ix).unwrap();
}

/// The records of [`Workload::FastLoad`], in memory: nodes `uid` 0 to
/// [`FAST_NODES`] with label `L` and a property `p`, every tenth with a
/// value long enough for an overflow chain; edges between them, every second
/// one undirected.
struct FastSource;

impl crate::ops::bulk::model::Source for FastSource {
    fn nodes(
        &mut self,
        f: &mut crate::ops::bulk::model::Sink<'_, crate::ops::bulk::model::NodeIn>,
    ) -> Result<(), crate::Error> {
        use crate::ops::bulk::model::{NodeIn, Pos};
        use crate::types::Value;
        let file: Arc<str> = Arc::from("fast");
        for i in 0..FAST_NODES {
            let s = if i.is_multiple_of(10) {
                "x".repeat(3_000)
            } else {
                format!("v{i}")
            };
            f(Ok(&NodeIn {
                file: file.clone(),
                pos: Pos::Ordinal(1, i as u64 + 1),
                id: Some(format!("n{i}")),
                space: String::new(),
                labels: vec!["L".into()],
                props: vec![
                    ("uid".into(), Value::Int(i as i64)),
                    ("p".into(), Value::Int((i % 17) as i64)),
                    ("s".into(), Value::string(&s)),
                ],
            }))?;
        }
        Ok(())
    }

    fn edges(
        &mut self,
        f: &mut crate::ops::bulk::model::Sink<'_, crate::ops::bulk::model::EdgeIn>,
    ) -> Result<(), crate::Error> {
        use crate::ops::bulk::model::{EdgeIn, Pos};
        let file: Arc<str> = Arc::from("fast");
        for i in 0..FAST_EDGES {
            f(Ok(&EdgeIn {
                file: file.clone(),
                pos: Pos::Ordinal(1, i as u64 + 1),
                id: None,
                start: (String::new(), format!("n{}", (i * 7) % FAST_NODES)),
                end: (String::new(), format!("n{}", (i * 13 + 1) % FAST_NODES)),
                ty: "T".into(),
                directed: is_directed(i),
                props: Vec::new(),
            }))?;
        }
        Ok(())
    }
}

/// [`Workload::FastLoad`]: the load, its report in `report_dir`.
fn run_fast_load(e: &Engine, report_dir: &Path) -> Result<(), crate::Error> {
    use crate::ops::bulk::OnInvalid;
    use crate::ops::bulk::model::Report;
    let storage = e.core().storage.clone();
    let mut report = Report::create(&*storage, report_dir, "report", OnInvalid::Abort)?;
    let r = crate::ops::bulk::fast::load(
        e,
        crate::catalog::DEFAULT_GRAPH_ID,
        &mut FastSource,
        &mut report,
        1,
    );
    report.commit()?;
    let (n, m) = r?;
    assert_eq!((n, m), (FAST_NODES as u64, FAST_EDGES as u64));
    Ok(())
}

/// The FastLoad oracle (rmp #58 FINDING 453): the default graph equals
/// the shadow model of [`FastSource`] or is empty, in every structure: the
/// nodes with their labels and properties, the edges with their endpoints,
/// type and direction, each node's adjacency entries of the three kinds, and every
/// index's entries; never a mix. As Turso's simulator compares the
/// recovered database with its shadow model (R-TURSO @ `be5bab8`
/// `testing/simulator/model/property.rs:187-196`, studied only). Returns
/// whether the graph is loaded.
fn fast_matches_model(e: &Engine, what: &str) -> bool {
    use crate::storage::graph::{IN, OUT, UND};
    use crate::types::Value;
    type NodeModel = (u64, Vec<String>, Vec<(String, Value)>);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let g = tx.graph(crate::catalog::DEFAULT_GRAPH_ID).unwrap();
    let mut nodes: BTreeMap<i64, NodeModel> = BTreeMap::new();
    crate::ops::bulk::export::each_node(e, &mut tx, &g, &mut |n| {
        let Some((_, Value::Int(u))) = n.props.iter().find(|(k, _)| k == "uid").cloned() else {
            panic!("{what}: a node without uid");
        };
        let mut props = n.props;
        props.sort_by(|a, b| a.0.cmp(&b.0));
        nodes.insert(u, (n.id, n.labels, props));
        Ok(())
    })
    .unwrap();
    let uid_of: BTreeMap<u64, i64> = nodes.iter().map(|(u, (id, _, _))| (*id, *u)).collect();
    // The ends of an undirected edge have no order.
    let ends = |a: i64, b: i64, directed: bool| {
        let (a, b) = if directed {
            (a, b)
        } else {
            (a.min(b), a.max(b))
        };
        (a, b, "T".to_owned(), directed)
    };
    let mut edges: Vec<(i64, i64, String, bool)> = Vec::new();
    crate::ops::bulk::export::each_edge(e, &mut tx, &g, &mut |ed| {
        let (a, b, _, directed) = ends(uid_of[&ed.src], uid_of[&ed.dst], ed.directed);
        edges.push((a, b, ed.ty, directed));
        Ok(())
    })
    .unwrap();
    let mut adj = 0usize;
    tx.scan_prefix(g.adj, b"", |_, _| {
        adj += 1;
        true
    })
    .unwrap();
    let indexes: Vec<u64> = e
        .core()
        .catalog
        .schema()
        .values()
        .filter(|d| {
            d.graph == crate::catalog::DEFAULT_GRAPH_ID
                && d.kind.is_index()
                && !crate::catalog::DEFAULT_LOOKUP_IDS.contains(&d.id)
        })
        .map(|d| d.id)
        .collect();
    assert_eq!(indexes.len(), 2, "{what}: the owned and the range index");
    let mut index_entries = Vec::new();
    for &ix in &indexes {
        let mut v = tx.index_scan(&g, ix, b"", None).unwrap();
        v.sort_unstable();
        index_entries.push(v);
    }
    if nodes.is_empty() {
        assert!(
            edges.is_empty() && adj == 0 && index_entries.iter().all(Vec::is_empty),
            "{what}: no node, but {} edges, {adj} adjacency entries, index entries {:?}",
            edges.len(),
            index_entries.iter().map(Vec::len).collect::<Vec<_>>()
        );
        tx.abort();
        return false;
    }
    assert_eq!(nodes.len(), FAST_NODES, "{what}: a partial fast load");
    for (u, (_, labels, props)) in &nodes {
        let i = *u as usize;
        let s = if i.is_multiple_of(10) {
            "x".repeat(3_000)
        } else {
            format!("v{i}")
        };
        let mut want = vec![
            ("p".to_owned(), Value::Int((i % 17) as i64)),
            ("s".to_owned(), Value::string(&s)),
            ("uid".to_owned(), Value::Int(*u)),
        ];
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            (labels.as_slice(), props),
            (&["L".to_owned()][..], &want),
            "{what}: node {u}"
        );
    }
    let mut want_edges: Vec<(i64, i64, String, bool)> = (0..FAST_EDGES)
        .map(|i| {
            let (a, b) = ((i * 7) % FAST_NODES, (i * 13 + 1) % FAST_NODES);
            ends(a as i64, b as i64, is_directed(i))
        })
        .collect();
    want_edges.sort();
    edges.sort();
    assert_eq!(edges, want_edges, "{what}: the edges");
    // An undirected self-loop has one entry, a directed one two.
    let loops = want_edges.iter().filter(|x| !x.3 && x.0 == x.1).count();
    assert_eq!(adj, 2 * FAST_EDGES - loops, "{what}: the adjacency entries");
    for (u, (id, _, _)) in &nodes {
        let out = tx.expand(&g, *id, OUT, None).unwrap().len();
        let inc = tx.expand(&g, *id, IN, None).unwrap().len();
        let und = tx.expand(&g, *id, UND, None).unwrap().len();
        let wo = want_edges.iter().filter(|x| x.3 && x.0 == *u).count();
        let wi = want_edges.iter().filter(|x| x.3 && x.1 == *u).count();
        let wu = (want_edges.iter())
            .filter(|x| !x.3 && (x.0 == *u || x.1 == *u))
            .count();
        assert_eq!(
            (out, inc, und),
            (wo, wi, wu),
            "{what}: adjacency of node {u}"
        );
    }
    let mut all: Vec<u64> = nodes.values().map(|(id, _, _)| *id).collect();
    all.sort_unstable();
    for v in &index_entries {
        assert_eq!(v, &all, "{what}: an index's entries");
    }
    tx.abort();
    true
}

lpg_test! {
    /// rmp #379: a fast load and two index builds that extend the data file,
    /// under every crash point, every ENOSPC point and a failed sync. A
    /// power loss after the page count of a build's run was durable, but not
    /// the extension, left a database that did not open ("header page count
    /// 8284 outside the file's 8192 pages").
    fn fast_load_across_an_extent(ctx) {
        let mut f = NOSPACE.to_vec();
        f.push((Kind::SyncData, Fault::Eio));
        sweep(ctx.run_seed, Workload::FastLoadExtent, &f, false);
    }
}

lpg_test! {
    /// As [`fast_load_across_an_extent`], for online index builds.
    fn index_builds_across_an_extent(ctx) {
        let mut f = NOSPACE.to_vec();
        f.push((Kind::SyncData, Fault::Eio));
        sweep(ctx.run_seed, Workload::IndexExtent, &f, false);
    }
}

/// rmp #379: a power loss after each of the first syncs that follow the
/// extension of the data file, in an index build and in a fast load. The
/// syncs are found in the log of a dry run, so the case holds whichever
/// calls the workload makes before.
#[test]
fn a_power_loss_after_an_extension_leaves_a_database_that_opens() {
    let (dirs, _) = suite_dirs();
    super::each_dir(&dirs, |_, base| {
        for w in [Workload::IndexExtent, Workload::FastLoadExtent] {
            // The crash points at each sync after the extension.
            let r = Run::new(base);
            let mut s = setup(w, &r);
            let before = r.fault.calls().len();
            run(w, &r, &mut s, Arm::Nothing);
            let mut point = 0;
            let mut extended = false;
            let mut syncs = Vec::new();
            for c in &r.fault.calls()[before..] {
                let sync = matches!(c, Call::SyncData(_));
                match c {
                    Call::Reserve { path, .. } => {
                        extended |= path.ends_with(data_name(1));
                        point += 1;
                    }
                    Call::WriteAt { .. }
                    | Call::SyncData(_)
                    | Call::SyncDir(_)
                    | Call::Rename(..)
                    | Call::Create(_)
                    | Call::Remove(_) => point += 1,
                    _ => {}
                }
                if extended && sync {
                    syncs.push(point);
                }
            }
            drop(s);
            assert!(syncs.len() >= 5, "{w:?}: {} syncs", syncs.len());
            for &k in &syncs[..5] {
                once(w, base, Arm::CrashAfter(k, Crash::DropAll));
            }
        }
    });
}

lpg_test! {
    /// rmp #58 acceptance: every crash point and every ENOSPC point (reserve,
    /// create, write) of the fast load, and EIO on its writes and syncs; after
    /// each, the reopened graph is empty or complete and passes the integrity
    /// check (counts printed as `SUITE fault ... workload=FastLoad`).
    fn fast_load(ctx) {
        let mut f = NOSPACE.to_vec();
        f.extend([(Kind::SyncData, Fault::Eio), (Kind::WriteAt, Fault::Eio)]);
        sweep(ctx.run_seed, Workload::FastLoad, &f, false);
    }
}

lpg_test! {
    fn checkpoint(ctx) {
        sweep(
            ctx.run_seed,
            Workload::Checkpoint,
            &[(Kind::SyncData, Fault::Eio), (Kind::WriteAt, Fault::Eio)],
            false,
        );
    }
}

lpg_test! {
    fn recovery_checkpoint(ctx) {
        sweep(
            ctx.run_seed,
            Workload::RecoveryCheckpoint,
            &[
                (Kind::SyncData, Fault::Eio),
                (Kind::Reserve, Fault::NoSpace),
                (Kind::Create, Fault::NoSpace),
            ],
            false,
        );
    }
}

lpg_test! {
    fn backup(ctx) {
        let mut f = NOSPACE.to_vec();
        f.push((Kind::ReadAt, Fault::Eio));
        sweep(ctx.run_seed, Workload::Backup, &f, false);
    }
}

lpg_test! {
    fn restore_(ctx) {
        let mut f: Vec<(Kind, Fault)> = Kind::ALL.iter().map(|&k| (k, Fault::Eio)).collect();
        f.extend(NOSPACE);
        sweep(ctx.run_seed, Workload::Restore, &f, false);
    }
}

/// A run may make fewer calls than the dry run, so that the call that was to
/// fail never comes. The oracle's own calls must then not fail in its place:
/// here the failure is due 1 to 40 reads after the restore ends.
#[test]
fn a_failure_that_never_came_does_not_reach_the_oracle() {
    let base = crate::test_support::graph_base();
    let reads = dry_counts(Workload::Restore, base).counts[&Kind::ReadAt];
    for late in [1, 20, 40] {
        let arm = Arm::Fail(Kind::ReadAt, reads + late, Fault::Eio);
        once(Workload::Restore, base, arm);
    }
}

lpg_test! {
    fn migration(ctx) {
        let mut f = NOSPACE.to_vec();
        f.push((Kind::SyncData, Fault::Eio));
        sweep(ctx.run_seed, Workload::Migration, &f, false);
    }
}

/// Audit finding 4 (2026-10-03): the oracle sees an undone batch that came
/// back although a later batch rewrote its keys. Here batches 1, 2 and 3
/// all apply, while the history says batch 2 was undone and never
/// attempted again: the oracle must refuse that state, and accept it for
/// the true history. Without the marker key of each batch, batch 3
/// rewrites every key batch 2 wrote and the two histories are identical.
#[test]
fn the_oracle_sees_an_undone_batch_that_came_back() {
    let r = Run::new(crate::test_support::graph_base());
    let (e, tree, base) = r.create();
    for c in 1..=3 {
        commit(&e, tree, &batch(c)).unwrap();
    }
    let history = |attempted: Vec<u32>| State {
        engine: None,
        tree,
        base: base.clone(),
        acked: attempted.len(),
        attempted,
        loaded: false,
        side: None,
        rows: None,
        indexed: false,
    };
    let undone = history(vec![1, 3]);
    let seen = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_prefix(&e, &undone, "batch 2 came back");
    }))
    .is_err();
    assert!(
        seen,
        "the oracle accepted a state holding the undone batch 2"
    );
    assert_prefix(&e, &history(vec![1, 2, 3]), "true history");
}

/// R3: a checkpoint syncs the data file before it writes `CONTROL`, and
/// writes and syncs `CONTROL` before it renames or removes any segment,
/// each rename or removal followed by its own `sync_dir` (TS-11; Turso
/// fixed two checkpoint-order bugs of this kind, R-TURSO `CHANGELOG.md:1977,
/// 2006`).
#[test]
fn checkpoint_call_order() {
    let base = crate::test_support::graph_base();
    let r = Run::new(base);
    let s = setup(Workload::Checkpoint, &r);
    let e = s.engine.as_ref().unwrap();
    let from = r.fault.calls().len();
    let stats = e.checkpoint().unwrap();
    assert!(
        stats.recycled + stats.removed > 0,
        "precondition: a segment is recycled"
    );
    let calls = r.fault.calls()[from..].to_vec();
    let data = r.db.path().join(data_name(1));
    let control = r.db.path().join(CONTROL);
    let pos = |f: &dyn Fn(&Call) -> bool| calls.iter().position(f);
    let data_sync = pos(&|c| matches!(c, Call::SyncData(p) if *p == data)).unwrap();
    let control_write =
        pos(&|c| matches!(c, Call::WriteAt { path, .. } if *path == control)).unwrap();
    let control_sync = pos(&|c| matches!(c, Call::SyncData(p) if *p == control)).unwrap();
    let is_seg = |p: &Path| p.file_name().and_then(parse_segment_name).is_some();
    let first_recycle = pos(&|c| {
        matches!(c, Call::Rename(a, _) if is_seg(a)) || matches!(c, Call::Remove(p) if is_seg(p))
    })
    .unwrap();
    assert!(
        data_sync < control_write && control_write < control_sync && control_sync < first_recycle
    );
    for (i, c) in calls.iter().enumerate().skip(first_recycle) {
        if matches!(c, Call::Rename(..) | Call::Remove(_)) {
            assert!(
                matches!(calls.get(i + 1), Some(Call::SyncDir(_))),
                "a recycle step without its own sync_dir: {:?}",
                &calls[i..]
            );
        }
    }
    let late_data_write = calls[control_write..]
        .iter()
        .any(|c| matches!(c, Call::WriteAt { path, .. } if *path == data));
    assert!(!late_data_write, "a data page written after CONTROL");
}

/// Builds a database with `n` acknowledged commits in `dir` and closes it
/// without a checkpoint (drop), so its WAL holds them.
fn unclosed(dir: &Path, n: u32) -> (Tree, Model) {
    let e = Engine::create_tuned(
        dir,
        crate::test_support::no_flush(),
        CAP,
        crate::test_support::OWNER,
        sink(),
        tuning(),
    )
    .unwrap();
    let tree = e.create_trees(1).unwrap()[0];
    let mut m = Model::new();
    for c in 1..=n {
        let b = batch(c);
        commit(&e, tree, &b).unwrap();
        apply(&mut m, &b);
    }
    drop(e);
    (tree, m)
}

/// Flips bit 3 of the byte at `at` in `path`.
fn flip(path: &Path, at: u64) {
    let f = FsStorage.open(path).unwrap();
    let mut b = [0u8; 1];
    f.read_at(&mut b, at).unwrap();
    f.write_at(&[b[0] ^ 8], at).unwrap();
}

fn segment(dir: &Path) -> PathBuf {
    let name = FsStorage
        .list(dir)
        .unwrap()
        .into_iter()
        .find(|n| parse_segment_name(n).is_some())
        .unwrap();
    dir.join(name)
}

fn open(dir: &Path) -> Result<Engine, Error> {
    Engine::open_tuned(dir, crate::test_support::no_flush(), CAP, sink(), tuning())
}

/// The groups of the WAL segment `path`, as `(first LSN, end LSN)`, from
/// LSN 0 to the first frame that is not valid.
fn groups(path: &Path) -> Vec<(u64, u64)> {
    use crate::storage::wal::{FRAME_BYTES, FRAME_SIZE, KIND_COMMIT, decode_frame};
    let f = FsStorage.open(path).unwrap();
    let mut out = Vec::new();
    let mut buf = vec![0u8; FRAME_SIZE];
    let mut lsn = 0;
    loop {
        if f.read_at(&mut buf, lsn).unwrap() < FRAME_SIZE {
            return out;
        }
        let Some(h) = decode_frame(&buf, lsn) else {
            return out;
        };
        if h.kind == KIND_COMMIT {
            out.push((h.first_lsn, lsn + FRAME_BYTES));
        }
        lsn += FRAME_BYTES;
    }
}

/// rmp #20 corruption cases: a flipped bit in a WAL frame that a later
/// valid commit frame follows, in both `CONTROL` slots, or in the format
/// version of page 0 fails the open as corruption; a flip in one `CONTROL`
/// slot opens from the other (TS-05); a flip inside the last synced group
/// discards that group as a torn tail (TS-13, user decision 2026-10-02).
#[test]
fn corruption_fails_the_open_or_is_handled_as_recorded() {
    use crate::storage::wal::FRAME_HEADER;
    let base = crate::test_support::graph_base();
    let payload = |lsn: u64| lsn + FRAME_HEADER as u64 + 100;
    type Damage<'a> = &'a dyn Fn(&Path);
    let cases: [(&str, Damage<'_>); 3] = [
        ("WAL frame before a valid group", &|d| {
            let seg = segment(d);
            let g = groups(&seg);
            assert_eq!(g.len(), 5, "create_trees and four batches");
            flip(&seg, payload(g[2].0));
        }),
        ("both CONTROL slots", &|d| {
            flip(&d.join(CONTROL), 60);
            flip(&d.join(CONTROL), 4096 + 60);
        }),
        ("format version of page 0", &|d| {
            flip(&d.join(data_name(1)), 32)
        }),
    ];
    for (what, damage) in cases {
        let dir = tempfile::tempdir_in(base).unwrap();
        unclosed(dir.path(), 4);
        if what.starts_with("format") {
            // Page 0 is on disk after a clean close.
            open(dir.path()).unwrap().close().unwrap();
        }
        damage(dir.path());
        let r = open(dir.path());
        assert!(
            matches!(r, Err(Error::Corruption(_))),
            "{what}: {:?}",
            r.err()
        );
    }
    // One CONTROL slot: opens from the other.
    let dir = tempfile::tempdir_in(base).unwrap();
    let (tree, m) = unclosed(dir.path(), 4);
    flip(&dir.path().join(CONTROL), 60);
    let e = open(dir.path()).unwrap();
    assert!(entries(&e, tree) == m);
    drop(e);
    // The last synced group: discarded as a torn tail.
    let dir = tempfile::tempdir_in(base).unwrap();
    let (tree, _) = unclosed(dir.path(), 4);
    let mut m3 = Model::new();
    for c in 1..=3 {
        apply(&mut m3, &batch(c));
    }
    let seg = segment(dir.path());
    let last = *groups(&seg).last().unwrap();
    flip(&seg, payload(last.0));
    let e = open(dir.path()).unwrap();
    assert!(
        entries(&e, tree) == m3,
        "the damaged last group was not discarded"
    );
    assert_intact(&e, "torn tail");
}

/// rmp #20 corruption case: a flipped bit in a data page read while the
/// database is open fails that read, and every later operation fails until
/// the database is reopened (FR-REC-005).
#[test]
fn a_corrupt_data_page_read_makes_the_database_unusable_until_reopened() {
    let base = crate::test_support::graph_base();
    let dir = tempfile::tempdir_in(base).unwrap();
    let (tree, m) = unclosed(dir.path(), 2);
    open(dir.path()).unwrap().close().unwrap();
    // A small cap keeps only some pages in the pool: open, find a leaf,
    // close, damage it, open with an empty pool and read it.
    let e = open(dir.path()).unwrap();
    let leaf = {
        let mut p = tree.root();
        loop {
            let pin = e.pool().fetch(p).unwrap();
            let g = pin.read().unwrap();
            if crate::storage::page::page_type(&g) == Some(crate::storage::page::PageType::Leaf) {
                break p;
            }
            p = crate::storage::btree::node::leftmost(&g);
        }
    };
    e.close().unwrap();
    flip(
        &dir.path().join(data_name(1)),
        leaf * crate::storage::page::PAGE_BYTES + 3000,
    );
    let e = open(dir.path()).unwrap();
    let r = e.store().scan_prefix(tree, b"", |_, _| true);
    assert!(matches!(r, Err(Error::Corruption(_))), "{r:?}");
    assert!(matches!(e.check(), Err(Error::Unusable)));
    assert!(matches!(
        e.store().get(tree, &key(1), &mut Vec::new()),
        Err(Error::Unusable)
    ));
    assert!(commit(&e, tree, &batch(9)).is_err());
    drop(e);
    // Repaired by rewriting the page: the reopened database works. (Media
    // failure is repaired by restoring a backup, FR-REC-004.)
    flip(
        &dir.path().join(data_name(1)),
        leaf * crate::storage::page::PAGE_BYTES + 3000,
    );
    let e = open(dir.path()).unwrap();
    assert!(entries(&e, tree) == m);
}

/// The incomplete-artefact rule of the backup sweep: a backup that stopped
/// after `MANIFEST.tmp` but before its rename is refused.
#[test]
fn a_backup_with_only_manifest_tmp_is_refused() {
    let base = crate::test_support::graph_base();
    let r = Run::new(base);
    let s = setup(Workload::Backup, &r);
    s.engine.as_ref().unwrap().backup(r.target.path()).unwrap();
    FsStorage
        .rename(
            &r.target.path().join(MANIFEST),
            &r.target.path().join(MANIFEST_TMP),
        )
        .unwrap();
    let back = restore(r.target.path(), r.restored.path(), r.storage(), CAP, sink());
    assert!(
        matches!(back, Err(Error::IncompleteBackup(_))),
        "{:?}",
        back.err()
    );
}
