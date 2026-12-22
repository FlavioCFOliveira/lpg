//! How requests end at the edges of [`super`]'s cases: while a backup runs,
//! without a thread to be had, between two commits, at the end of an
//! export, past `close`, and after a panic inside the engine.

use super::*;

use std::ffi::OsString;
use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use crate::ImportTarget;
use crate::api::{most_threads, threads};
use crate::index::build::Phase;
use crate::obs::MetricsSink;
use crate::storage::engine::Engine;
use crate::storage::sort::MIN_MEMORY;
use crate::storage::spill::TMP;
use crate::storage::{Storage, StorageFile, StorageLock};
use crate::types::limits::MAX_DEPTH;

/// A point where the test holds a thread of the crate.
pub(super) struct Gate {
    reached: mpsc::Receiver<()>,
    go: mpsc::Sender<()>,
}

/// The gate, and what the thread to hold calls: it returns once the gate is
/// opened or dropped, also by a failed test.
pub(super) fn gate() -> (Gate, impl Fn() + Send + Sync + 'static) {
    let (at, reached) = mpsc::channel();
    let (go, wait) = mpsc::channel::<()>();
    let (at, wait) = (std::sync::Mutex::new(at), std::sync::Mutex::new(wait));
    let hold = move || {
        let _ = at.lock().unwrap().send(());
        let _ = wait.lock().unwrap().recv();
    };
    (Gate { reached, go }, hold)
}

impl Gate {
    pub(super) async fn reached(&self) {
        super::super::api::wait_for(&self.reached).await;
    }

    /// Whether a thread has reached it since the last time it was asked.
    pub(super) fn is_reached(&self) -> bool {
        self.reached.try_recv().is_ok()
    }

    pub(super) fn open(&self) {
        self.go.send(()).unwrap();
    }
}

/// Holds whatever reaches `phase`.
fn gate_at(db: &Database, phase: Phase) -> Gate {
    gate_and_trace(db, phase).0
}

/// [`gate_at`], and the phases reached from now on.
fn gate_and_trace(db: &Database, phase: Phase) -> (Gate, Arc<std::sync::Mutex<Vec<Phase>>>) {
    let (g, hold) = gate();
    let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = trace.clone();
    *db.engine_handle().core().builds.hook.lock().unwrap() = Some(Arc::new(move |p| {
        seen.lock().unwrap().push(p);
        if p == phase {
            hold();
        }
    }));
    (g, trace)
}

/// Closes `f`'s database with no timeout, and returns once `close` has
/// stopped every request older than this call: it stops the oldest first,
/// so a younger one that ended tells.
async fn close_and_stop(f: &Fixture) -> tokio::task::JoinHandle<Result<(), Error>> {
    let calls = f.spins.load(Ordering::SeqCst);
    let probe = spawn(&f.session().await, "CALL t.spin()");
    f.spinning(calls + 1).await;
    let db = f.db.clone();
    let close = tokio::spawn(async move { db.close_with_timeout(ms(0)).await });
    let (r, _) = within(WAIT_BOUND, "the probe", probe).await.unwrap();
    assert_eq!(r.unwrap_err().code(), "25N14");
    close
}

type Backup = tokio::task::JoinHandle<Result<(), Error>>;

/// Starts a backup into `target` and holds it, with its latches, once it
/// has copied the data file.
async fn held_backup(f: &Fixture, target: &Path) -> (Gate, Backup) {
    std::fs::create_dir(target).unwrap();
    let (g, hold) = gate();
    *f.db
        .engine_handle()
        .core()
        .wal
        .points
        .backup_copied
        .lock()
        .unwrap() = Some(Box::new(hold));
    let (db, target) = (f.db.clone(), target.to_path_buf());
    let run = tokio::spawn(async move { db.backup(&target).await });
    g.reached().await;
    (g, run)
}

/// The waits for a running backup so far.
fn backup_waits(f: &Fixture) -> u64 {
    let e = f.db.engine_handle();
    e.core().load_waits.load(Ordering::SeqCst) + e.core().install_waits.load(Ordering::SeqCst)
}

pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !done() {
        assert!(t0.elapsed() < WAIT_BOUND, "never: {what}");
        tokio::time::sleep(ms(1)).await;
    }
}

/// The bytes reserved for work, once the plan cache, which may keep the
/// statements that ran, is emptied.
pub(super) fn reserved(e: &Engine) -> u64 {
    while e.core().plans.evict_one() {}
    e.core().accountant.guarded()
}

pub(super) fn temporary_files(path: &Path) -> Vec<(OsString, Vec<u8>)> {
    let mut all: Vec<_> = std::fs::read_dir(path.join(TMP))
        .into_iter()
        .flatten()
        .map(|e| e.unwrap())
        .map(|e| (e.file_name(), std::fs::read(e.path()).unwrap()))
        .collect();
    all.sort();
    all
}

/// 100 000 rows, sorted, which do not fit [`MIN_MEMORY`].
pub(super) const SORTED: &str = "MATCH (a:A), (b:A), (c:A), (d:A), (e:A) \
     RETURN a.id AS a, b.id AS b, c.id AS c, d.id AS d, e.id AS e \
     ORDER BY e, d, c, b, a";

/// Makes the operators of `db` spill past [`MIN_MEMORY`].
pub(super) fn small_quota(db: &Database) {
    *db.engine_handle()
        .core()
        .spill_quota_override
        .lock()
        .unwrap() = Some(MIN_MEMORY);
}

