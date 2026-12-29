//! Commits with an unknown outcome (TS-16 Unknown outcome, rmp #520): a
//! commit that fails once its `COMMIT` record began to be written is
//! [`Error::CommitUnknown`]; one that fails before is its own error, and is
//! never stored.

use super::large::{all_or_nothing, crash_base, crash_tx_from, graph, labelled};
use super::*;
use crate::storage::fault::{Call, Crash, Fault, FaultStorage, Kind};
use crate::storage::wal::parse_segment_name;
use crate::test_support::{TestContext, lpg_test};

/// The commit of a sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Path {
    Small,
    Large,
}

/// A database with the base state of the crash tests.
struct Base {
    dir: tempfile::TempDir,
    storage: Arc<FaultStorage>,
    engine: Engine,
    old_label: u64,
    new_label: u64,
    old: Vec<u64>,
}

impl Base {
    fn new(root: &std::path::Path) -> Base {
        let dir = tempfile::tempdir_in(root).unwrap();
        let storage = Arc::new(FaultStorage::new(Box::new(crate::storage::FsStorage)));
        if root.starts_with(crate::test_support::GRAPH_DIR) {
            storage.skip_device_sync();
        }
        let engine = Engine::create_tuned(
            dir.path(),
            storage.clone(),
            CAP,
            crate::test_support::OWNER,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap();
        pause_gc(&engine);
        let (old_label, new_label, old) = crash_base(&engine);
        Base {
            dir,
            storage,
            engine,
            old_label,
            new_label,
            old,
        }
    }

    /// Runs the transaction; `before` runs just before its commit.
    fn commit(&self, path: Path, before: impl FnOnce()) -> Result<Option<u64>> {
        let e = &self.engine;
        if path == Path::Large {
            return crash_tx_from(e, self.old_label, self.new_label, &self.old, before);
        }
        let mut tx = e.begin(Isolation::Serializable)?;
        let g = graph(&mut tx);
        tx.create_node(&g, &[self.new_label], &[])?;
        before();
        tx.commit()
    }

    /// Crashes, reopens, checks the database and returns whether the
    /// transaction is there.
    fn stored(self, path: Path, mode: Crash, what: &str) -> bool {
        drop(self.engine);
        self.storage.clear_faults();
        self.storage.crash(mode).unwrap();
        let e = Engine::open_tuned(
            self.dir.path(),
            self.storage,
            CAP,
            Arc::new(RecordingSink::default()),
            tuning(),
        )
        .unwrap_or_else(|e| panic!("{what}: reopen: {e}"));
        if path == Path::Large {
            return all_or_nothing(&e, self.old_label, self.new_label, what);
        }
        assert_eq!(labelled(&e, self.old_label).len(), 40, "{what}");
        super::large::assert_whole(&e, what);
        match labelled(&e, self.new_label).len() {
            0 => false,
            1 => true,
            n => panic!("{what}: {n} new nodes"),
        }
    }
}

fn is_wal(p: &std::path::Path) -> bool {
    p.file_name()
        .is_some_and(|n| parse_segment_name(n).is_some())
}

/// The writes to the WAL among `calls`.
fn wal_writes(calls: &[Call]) -> usize {
    let wal = |c: &&Call| matches!(c, Call::WriteAt { path, .. } if is_wal(path));
    calls.iter().filter(wal).count()
}

/// Fails every storage call of a commit in turn, and reopens after a crash
/// that keeps the unsynced writes and after one that loses them. The write of
/// the `COMMIT` record is the last one to the WAL before the first sync of the
/// WAL: a run without faults counts them.
fn sweep(ctx: &mut TestContext, path: Path) {
    for root in crate::test_support::test_dirs() {
        let base = Base::new(root.path());
        let f = base.storage.clone();
        let mut counts = Vec::new();
        let mut from = 0;
        base.commit(path, || {
            counts = Kind::ALL.map(|k| f.count(k)).to_vec();
            from = f.calls().len();
        })
        .unwrap();
        let calls = f.calls().split_off(from);
        let made: Vec<(Kind, u64)> = std::iter::zip(Kind::ALL, &counts)
            .map(|(k, n)| (k, f.count(k) - n))
            .collect();
        let synced = calls
            .iter()
            .position(|c| matches!(c, Call::SyncData(p) if is_wal(p)))
            .expect("the commit syncs the WAL");
        let record = wal_writes(&calls[..synced]);
        assert!(record > 0);
        let after_crash = |stored: bool| base.stored(path, Crash::DropAll, "no fault") == stored;
        assert!(after_crash(true));

        // Outcomes: failed for good, unknown and absent, unknown and stored.
        let (mut definite, mut absent, mut stored) = (0, 0, 0);
        for (kind, n) in &made {
            for i in 1..=*n {
                for mode in [Crash::KeepAll, Crash::DropAll] {
                    let fault = *ctx.pick(&[Fault::Eio, Fault::NoSpace]);
                    let what = format!("{path:?}: {kind:?} {i} of {n}, {fault:?}, {mode:?}");
                    let base = Base::new(root.path());
                    let f = base.storage.clone();
                    let mut from = 0;
                    let r = base.commit(path, || {
                        from = f.calls().len();
                        f.fail_nth(*kind, f.count(*kind) + i, fault);
                    });
                    let began = wal_writes(&f.calls()[from..]) >= record;
                    let unusable = base.engine.check().is_err();
                    let there = base.stored(path, mode, &what);
                    match r {
                        Ok(_) => assert!(there, "{what}: a commit is lost"),
                        Err(Error::CommitUnknown(cause)) => {
                            assert!(began, "{what}: in doubt before its record: {cause}");
                            assert!(unusable, "{what}: {cause}");
                            assert!(!matches!(*cause, Error::CommitUnknown(_)), "{what}");
                            let e = crate::Error::from(Error::CommitUnknown(cause));
                            assert_eq!(e.code(), "08007", "{what}");
                            assert_eq!(e.cause().map(crate::Error::code), Some("50N00"), "{what}");
                            if there {
                                stored += 1;
                            } else {
                                absent += 1;
                            }
                        }
                        Err(e) => {
                            assert!(!began, "{what}: the outcome is unknown: {e}");
                            assert!(matches!(e, Error::Io(_)), "{what}: {e:?}");
                            assert!(!there, "{what}: a failed commit is stored: {e}");
                            definite += 1;
                        }
                    }
                }
            }
        }
        println!(
            "{path:?} at {}: calls {made:?}, record in WAL write {record}; \
             {definite} definite, {absent} unknown and absent, {stored} unknown and stored",
            root.path().display()
        );
        // At least the write and the sync of the record, twice each.
        assert!(absent >= 4, "{absent}");
        if path == Path::Large {
            assert!(stored > 0, "no fault after the commit point");
            assert!(definite > 0, "no fault before the record");
        }
    }
}

lpg_test! {
    /// rmp #520 AC 1 and 2, the large path (TS-16 L4 to L6).
    fn a_fault_at_any_call_of_a_large_commit_tells_whether_the_outcome_is_known(ctx) {
        sweep(ctx, Path::Large);
    }
}

lpg_test! {
    /// rmp #520 AC 1, the group write and sync of a small commit (TS-16
    /// step 8).
    fn a_fault_at_any_call_of_a_small_commit_tells_whether_the_outcome_is_known(ctx) {
        sweep(ctx, Path::Small);
    }
}

/// rmp #520 AC 2: a small commit whose page changes fail (TS-16 step 6) has
/// its own error, and is not stored.
#[test]
fn a_small_commit_that_fails_before_its_record_is_not_in_doubt() {
    for root in crate::test_support::test_dirs() {
        let base = Base::new(root.path());
        let points = &base.engine.wal().points;
        *points.batch_body.lock().unwrap() = Some(Box::new(|_| {
            Err(Error::Io(std::io::ErrorKind::Other.into()))
        }));
        let r = base.commit(Path::Small, || ());
        assert!(matches!(r, Err(Error::Io(_))), "{r:?}");
        *points.batch_body.lock().unwrap() = None;
        assert!(!base.stored(Path::Small, Crash::KeepAll, "a failed batch"));
    }
}

/// A commit that finds the database unusable never starts, so its outcome is
/// known.
#[test]
fn a_commit_on_an_unusable_database_is_not_in_doubt() {
    for path in [Path::Small, Path::Large] {
        let root = graph_dir();
        let base = Base::new(root.path());
        let health = &base.engine.core().health;
        let r = base.commit(path, || drop(health.fail(Error::Unusable)));
        assert!(matches!(r, Err(Error::Unusable)), "{r:?}");
        assert!(!base.stored(path, Crash::KeepAll, "unusable"));
    }
}