// Work that waits for a backup (rmp #391, #413, #414).

/// A fast load and a constraint creation that wait for a running backup end
/// with 25N14 when they are cancelled, terminated or timed out, and stop
/// when their future is dropped, while the backup goes on. They leave
/// nothing behind, the pages of the constraint's build included.
#[test]
fn work_that_waits_for_a_backup_stops() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        rows(&s, "INSERT (:B {v: 1}), (:B {v: 2})").await;
        let target = f._dir.path().join("backup");
        let (gate, backup) = held_backup(&f, &target).await;
        let mut round = 0;
        for op in [Operation::FastLoad, Operation::Constraint] {
            for how in ["cancelled", "terminated", "timed out", "dropped"] {
                // Each import has a report of its own, which must not exist.
                let input = f._dir.path().join(format!("in{round}"));
                nodes_csv(&input, 10);
                round += 1;
                s.set_limits(Limits {
                    time: (how == "timed out").then_some(ms(1000)),
                    ..Limits::default()
                });
                let waits = backup_waits(&f);
                let run = tokio::spawn(op.run(s.clone(), input.clone()));
                until("the operation waits", || backup_waits(&f) > waits).await;
                match how {
                    "cancelled" => assert!(s.cancel()),
                    "terminated" => {
                        let l = f.session().await;
                        let all = l.list_transactions().await.unwrap();
                        // The backup is not listed.
                        let [t] = all.as_slice() else {
                            panic!("{all:?}")
                        };
                        assert!(l.terminate_transaction(t.id).await.unwrap());
                    }
                    "dropped" => run.abort(),
                    _ => {}
                }
                let r = within(ms(3000), "the operation", run).await;
                if how == "dropped" {
                    assert!(r.unwrap_err().is_cancelled());
                } else {
                    let e = r.unwrap().unwrap_err();
                    assert_eq!(e.code(), "25N14", "{op:?} {how}");
                    assert!(e.message().contains(how), "{op:?}: {}", e.message());
                }
                s.set_limits(Limits::default());
                until_free(&s).await;
                f.none_listed_within(ms(1000)).await;
                assert!(!backup.is_finished(), "the backup is still held");
            }
        }
        gate.open();
        backup.await.unwrap().unwrap();
        let e = f.db.engine_handle();
        assert!(e.store().build_records().unwrap().is_empty());
        drop(e);
        // No constraint, no node.
        rows(&s, "INSERT (:B {v: 1})").await;
        f.db.close().await.unwrap();
        let gql = "USE /public/g MATCH (n) RETURN count(*) AS c";
        assert_eq!(f.after_reopen(gql).await, 0);
    });
}

/// `close` stops, after its timeout, a backup and what waits for it: a fast
/// load, a constraint creation and an index build. The stopped backup
/// leaves no artefact that restores; the database reopens intact.
#[test]
fn close_stops_a_backup_and_what_waits_for_it() {
    both(|| async {
        let f = Fixture::new().await;
        let input = f._dir.path().join("in");
        nodes_csv(&input, 10);
        let s = f.session().await;
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        rows(&s, "INSERT (:B {v: 1}), (:B {v: 2})").await;
        let target = f._dir.path().join("backup");
        let (gate, backup) = held_backup(&f, &target).await;
        let mut waiting = Vec::new();
        for op in [Operation::FastLoad, Operation::Constraint] {
            let waits = backup_waits(&f);
            waiting.push(tokio::spawn(op.run(f.session().await, input.clone())));
            until("the operation waits", || backup_waits(&f) > waits).await;
        }
        let waits = backup_waits(&f);
        s.create_index(GRAPH, IndexKind::Range, Entity::Node, "A", &["id", "v"])
            .await
            .unwrap();
        until("the index build waits", || backup_waits(&f) > waits).await;
        let db = f.db.clone();
        let close = tokio::spawn(async move { db.close_with_timeout(ms(0)).await });
        // They end while the backup is held. It was stopped before them:
        // `close` stops the oldest first.
        for w in waiting {
            let r = within(ms(2000), "a waiter", w).await.unwrap();
            assert_eq!(r.unwrap_err().code(), "25N14");
        }
        assert!(!close.is_finished());
        gate.open();
        let r = within(ms(2000), "the backup", backup).await.unwrap();
        assert_eq!(r.unwrap_err().code(), "25N14");
        within(ms(2000), "close", close).await.unwrap().unwrap();
        let to = tempfile::tempdir_in(f._dir.path()).unwrap();
        let r = Database::restore(
            &target,
            to.path(),
            no_flush(),
            CAP,
            Options::new(f.auth.clone()),
        )
        .await;
        assert_eq!(r.map(drop).unwrap_err().code(), "51N41");
        let gql = "USE /public/g MATCH (n) RETURN count(*) AS c";
        assert_eq!(f.after_reopen(gql).await, 0);
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

// No thread to be had (rmp #410).

pub(super) type Waiter = tokio::task::JoinHandle<(Result<(), Error>, Instant)>;

/// Lets no request thread be created and has the ones that live wait for
/// the lock of node 1 of `f`, in some of `idle`.
pub(super) async fn occupy(f: &Fixture, idle: &mut Vec<Session>) -> Vec<Waiter> {
    most_threads(Some(0));
    // A clean-up occupies a thread without waiting for the lock.
    until("the clean-ups end", || f.db.inner.txs.clearing() == 0).await;
    let locks = f.db.engine_handle().core().mvcc.locks.clone();
    let mut waiters = Vec::new();
    loop {
        let s = idle.pop().expect("more sessions than threads");
        let n = locks.waiting();
        let w = spawn(&s, UPDATE);
        until("the update waits or is refused", || {
            w.is_finished() || locks.waiting() > n
        })
        .await;
        if !w.is_finished() {
            waiters.push(w);
            continue;
        }
        // Every thread that had a caller's result to give is free since, so
        // the first refusal tells that all wait.
        let (r, _) = w.await.unwrap();
        assert_eq!(r.unwrap_err().code(), "51N66");
        idle.push(s);
        break;
    }
    assert!(!waiters.is_empty(), "no thread waits");
    waiters
}

pub(super) fn any_thread() {
    most_threads(None);
}

pub(super) async fn sessions(f: &Fixture, n: usize) -> Vec<Session> {
    let mut all = Vec::new();
    for _ in 0..n {
        all.push(f.session().await);
    }
    all
}

/// 10 000 rows, several batches.
const LONG: &str = "MATCH (a:A), (b:A), (c:A), (d:A) RETURN a.id AS x";

/// When the system gives no thread and every thread waits for a lock, a
/// request and the next batch of a stream fail with 51N66, and the lock's
/// holder commits, which ends the waits; `close` then does the same.
#[test]
fn without_a_thread_requests_fail_and_commit_and_close_run() {
    both(|| async {
        let f = Fixture::new().await;
        let mut idle = sessions(&f, 60).await;
        let (_hs, holder) = f.holder().await;
        let (auto, explicit) = (f.session().await, f.session().await);
        let mut st = auto.execute(LONG, Parameters::new()).await.unwrap();
        st.next().await.unwrap().unwrap();
        let t = explicit.begin(TransactionOptions::default()).await.unwrap();
        let mut st2 = t.execute(LONG, Parameters::new()).await.unwrap();
        st2.next().await.unwrap().unwrap();

        let waiters = occupy(&f, &mut idle).await;
        let e = error(&idle[0], READ).await;
        assert_eq!(e.code(), "51N66", "{e}");
        assert!(e.message().contains("no thread"), "{e}");
        assert_eq!(drain(st).await.unwrap_err().code(), "51N66");
        assert_eq!(drain(st2).await.unwrap_err().code(), "51N66");
        // Its transaction failed with it.
        assert!(t.commit().await.is_err());
        within(ms(5000), "the commit", holder.commit())
            .await
            .unwrap();
        for w in waiters {
            let (r, _) = within(WAIT_BOUND, "a waiter", w).await.unwrap();
            if let Err(e) = r {
                // The version it read is no longer the latest, or its next
                // step found no thread.
                assert!(matches!(e.code(), "25N11" | "51N66"), "{e}");
            }
        }
        any_thread();
        f.none_listed_within(ms(1000)).await;
        let v = int(&idle[0], READ).await;
        assert!(v >= 1, "the holder's update is stored");

        let (_hs, _holder) = f.holder().await;
        let waiters = occupy(&f, &mut idle).await;
        let close = f.db.close_with_timeout(ms(0));
        within(ms(5000), "close", close).await.unwrap();
        for w in waiters {
            let (r, _) = within(WAIT_BOUND, "a waiter", w).await.unwrap();
            assert_eq!(r.unwrap_err().code(), "25N14");
        }
        any_thread();
        assert_eq!(f.after_reopen(READ).await, v);
    });
}

/// A `close` for which no thread is to be had, the reserved one closing
/// another database, fails with 51N66 and leaves the database open.
#[test]
fn a_close_without_a_thread_leaves_the_database_open() {
    both(|| async {
        let (f, other) = (Fixture::new().await, Fixture::new().await);
        let mut idle = sessions(&f, 60).await;
        let (_hs, holder) = f.holder().await;
        let (_os, theirs) = other.holder().await;
        let waiters = occupy(&f, &mut idle).await;
        let db = other.db.clone();
        let closing = tokio::spawn(async move { db.close_with_timeout(WAIT_BOUND).await });
        let t0 = Instant::now();
        while other
            .db
            .session(OWNER, None, None)
            .await
            .is_err_and(|e| e.code() != "08N09")
        {
            assert!(t0.elapsed() < WAIT_BOUND);
            tokio::time::sleep(ms(1)).await;
        }
        for _ in 0..2 {
            let e = f.db.close().await.unwrap_err();
            assert_eq!(e.code(), "51N66", "{e}");
        }
        holder.rollback().await.unwrap();
        for w in waiters {
            let _ = within(WAIT_BOUND, "a waiter", w).await.unwrap();
        }
        any_thread();
        // Open: it takes a new session and a write.
        rows(&f.session().await, UPDATE).await;
        theirs.commit().await.unwrap();
        within(ms(5000), "the other close", closing)
            .await
            .unwrap()
            .unwrap();
        f.db.close().await.unwrap();
        assert_eq!(other.after_reopen(READ).await, 1);
    });
}

/// Without a thread for its build, `create_index` fails and there is no
/// index.
#[test]
fn an_index_whose_build_has_no_thread_is_not_created() {
    current(async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let e = f.db.engine_handle();
        let before = e.core().catalog.schema().len();
        let create = || s.create_index(GRAPH, IndexKind::Range, Entity::Node, "A", &["id", "v"]);
        e.core().builds.no_thread.store(true, Ordering::SeqCst);
        assert!(create().await.is_err());
        assert_eq!(e.core().catalog.schema().len(), before);
        e.core().builds.no_thread.store(false, Ordering::SeqCst);
        let id = create().await.unwrap();
        crate::api::blocking(move || e.wait_index(id))
            .await
            .unwrap()
            .unwrap();
        f.db.close().await.unwrap();
    });
}

// The time limit and the caller's runtime (rmp #408).

/// The time limit ends a wait for a lock and an idle transaction on a
/// runtime without a time driver, after the runtime was dropped, and
/// without any runtime.
#[test]
fn the_time_limit_needs_no_runtime() {
    let plain = || {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    };
    let limited = || Limits {
        time: Some(ms(150)),
        ..Limits::default()
    };
    let timed_out = |e: Error| {
        assert_eq!(e.code(), "25N14");
        assert!(e.message().contains("timed out"), "{e}");
    };
    let rt = plain();
    let f = rt.block_on(Fixture::new());
    let (_hs, holder) = rt.block_on(f.holder());
    let s = rt.block_on(f.session());
    s.set_limits(limited());
    timed_out(rt.block_on(error(&s, UPDATE)));
    timed_out(threads::wait(error(&s, UPDATE)));
    rt.block_on(holder.rollback()).unwrap();

    let t = rt.block_on(s.begin(TransactionOptions::default())).unwrap();
    drop(rt.block_on(t.execute(UPDATE, Parameters::new())).unwrap());
    drop(rt);
    // It is aborted, and stays listed until its session ends it.
    let other = threads::wait(f.session());
    wait_until("the limit stops the idle transaction", || {
        let all = threads::wait(other.list_transactions()).unwrap();
        assert_eq!(all.len(), 1, "{all:?}");
        all[0].status == "Terminated with reason: timed out"
    });
    // Its lock is free and its write is gone, although nothing was asked of
    // its session.
    threads::wait(rows(&other, UPDATE));
    assert_eq!(threads::wait(int(&other, READ)), 1);
    timed_out(threads::wait(t.commit()).unwrap_err());
    assert_eq!(threads::wait(f.listed()), 0);
    threads::wait(f.db.close()).unwrap();
}

// The end of an export (rmp #391, #413, #425).

pub(super) fn scope_of(query: bool) -> ExportScope {
    if query {
        ExportScope::Query {
            gql: LONG.into(),
            parameters: Parameters::new(),
        }
    } else {
        ExportScope::Graph(GRAPH.into())
    }
}

/// Until its files are renamed, an export, that of a query's result
/// included, whose own transaction has then committed, keeps its session
/// busy and ends with 25N14 when it is cancelled, when its time limit
/// passes and when the database closes, which waits for it; it leaves no
/// file. After its last point `cancel` returns `false` and it succeeds.
#[test]
fn an_export_stops_until_it_renames_its_files() {
    both(|| async {
        for query in [false, true] {
            for how in ["cancelled", "timed out", "closed", "late"] {
                let what = format!("query {query}, {how}");
                let f = Fixture::new().await;
                let out = f._dir.path().join("out");
                std::fs::create_dir(&out).unwrap();
                let s = f.session().await;
                if how == "timed out" {
                    s.set_limits(Limits {
                        time: Some(ms(1000)),
                        ..Limits::default()
                    });
                }
                let late = how == "late";
                let gate = gate_at(
                    &f.db,
                    if late {
                        Phase::ExportRenaming
                    } else {
                        Phase::ExportSynced
                    },
                );
                let (s2, o2) = (s.clone(), out.clone());
                let run = tokio::spawn(async move {
                    s2.export(scope_of(query), Format::JsonLines, &o2, &["x.jsonl"])
                        .await
                });
                gate.reached().await;
                assert_eq!(error(&s, READ).await.code(), "25N03", "{what}");
                let mut close = None;
                match how {
                    "cancelled" => assert!(s.cancel(), "{what}"),
                    "timed out" => tokio::time::sleep(ms(1500)).await,
                    "closed" => close = Some(close_and_stop(&f).await),
                    _ => assert!(!s.cancel(), "{what}"),
                }
                if let Some(c) = &close {
                    assert!(!c.is_finished(), "{what}: close did not wait");
                }
                gate.open();
                let r = within(ms(2000), &what, run).await.unwrap();
                let left = std::fs::read_dir(&out).unwrap().count();
                if late {
                    assert!(r.is_ok(), "{what}: {r:?}");
                    assert!(out.join("x.jsonl").exists() && left == 1, "{what}");
                } else {
                    assert_eq!(r.unwrap_err().code(), "25N14", "{what}");
                    assert_eq!(left, 0, "{what}: a file is left");
                }
                match close {
                    Some(c) => within(ms(2000), "close", c).await.unwrap().unwrap(),
                    None => {
                        s.set_limits(Limits::default());
                        assert_eq!(int(&s, READ).await, 0, "{what}: the session goes on");
                        f.db.close().await.unwrap();
                    }
                }
                assert_eq!(f.after_reopen(READ).await, 0, "{what}");
            }
        }
    });
}

/// In an explicit transaction, a stop that comes while a query's export
/// renames its files does not fail the export, and ends the transaction,
/// which goes on after it.
#[test]
fn a_stop_during_the_renames_ends_the_transaction_after_the_export() {
    both(|| async {
        let f = Fixture::new().await;
        let out = f._dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let s = f.session().await;
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        t.execute(UPDATE, Parameters::new()).await.unwrap();
        let gate = gate_at(&f.db, Phase::ExportRenaming);
        let (s2, o2) = (s.clone(), out.clone());
        let run = tokio::spawn(async move {
            s2.export(scope_of(true), Format::JsonLines, &o2, &["x.jsonl"])
                .await
        });
        gate.reached().await;
        assert!(!s.cancel());
        gate.open();
        assert_eq!(run.await.unwrap().unwrap().rows, 10_000);
        assert!(out.join("x.jsonl").exists());
        assert_eq!(t.commit().await.unwrap_err().code(), "25N14");
        // Not stopped, the transaction goes on after an export.
        *f.db.engine_handle().core().builds.hook.lock().unwrap() = None;
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        t.execute(UPDATE, Parameters::new()).await.unwrap();
        s.export(scope_of(true), Format::JsonLines, &out, &["y.jsonl"])
            .await
            .unwrap();
        t.commit().await.unwrap();
        assert_eq!(int(&s, READ).await, 1);
        f.db.close().await.unwrap();
    });
}

// Between the commits of an operation (rmp #391, #425).

/// An import of a database commits its catalog, then loads each graph. One
/// that is dropped between the two, or cancelled while the catalog commits,
/// stops there: the graphs stay empty.
#[test]
fn a_database_import_stops_between_its_commits() {
    both(|| async {
        let f = Fixture::new().await;
        let dir = f._dir.path().join("dump");
        std::fs::create_dir(&dir).unwrap();
        f.session()
            .await
            .export(ExportScope::Database, Format::Dump, &dir, &["db.dump"])
            .await
            .unwrap();
        for during_commit in [false, true] {
            let path = f._dir.path().join(format!("db{during_commit}"));
            std::fs::create_dir(&path).unwrap();
            let auth: Arc<SlowAuth> = Arc::default();
            let options = || Options::new(auth.clone());
            let db = Database::create(&path, no_flush(), CAP, OWNER, options())
                .await
                .unwrap();
            let s = session(&db, OWNER).await;
            let gate = if during_commit {
                // The next commit is the catalog's.
                let checked = gate_at(&db, Phase::DatabaseChecked);
                (checked, true)
            } else {
                (gate_at(&db, Phase::LoadLocked), false)
            };
            // Each import has a report of its own, which must not exist.
            let report = format!("rep{during_commit}");
            let request = ImportRequest::new(
                Format::Dump,
                ImportTarget::Database,
                &dir,
                "db.dump",
                &report,
            );
            let s2 = s.clone();
            let run = tokio::spawn(async move { s2.import(request).await });
            let (gate, before_commit) = gate;
            gate.reached().await;
            if before_commit {
                let (commit, hold) = self::gate();
                *db.engine_handle().core().prelatch_hook.lock().unwrap() = Some(Box::new(hold));
                gate.open();
                commit.reached().await;
                assert!(!s.cancel(), "the catalog is committing");
                commit.open();
                let e = within(ms(2000), "the import", run)
                    .await
                    .unwrap()
                    .unwrap_err();
                assert_eq!(e.code(), "25N14");
                assert!(e.message().contains("cancelled"), "{e}");
            } else {
                run.abort();
                assert!(run.await.unwrap_err().is_cancelled());
                assert_eq!(error(&s, READ).await.code(), "25N03");
                gate.open();
            }
            until_free(&s).await;
            assert!(s.list_transactions().await.unwrap().is_empty());
            assert_eq!(int(&s, "MATCH (n) RETURN count(*) AS c").await, 0);
            db.close().await.unwrap();
            let db = Database::open(&path, no_flush(), CAP, options())
                .await
                .unwrap();
            assert!(db.check_integrity().await.unwrap().is_ok());
            db.close().await.unwrap();
        }
        f.db.close().await.unwrap();
    });
}

/// After a dropped `next()` whose auto-commit statement was committing, the
/// next one returns how the commit ended: `None`, with the summary, and the
/// write is stored.
#[test]
fn a_stream_dropped_while_it_commits_returns_the_outcome() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let gql = "MATCH (n:A) WHERE n.id = 1 SET n.v = n.v + 1 RETURN n.v AS v";
        let mut st = s.execute(gql, Parameters::new()).await.unwrap();
        assert_eq!(st.next().await.unwrap().unwrap(), [Value::Int(1)]);
        let (gate, hold) = gate();
        *f.db.engine_handle().core().prelatch_hook.lock().unwrap() = Some(Box::new(hold));
        {
            let mut next = Box::pin(st.next());
            let mut reached = Box::pin(gate.reached());
            std::future::poll_fn(|cx| {
                assert!(next.as_mut().poll(cx).is_pending(), "it did not commit");
                reached.as_mut().poll(cx)
            })
            .await;
        }
        assert_eq!(error(&s, READ).await.code(), "25N03");
        gate.open();
        assert_eq!(st.next().await.unwrap(), None);
        assert_eq!(st.summary().unwrap().counters.properties_set, 1);
        assert_eq!(st.next().await.unwrap(), None);
        assert_eq!(int(&f.session().await, READ).await, 1);
        until_free(&s).await;
        f.db.close().await.unwrap();
    });
}

// `close` (rmp #413, #414, #419).

/// While `close` waits, an open auto-commit stream is read to its end, a
/// transaction creates a directory and is rolled back, and `close` then
/// returns.
#[test]
fn a_rollback_and_an_open_stream_end_while_close_waits() {
    both(|| async {
        let f = Fixture::new().await;
        let (_hs, holder) = f.holder().await;
        let s = f.session().await;
        let mut st = s.execute(LONG, Parameters::new()).await.unwrap();
        st.next().await.unwrap().unwrap();
        let db = f.db.clone();
        let close = tokio::spawn(async move { db.close_with_timeout(WAIT_BOUND).await });
        let t0 = Instant::now();
        while f.db.session(OWNER, None, None).await.is_ok() {
            assert!(t0.elapsed() < WAIT_BOUND);
            tokio::time::sleep(ms(1)).await;
        }
        assert_eq!(drain(st).await.unwrap(), 9_999);
        // Its look-up of the owner belongs to the active transaction.
        holder.create_directory("/d").await.unwrap();
        assert!(!close.is_finished());
        holder.rollback().await.unwrap();
        within(ms(1000), "close", close).await.unwrap().unwrap();
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

/// A stream held past `close` keeps nothing of the database open, spill
/// files included: it reopens at once, and the old stream's end leaves the
/// files of the new open alone.
#[test]
fn a_stream_held_past_close_keeps_no_file() {
    both(|| async {
        let f = Fixture::new().await;
        small_quota(&f.db);
        let s = f.session().await;
        let mut old = s.execute(SORTED, Parameters::new()).await.unwrap();
        old.next().await.unwrap().unwrap();
        assert!(
            !temporary_files(&f.path).is_empty(),
            "precondition: the sort spills"
        );
        f.db.close_with_timeout(ms(0)).await.unwrap();
        assert!(temporary_files(&f.path).is_empty());

        let db = f.reopen().await;
        small_quota(&db);
        let s2 = session(&db, OWNER).await;
        let mut new = s2.execute(SORTED, Parameters::new()).await.unwrap();
        new.next().await.unwrap().unwrap();
        let files = temporary_files(&f.path);
        assert!(!files.is_empty());
        let mut e = None;
        // The batch read before the close, then the error.
        while e.is_none() {
            e = old.next().await.map(|r| r.expect("no end")).err();
        }
        assert_eq!(e.unwrap().code(), "25N14");
        drop(old);
        assert!(temporary_files(&f.path) == files, "the new files changed");
        assert_eq!(drain(new).await.unwrap(), 99_999);
        db.close().await.unwrap();
    });
}

/// `close` stops the look-ups a request makes before its transaction, here
/// while the authoriser does not answer, and the opening of a session, which
/// asks it nothing; the transaction list does not show them. It waits for a
/// check of the integrity too.
#[test]
fn close_awaits_work_the_list_does_not_show() {
    both(|| async {
        for op in ["directory", "index", "explain"] {
            let f = Fixture::new().await;
            let s = f.session().await;
            f.auth.stuck.store(true, Ordering::SeqCst);
            let asked = f.auth.asked.load(Ordering::SeqCst);
            let run = tokio::spawn(async move {
                match op {
                    "directory" => s.create_directory("/d").await.map(drop),
                    "index" => s.drop_index(GRAPH, 1).await,
                    _ => s.explain(READ, Parameters::new()).await.map(drop),
                }
            });
            until("the authoriser is asked", || {
                f.auth.asked.load(Ordering::SeqCst) > asked
            })
            .await;
            assert_eq!(f.listed().await, 0, "{op}");
            let close = f.db.close_with_timeout(ms(100));
            within(ms(2000), "close", close).await.unwrap();
            let r = within(ms(1000), op, run).await.unwrap();
            assert_eq!(r.unwrap_err().code(), "25N14", "{op}");
            assert_eq!(f.after_reopen(READ).await, 0);
        }
        for home in [None, Some(GRAPH)] {
            let f = Fixture::new().await;
            let gate = gate_at(&f.db, Phase::OpeningSession);
            let db = f.db.clone();
            let run = tokio::spawn(async move { db.session(OWNER, None, home).await.map(drop) });
            gate.reached().await;
            // The probe's own session must not be held.
            *f.db.engine_handle().core().builds.hook.lock().unwrap() = None;
            let close = close_and_stop(&f).await;
            assert!(!close.is_finished(), "close did not wait");
            gate.open();
            let r = within(ms(1000), "session", run).await.unwrap();
            assert_eq!(r.unwrap_err().code(), "25N14", "{home:?}");
            within(ms(2000), "close", close).await.unwrap().unwrap();
            assert_eq!(f.after_reopen(READ).await, 0);
        }
        for round in 0..10 {
            let f = Fixture::new().await;
            let mut check = Box::pin(f.db.check_integrity());
            // Starts it. It may have ended already: it is short, and this
            // thread may lose its CPU meanwhile.
            let first =
                std::future::poll_fn(|cx| std::task::Poll::Ready(check.as_mut().poll(cx))).await;
            tokio::time::sleep(Duration::from_micros(200 * round)).await;
            f.db.close_with_timeout(ms(0)).await.unwrap();
            // Nothing of the check holds the database's files.
            let db = f.reopen().await;
            let checked = match first {
                // Before the close, so nothing stopped it.
                std::task::Poll::Ready(r) => Ok(r.unwrap()),
                std::task::Poll::Pending => check.await,
            };
            match checked {
                Ok(r) => assert!(r.is_ok(), "{:?}", r.problems),
                Err(e) => assert!(matches!(e.code(), "25N14" | "08N09"), "{e}"),
            }
            db.close().await.unwrap();
        }
    });
}

/// `close` stops a check of the integrity in each pass that follows the
/// page checks: the pass reads no further page, and none after it starts.
#[test]
fn close_stops_an_integrity_check_inside_each_pass() {
    both(|| async {
        for phase in [
            Phase::CheckingGraph,
            Phase::CheckingDegrees,
            Phase::CheckingIndexes,
            Phase::Recounting,
        ] {
            let f = Fixture::new().await;
            let s = f.session().await;
            rows(&s, "MATCH (a:A), (b:A) INSERT (a)-[:T]->(b)").await;
            let (gate, trace) = gate_and_trace(&f.db, phase);
            let db = f.db.clone();
            let check = tokio::spawn(async move { db.check_integrity().await });
            gate.reached().await;
            let close = close_and_stop(&f).await;
            assert!(!close.is_finished(), "{phase:?}: close did not wait");
            gate.open();
            let r = within(ms(1000), "the check", check).await.unwrap();
            assert_eq!(r.map(drop).unwrap_err().code(), "25N14", "{phase:?}");
            within(ms(2000), "close", close).await.unwrap().unwrap();
            // Nothing of the database checks later: a later phase would be
            // the check's.
            let checks = |p: &&Phase| {
                matches!(
                    p,
                    Phase::CheckingGraph
                        | Phase::CheckingDegrees
                        | Phase::CheckingIndexes
                        | Phase::Recounting
                )
            };
            let last = trace.lock().unwrap().iter().rfind(checks).copied();
            assert_eq!(last, Some(phase), "the check went on");
            assert_eq!(f.after_reopen(READ).await, 0);
        }
    });
}

// Values the application nests too deep (rmp #411).

fn nested(levels: usize) -> Value {
    let mut v = Value::Int(1);
    for _ in 0..levels {
        v = Value::List(Arc::from(vec![v]));
    }
    v
}

/// Far more levels than a test's stack holds frames for.
const DEEP: usize = 200_000;

/// Metadata is bounded as parameters are, and dropped without recursion.
#[test]
fn metadata_nested_too_deep_is_refused() {
    current(async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let with = |levels| TransactionOptions {
            metadata: param("m", nested(levels)),
            ..TransactionOptions::default()
        };
        for levels in [MAX_DEPTH + 1, DEEP] {
            let e = s.begin(with(levels)).await.map(drop).unwrap_err();
            assert_eq!(e.code(), "22N11", "{e}");
            assert!(e.message().contains("metadata m"), "{e}");
        }
        let t = s.begin(with(MAX_DEPTH)).await.unwrap();
        let listed = s.list_transactions().await.unwrap();
        assert!(listed[0].metadata.contains_key("m"));
        t.rollback().await.unwrap();
        f.db.close().await.unwrap();
    });
}

/// The future of each call that takes values, dropped before its first
/// poll, drops values of any depth.
#[test]
fn futures_never_polled_drop_deep_values() {
    current(async {
        let f = Fixture::new().await;
        let (s, ts) = (f.session().await, f.session().await);
        let t = ts.begin(TransactionOptions::default()).await.unwrap();
        let deep = || param("v", nested(DEEP));
        let gql = "RETURN $v AS v";
        drop(s.execute(gql, deep()));
        drop(s.explain(gql, deep()));
        drop(s.profile(gql, deep()));
        drop(s.run_algorithm("gds.pageRank.stream", deep()));
        drop(t.execute(gql, deep()));
        drop(t.run_algorithm("gds.pageRank.stream", deep()));
        drop(s.begin(TransactionOptions {
            metadata: deep(),
            ..TransactionOptions::default()
        }));
        let scope = ExportScope::Query {
            gql: gql.into(),
            parameters: deep(),
        };
        drop(s.export(scope, Format::JsonLines, f._dir.path(), &["x.jsonl"]));
        // Polled, each refuses them.
        assert_eq!(
            s.execute(gql, deep()).await.map(drop).unwrap_err().code(),
            "22N11"
        );
        assert_eq!(
            s.explain(gql, deep()).await.map(drop).unwrap_err().code(),
            "22N11"
        );
        t.rollback().await.unwrap();
        f.db.close().await.unwrap();
    });
}

// Panics inside the engine (rmp #407).

/// A storage whose next write to a spill file panics, once armed, and whose
/// reads of the import file `n.csv` are slow.
#[derive(Default)]
pub(super) struct TestStorage {
    armed: Arc<AtomicBool>,
    /// The slow reads so far.
    pub(super) reads: Arc<AtomicU64>,
}

struct TestFile {
    inner: Box<dyn StorageFile>,
    spill: bool,
    armed: Arc<AtomicBool>,
    slow: Option<Arc<AtomicU64>>,
}

/// How long one read of `n.csv` takes, of 64 KiB (`BUFFER`,
/// `src/ops/bulk/files.rs`).
const SLOW_READ: Duration = Duration::from_millis(300);

impl TestStorage {
    fn file(&self, path: &Path, inner: Box<dyn StorageFile>) -> Box<dyn StorageFile> {
        Box::new(TestFile {
            inner,
            spill: path.parent().is_some_and(|p| p.ends_with(TMP)),
            armed: self.armed.clone(),
            slow: path.ends_with("n.csv").then(|| self.reads.clone()),
        })
    }
}

impl Storage for TestStorage {
    fn open(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(self.file(path, no_flush().open(path)?))
    }

    fn create(&self, path: &Path) -> io::Result<Box<dyn StorageFile>> {
        Ok(self.file(path, no_flush().create(path)?))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        no_flush().remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        no_flush().rename(from, to)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        no_flush().list(dir)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        no_flush().create_dir(path)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        no_flush().sync_dir(dir)
    }

    fn try_lock(&self, path: &Path) -> io::Result<Box<dyn StorageLock>> {
        no_flush().try_lock(path)
    }

    fn available_space(&self, dir: &Path) -> io::Result<u64> {
        no_flush().available_space(dir)
    }
}

impl StorageFile for TestFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if let Some(reads) = &self.slow {
            std::thread::sleep(SLOW_READ);
            reads.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.read_at(buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        // Past the first write: the operator then holds a file with rows.
        assert!(
            !(self.spill && offset > 0 && self.armed.swap(false, Ordering::SeqCst)),
            "a test panic in a write of a spill file"
        );
        self.inner.write_at(buf, offset)
    }

    fn sync_data(&self) -> io::Result<()> {
        self.inner.sync_data()
    }

    fn set_len(&self, len: u64) -> io::Result<()> {
        self.inner.set_len(len)
    }

    fn len(&self) -> io::Result<u64> {
        self.inner.len()
    }

    fn reserve(&self, offset: u64, len: u64) -> io::Result<()> {
        self.inner.reserve(offset, len)
    }
}

/// A sink that panics, once armed, when a statement misses the plan cache:
/// inside the statement's compilation.
#[derive(Default)]
struct PanicSink(AtomicBool);

impl MetricsSink for PanicSink {
    fn counter(&self, name: &'static str, _: u64) {
        assert!(
            !(name == crate::obs::names::plan_cache::MISSES
                && self.0.swap(false, Ordering::SeqCst)),
            "a test panic while a statement is compiled"
        );
    }

    fn gauge(&self, _: &'static str, _: u64) {}

    fn histogram(&self, _: &'static str, _: u64) {}
}

/// After a panic while a statement is compiled, in a sort that holds
/// reservations and spill files, and in a parallel worker of an algorithm:
/// the locks, the memory, the temporary files and the session are free, no
/// transaction is listed, and nothing of the transaction is stored.
#[test]
fn a_panic_inside_the_engine_leaves_nothing_held() {
    both(|| async {
        let storage = TestStorage::default();
        let (spill, sink) = (storage.armed.clone(), Arc::new(PanicSink::default()));
        let f = Fixture::on(CAP, Arc::new(storage), Some(sink.clone())).await;
        small_quota(&f.db);
        let e = f.db.engine_handle();
        // The collector frees what earlier commits left at any time: paused,
        // so that only the statement changes the level.
        crate::tx::tests::pause_gc(&e);
        let mut updates = 0;
        for place in ["planner", "sort", "worker"] {
            if place == "worker" && crate::workers::cap(2) < 2 {
                continue; // One CPU: no worker but the caller.
            }
            for explicit in [false, true] {
                let what = format!("{place}, explicit {explicit}");
                let before = reserved(&e);
                let s = f.session().await;
                let t = if explicit {
                    let t = s.begin(TransactionOptions::default()).await.unwrap();
                    t.execute(UPDATE, Parameters::new()).await.unwrap();
                    Some(t)
                } else {
                    None
                };
                let armed: &AtomicBool = match place {
                    "planner" => &sink.0,
                    "sort" => &spill,
                    _ => &crate::workers::PANIC_ONE,
                };
                armed.store(true, Ordering::SeqCst);
                let compiled = format!("MATCH (n:A) RETURN n.v + {} AS v", u8::from(explicit));
                let gql = match place {
                    "planner" => compiled.as_str(),
                    "sort" => SORTED,
                    _ => "CALL gds.pageRank.stream()",
                };
                let err = error(&s, gql).await;
                assert_eq!(err.code(), "50N00", "{what}: {err}");
                assert!(!armed.load(Ordering::SeqCst), "{what}: no panic");
                assert_eq!(f.listed().await, 0, "{what}");
                if let Some(t) = t {
                    assert_eq!(t.commit().await.unwrap_err().code(), "25N05", "{what}");
                }
                assert_eq!(e.core().mvcc.locks.waiting(), 0);
                assert!(temporary_files(&f.path).is_empty(), "{what}");
                assert_eq!(reserved(&e), before, "{what}: memory is held");
                let other = f.session().await;
                within(ms(1000), "another update", rows(&other, UPDATE)).await;
                updates += 1;
                // The session goes on, with the statement that panicked too.
                assert_eq!(int(&s, READ).await, updates, "{what}");
                assert!(!rows(&s, gql).await.is_empty(), "{what}");
            }
        }
        drop(e);
        f.db.close().await.unwrap();
        assert_eq!(f.after_reopen(READ).await, updates);
    });
}
