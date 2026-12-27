//! How requests end when they are stopped, abandoned or overtaken by
//! `close`: rmp #388, #390, #391, #407 to #410, #413, #414, #419, #425,
//! #426 and #434 (FR-API-007 to FR-API-009, FR-DB-008, FR-OBS-003, FR-OBS-004,
//! TS-02, TS-15).
//!
//! A bound of 10 or 100 ms holds for the crate, not for a loaded test
//! machine, so a test with one repeats its steps and requires the bound of
//! the fastest round ([`fastest`]).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::*;

use crate::proc::{ReadContext, ReadProcedure, Rows, Signature, WriteContext, WriteProcedure};
use crate::sync::atomic::{AtomicBool, AtomicU64};
use crate::test_support::{WAIT_BOUND, graph_dir, wait_until};
use crate::{
    ConstraintKind, Entity, ExportScope, Format, ImportMode, ImportRequest, IndexKind, InputFile,
    Limits, ResultStream, Transaction, TransactionOptions,
};

mod background;
mod ends;
mod parsing;
mod paths;
mod rollback;

const UPDATE: &str = "MATCH (n:A) WHERE n.id = 1 SET n.v = n.v + 1";
const READ: &str = "MATCH (n:A) WHERE n.id = 1 RETURN n.v AS v";
const GRAPH: &str = "/public/lpg";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// An authoriser that allows everything, after `delay` milliseconds, or
/// never answers while `stuck`.
#[derive(Default)]
struct SlowAuth {
    delay: AtomicU64,
    stuck: AtomicBool,
    asked: AtomicU64,
}

impl Authoriser for SlowAuth {
    fn authorise<'a>(
        &'a self,
        _: &'a str,
        _: Action,
        _: &'a Object,
        _: &'a str,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.asked.fetch_add(1, Ordering::SeqCst);
            if self.stuck.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let d = self.delay.load(Ordering::SeqCst);
            if d > 0 {
                tokio::time::sleep(ms(d)).await;
            }
            true
        })
    }
}

/// Runs until the statement is stopped, counting its calls.
struct Spin(Arc<AtomicU64>);

impl ReadProcedure for Spin {
    fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + WAIT_BOUND;
        loop {
            cx.check()?;
            assert!(Instant::now() < deadline, "the statement was never stopped");
            std::thread::yield_now();
        }
    }
}

struct PanicRead;

impl ReadProcedure for PanicRead {
    fn call(&self, _: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        panic!("a test panic in a read procedure")
    }
}

struct PanicWrite;

impl WriteProcedure for PanicWrite {
    fn call(&self, cx: &mut WriteContext<'_>, _: &[Value]) -> Result<Rows, Error> {
        cx.execute(UPDATE, &Parameters::new())?;
        panic!("a test panic in a write procedure")
    }
}

/// A database with nodes `(:A {id, v: 0})`, `id` 0 to 9, and what the tests
/// watch it by.
struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
    db: Database,
    auth: Arc<SlowAuth>,
    /// Calls of the procedure `t.spin` so far.
    spins: Arc<AtomicU64>,
}

impl Fixture {
    async fn new() -> Fixture {
        Fixture::with_cap(CAP).await
    }

    /// With a cache of `cap` bytes.
    async fn with_cap(cap: u64) -> Fixture {
        Fixture::on(cap, no_flush(), None).await
    }

    /// With a cache of `cap` bytes, on `storage`, reporting to `sink`.
    async fn on(
        cap: u64,
        storage: Arc<dyn crate::storage::Storage>,
        sink: Option<Arc<dyn crate::obs::MetricsSink>>,
    ) -> Fixture {
        let dir = graph_dir();
        let path = dir.path().join("db");
        std::fs::create_dir(&path).unwrap();
        let auth = Arc::new(SlowAuth::default());
        let mut options = Options::new(auth.clone());
        if let Some(sink) = sink {
            options = options.with_metrics(sink);
        }
        let db = Database::create(&path, storage, cap, OWNER, options)
            .await
            .unwrap();
        let spins = Arc::new(AtomicU64::new(0));
        let sig = |n: &str| Signature::new(n, vec![], &["x"]);
        db.register_procedure(sig("t.spin"), Arc::new(Spin(spins.clone())))
            .unwrap();
        db.register_procedure(sig("t.panic"), Arc::new(PanicRead))
            .unwrap();
        db.register_write_procedure(sig("t.panic_write"), Arc::new(PanicWrite))
            .unwrap();
        let s = session(&db, OWNER).await;
        rows(
            &s,
            "FOR i IN [0,1,2,3,4,5,6,7,8,9] INSERT (:A {id: i, v: 0})",
        )
        .await;
        Fixture {
            path,
            _dir: dir,
            db,
            auth,
            spins,
        }
    }

    async fn session(&self) -> Session {
        session(&self.db, OWNER).await
    }

    /// The transactions listed.
    async fn listed(&self) -> usize {
        self.session()
            .await
            .list_transactions()
            .await
            .unwrap()
            .len()
    }

    /// Waits until no transaction is listed, at most `d`.
    async fn none_listed_within(&self, d: Duration) {
        let s = self.session().await;
        let t0 = Instant::now();
        loop {
            let left = s.list_transactions().await.unwrap();
            if left.is_empty() {
                return;
            }
            assert!(t0.elapsed() < d, "still listed after {d:?}: {left:?}");
            tokio::time::sleep(ms(1)).await;
        }
    }

    /// Waits until `n` lock requests wait.
    async fn waiting(&self, n: usize) {
        let e = self.db.engine_handle();
        let t0 = Instant::now();
        while e.core().mvcc.locks.waiting() < n {
            assert!(t0.elapsed() < WAIT_BOUND, "no {n} lock requests wait");
            tokio::time::sleep(ms(1)).await;
        }
    }

    /// Waits until `t.spin` was called `n` times.
    async fn spinning(&self, n: u64) {
        let t0 = Instant::now();
        while self.spins.load(Ordering::SeqCst) < n {
            assert!(t0.elapsed() < WAIT_BOUND, "the procedure never ran");
            tokio::time::sleep(ms(1)).await;
        }
    }

    /// A session whose transaction holds the X lock of node 1.
    async fn holder(&self) -> (Session, Transaction) {
        let s = self.session().await;
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        t.execute(UPDATE, Parameters::new()).await.unwrap();
        (s, t)
    }

    async fn reopen(&self) -> Database {
        Database::open(
            &self.path,
            no_flush(),
            CAP,
            Options::new(Arc::new(SlowAuth::default())),
        )
        .await
        .expect("the database reopens at once")
    }

    /// Reopens the database at once, checks its integrity and returns the
    /// value of `gql`.
    async fn after_reopen(&self, gql: &str) -> i64 {
        let db = self.reopen().await;
        let r = db.check_integrity().await.unwrap();
        assert!(r.is_ok(), "{:?}", r.problems);
        let v = int(&session(&db, OWNER).await, gql).await;
        db.close().await.unwrap();
        v
    }
}

async fn drain(mut st: ResultStream) -> Result<usize, Error> {
    let mut n = 0;
    while st.next().await?.is_some() {
        n += 1;
    }
    Ok(n)
}

/// Runs `gql` to its end in a task; the outcome and when it came.
fn spawn(s: &Session, gql: &'static str) -> tokio::task::JoinHandle<(Result<(), Error>, Instant)> {
    let s = s.clone();
    tokio::spawn(async move {
        let r = rows_with(&s, gql, Parameters::new()).await.map(drop);
        (r, Instant::now())
    })
}

/// `f`, failing the test if it takes longer than `d`.
async fn within<T>(d: Duration, what: &str, f: impl Future<Output = T>) -> T {
    let t0 = Instant::now();
    let r = tokio::time::timeout(WAIT_BOUND, f)
        .await
        .unwrap_or_else(|_| panic!("{what} never ended"));
    let took = t0.elapsed();
    assert!(took <= d, "{what} took {took:?}, more than {d:?}");
    r
}

/// Requires the fastest of up to ten rounds of `f` to take at most
/// `bound` (module documentation).
async fn fastest<Fut: Future<Output = Duration>>(bound: Duration, what: &str, f: impl Fn() -> Fut) {
    let mut best = Duration::MAX;
    for _ in 0..10 {
        best = best.min(f().await);
        if best <= bound {
            return;
        }
    }
    panic!("{what}: {best:?} at best, more than {bound:?}");
}

/// Polls `f` once.
fn poll_once<F: Future>(f: std::pin::Pin<&mut F>) -> bool {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    f.poll(&mut cx).is_ready()
}

/// Makes a request until the session is free; whether it was busy at first.
async fn until_free(s: &Session) -> bool {
    let mut busy = false;
    let t0 = Instant::now();
    loop {
        match rows_with(s, READ, Parameters::new()).await {
            Err(e) if e.code() == "25N03" => busy = true,
            _ => return busy,
        }
        assert!(t0.elapsed() < WAIT_BOUND, "the session stays busy");
        tokio::time::sleep(ms(1)).await;
    }
}

// rmp #407.

/// After a panic in a procedure, in an operator or in the planner, in an
/// explicit transaction and in an auto-commit one: no transaction is
/// listed, another session updates the same node at once, and nothing the
/// failed statement or its transaction wrote is stored.
#[test]
fn a_panic_ends_the_transaction_of_its_statement() {
    both(|| async {
        let f = Fixture::new().await;
        // Over the planner's limit of 64 pattern nodes, which panicked at
        // `2bf311e`; whatever it returns, nothing may be left behind.
        let hops = format!("MATCH (a){} RETURN count(*) AS c", "-[:K]->()".repeat(70));
        let mut updates = 0;
        for (gql, code) in [
            ("CALL t.panic_write()", Some("50N00")),
            ("CALL t.panic()", Some("50N00")),
            (hops.as_str(), None),
        ] {
            for explicit in [false, true] {
                let s = f.session().await;
                if explicit {
                    let t = s.begin(TransactionOptions::default()).await.unwrap();
                    t.execute(UPDATE, Parameters::new()).await.unwrap();
                    let r = match t.execute(gql, Parameters::new()).await {
                        Ok(st) => drain(st).await,
                        Err(e) => Err(e),
                    };
                    if let Some(c) = code {
                        assert_eq!(r.unwrap_err().code(), c);
                        assert_eq!(f.listed().await, 0, "{gql}");
                        let e = t.commit().await.unwrap_err();
                        assert_eq!(e.code(), "25N05", "{gql}");
                    } else {
                        t.rollback().await.unwrap();
                    }
                } else {
                    let r = rows_with(&s, gql, Parameters::new()).await;
                    if let Some(c) = code {
                        assert_eq!(r.unwrap_err().code(), c);
                    }
                }
                assert_eq!(f.listed().await, 0, "{gql}, explicit {explicit}");
                let other = f.session().await;
                within(ms(1000), "another session's update", rows(&other, UPDATE)).await;
                updates += 1;
                assert_eq!(int(&other, READ).await, updates, "{gql}");
                // The session itself goes on.
                assert_eq!(int(&s, READ).await, updates);
            }
        }
        f.db.close().await.unwrap();
    });
}

/// 100 `execute` futures dropped while the authoriser is asked, which takes
/// 300 ms, leave no active transaction.
#[test]
fn execute_futures_dropped_while_opening_leave_no_transaction() {
    both(|| async {
        let f = Fixture::new().await;
        f.auth.delay.store(300, Ordering::SeqCst);
        let mut opening = Vec::new();
        for _ in 0..100 {
            let s = f.session().await;
            opening.push(tokio::spawn(async move {
                let _ = s.execute(READ, Parameters::new()).await;
            }));
        }
        let asked = f.auth.asked.load(Ordering::SeqCst);
        let t0 = Instant::now();
        while f.auth.asked.load(Ordering::SeqCst) < asked.max(1) {
            assert!(t0.elapsed() < WAIT_BOUND);
            tokio::time::sleep(ms(1)).await;
        }
        for o in &opening {
            o.abort();
        }
        for o in opening {
            let _ = o.await;
        }
        f.none_listed_within(ms(1000)).await;
        f.auth.delay.store(0, Ordering::SeqCst);
        within(ms(1000), "close", f.db.close()).await.unwrap();
    });
}

// rmp #408 and #388.

/// A statement that waits for a lock ends with 25N14 within 100 ms of its
/// time limit, of `cancel` and of `terminate_transaction`; its transaction
/// changes nothing and the holder goes on.
#[test]
fn a_lock_wait_ends_when_its_transaction_is_stopped() {
    both(|| async {
        let f = Fixture::new().await;
        for how in ["timed out", "cancelled", "terminated"] {
            let f = &f;
            fastest(ms(100), how, || async move {
                let (_hs, holder) = f.holder().await;
                let s = f.session().await;
                let limit = ms(200);
                if how == "timed out" {
                    s.set_limits(Limits {
                        time: Some(limit),
                        ..Limits::default()
                    });
                }
                let mut due = Instant::now() + limit;
                // It writes the other nodes first, or waits first: neither
                // may be seen.
                let run = spawn(&s, "MATCH (n:A) SET n.v = 100");
                f.waiting(1).await;
                match how {
                    "cancelled" => {
                        due = Instant::now();
                        assert!(s.cancel(), "a running auto-commit statement is cancelled");
                    }
                    "terminated" => {
                        let l = f.session().await;
                        let ids = l.list_transactions().await.unwrap();
                        let id = ids.iter().map(|t| t.id).max().unwrap();
                        due = Instant::now();
                        assert!(l.terminate_transaction(id).await.unwrap());
                    }
                    _ => {}
                }
                let (r, at) = tokio::time::timeout(WAIT_BOUND, run)
                    .await
                    .expect("the waiter ends")
                    .unwrap();
                let e = r.unwrap_err();
                assert_eq!(e.code(), "25N14");
                assert!(e.message().contains(how), "{}", e.message());
                assert_eq!(f.listed().await, 1, "only the holder is left");
                // The session takes the next request.
                assert_eq!(int(&s, "MATCH (n:A) RETURN sum(n.v) AS v").await, 0);
                holder.rollback().await.unwrap();
                at.saturating_duration_since(due)
            })
            .await;
        }
        f.db.close().await.unwrap();
    });
}

/// `cancel` stops an auto-commit statement while its stream is pulled; the
/// statement fails with 25N14 and the session accepts a new request.
#[test]
fn cancel_stops_an_auto_commit_statement_while_its_stream_is_pulled() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let mut st = s.execute("CALL t.spin()", Parameters::new()).await.unwrap();
        let pull = tokio::spawn(async move {
            let r = st.next().await;
            (r, st)
        });
        f.spinning(1).await;
        assert!(s.cancel());
        let (r, st) = within(ms(1000), "the pull", pull).await.unwrap();
        assert_eq!(r.unwrap_err().code(), "25N14");
        assert_eq!(int(&s, READ).await, 0);
        drop(st);
        // Between two pulls: its locks are free at once.
        let st = s.execute(READ, Parameters::new()).await.unwrap();
        assert!(s.cancel());
        assert_eq!(drain(st).await.unwrap_err().code(), "25N14");
        assert_eq!(f.listed().await, 0);
        assert!(!s.cancel(), "nothing runs");
        f.db.close().await.unwrap();
    });
}

/// Dropping the runtime with a statement that waits for a lock returns, and
/// its transaction ends.
#[test]
fn dropping_a_runtime_with_a_waiting_statement_returns() {
    let rt = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .unwrap()
    };
    let (outer, inner) = (rt(), rt());
    let f = outer.block_on(Fixture::new());
    let (_hs, holder) = outer.block_on(f.holder());
    let s = outer.block_on(f.session());
    inner.spawn(async move { rows_with(&s, UPDATE, Parameters::new()).await });
    outer.block_on(f.waiting(1));
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        drop(inner);
        tx.send(()).unwrap();
    });
    rx.recv_timeout(WAIT_BOUND)
        .expect("the drop of the runtime returns");
    t.join().unwrap();
    outer.block_on(async {
        holder.commit().await.unwrap();
        f.none_listed_within(ms(1000)).await;
        assert_eq!(int(&f.session().await, READ).await, 1);
        f.db.close().await.unwrap();
    });
}

// rmp #409 and #390.

/// Dropping the future of `execute` or `next`, then the stream, the
/// transaction handle and the session, returns within 10 ms while a read
/// runs and while a statement waits for a lock; the transaction leaves the
/// list within 1 s, its locks and memory released.
#[test]
fn drops_never_wait_for_a_running_statement() {
    both(|| async {
        let f = Fixture::new().await;
        for (what, gql) in [("a read", "CALL t.spin()"), ("a lock wait", UPDATE)] {
            for explicit in [false, true] {
                let f = &f;
                fastest(ms(10), what, || async move {
                    let (_hs, holder) = f.holder().await;
                    let spins = f.spins.load(Ordering::SeqCst);
                    let s = f.session().await;
                    let t = if explicit {
                        let t = s.begin(TransactionOptions::default()).await.unwrap();
                        t.execute("MATCH (n:A) WHERE n.id = 2 SET n.v = 5", Parameters::new())
                            .await
                            .unwrap();
                        Some(t)
                    } else {
                        None
                    };
                    let mut stream = None;
                    let mut run = Box::pin(async {
                        let st = match &t {
                            Some(t) => t.execute(gql, Parameters::new()).await,
                            None => s.execute(gql, Parameters::new()).await,
                        };
                        let st = stream.insert(st.unwrap());
                        let _ = st.next().await;
                    });
                    let mut runs = Box::pin(async {
                        if gql == UPDATE {
                            f.waiting(1).await;
                        } else {
                            f.spinning(spins + 1).await;
                        }
                    });
                    std::future::poll_fn(|cx| {
                        assert!(run.as_mut().poll(cx).is_pending(), "{gql} ended by itself");
                        runs.as_mut().poll(cx)
                    })
                    .await;
                    let t0 = Instant::now();
                    drop(run);
                    drop(stream);
                    drop(t);
                    drop(s);
                    let took = t0.elapsed();
                    holder.rollback().await.unwrap();
                    f.none_listed_within(ms(1000)).await;
                    // Node 2 is not locked and not changed.
                    let other = f.session().await;
                    let gql = "MATCH (n:A) WHERE n.id = 2 SET n.v = n.v + 0";
                    within(ms(1000), "another update", rows(&other, gql)).await;
                    assert_eq!(int(&other, "MATCH (n:A) RETURN sum(n.v) AS v").await, 0);
                    took
                })
                .await;
            }
        }
        f.db.close().await.unwrap();
    });
}

/// The memory of a statement that waits for a lock is released within 1 s
/// after its future was dropped: `execute`, which runs a statement without
/// columns, and `next`, which pulls the others.
#[test]
fn a_dropped_execute_or_next_releases_its_memory() {
    both(|| async {
        let f = Fixture::new().await;
        let (_hs, holder) = f.holder().await;
        let e = f.db.engine_handle();
        // The collector frees what earlier commits left at any time: paused,
        // so that only the statements change the level.
        crate::tx::tests::pause_gc(&e);
        let before = ends::reserved(&e);
        let returning = format!("{UPDATE} RETURN n.v AS v");
        for next in [false, true] {
            for explicit in [false, true] {
                let what = format!("next {next}, explicit {explicit}");
                let s = f.session().await;
                if explicit {
                    let gql = "MATCH (n:A) WHERE n.id = 2 SET n.v = 5";
                    rows(&s, &format!("START TRANSACTION {gql}")).await;
                }
                if next {
                    let mut st = s.execute(&returning, Parameters::new()).await.unwrap();
                    let mut pull = Box::pin(st.next());
                    assert!(!poll_once(pull.as_mut()), "{what}");
                    f.waiting(1).await;
                    assert!(ends::reserved(&e) > before, "{what}: it holds no memory");
                    drop(pull);
                    drop(st);
                } else {
                    let mut run = Box::pin(s.execute(UPDATE, Parameters::new()));
                    let t0 = Instant::now();
                    while e.core().mvcc.locks.waiting() == 0 {
                        assert!(t0.elapsed() < WAIT_BOUND, "{what}: it does not wait");
                        assert!(!poll_once(run.as_mut()), "{what}: it ended by itself");
                        tokio::time::sleep(ms(1)).await;
                    }
                    assert!(ends::reserved(&e) > before, "{what}: it holds no memory");
                    drop(run);
                }
                let released =
                    ends::until("the memory is released", || ends::reserved(&e) == before);
                within(ms(1000), &what, released).await;
                assert_eq!(e.core().mvcc.locks.waiting(), 0, "{what}");
            }
        }
        holder.rollback().await.unwrap();
        drop(e);
        f.db.close().await.unwrap();
        assert_eq!(f.after_reopen("MATCH (n:A) RETURN sum(n.v) AS v").await, 0);
    });
}

/// After a dropped `next()` the stream reports the cancel, and the
/// session's transaction refuses requests until it is rolled back.
#[test]
fn a_stream_whose_pull_was_dropped_returns_the_cancel() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        let mut st = t.execute("CALL t.spin()", Parameters::new()).await.unwrap();
        assert!(tokio::time::timeout(ms(20), st.next()).await.is_err());
        assert_eq!(st.next().await.unwrap_err().code(), "25N14");
        drop(st);
        f.none_listed_within(ms(1000)).await;
        until_free(&s).await;
        assert_eq!(error(&s, READ).await.code(), "25N14");
        t.rollback().await.unwrap();
        assert_eq!(int(&s, READ).await, 0);
        f.db.close().await.unwrap();
    });
}

// rmp #410.

/// With 1, 2 and 4 blocking threads in the application's runtime, and up to
/// 1 000 sessions waiting for the holder's lock, each of the holder's
/// rollback, its commit and `close` completes.
#[test]
fn waiting_sessions_leave_a_thread_for_the_holder() {
    for (blocking, sessions) in [(1, 50), (2, 50), (4, 1000)] {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(blocking)
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            // A waiting update keeps the 128 KiB its operator reserved
            // (`CHUNK`, src/query/exec/mod.rs), so 1 000 do not fit `CAP`.
            let cap = CAP.max(sessions as u64 * (256 << 10));
            let f = Fixture::with_cap(cap).await;
            for end in ["rollback", "commit", "close"] {
                let n = sessions;
                let (_hs, holder) = f.holder().await;
                let mut waiters = Vec::new();
                for _ in 0..n {
                    waiters.push(spawn(&f.session().await, UPDATE));
                }
                let t0 = Instant::now();
                while f.db.engine_handle().core().mvcc.locks.waiting() < n {
                    if let Some(i) = waiters.iter().position(|w| w.is_finished()) {
                        let (r, _) = waiters.swap_remove(i).await.unwrap();
                        panic!("{end}: a session ended instead of waiting: {r:?}");
                    }
                    assert!(t0.elapsed() < WAIT_BOUND, "{end}: no {n} requests wait");
                    tokio::time::sleep(ms(1)).await;
                }
                match end {
                    "rollback" => within(WAIT_BOUND, end, holder.rollback()).await.unwrap(),
                    "commit" => within(WAIT_BOUND, end, holder.commit()).await.unwrap(),
                    _ => within(ms(5000), end, f.db.close_with_timeout(ms(0)))
                        .await
                        .unwrap(),
                }
                for w in waiters {
                    let (r, _) = within(WAIT_BOUND, "a waiter", w).await.unwrap();
                    match r {
                        Ok(()) => assert_ne!(end, "close"),
                        Err(e) if end == "close" => assert_eq!(e.code(), "25N14"),
                        // The version it read is no longer the latest.
                        Err(e) => assert_eq!(e.code(), "25N11"),
                    }
                }
            }
        });
        // Returns: no thread of the runtime is held.
        drop(rt);
    }
}

/// One query export with one blocking thread, and four with four, complete.
#[test]
fn query_exports_complete_with_as_many_blocking_threads() {
    for n in [1, 4] {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(n)
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let f = Fixture::new().await;
            let out = f._dir.path().join("out");
            std::fs::create_dir(&out).unwrap();
            let mut runs = Vec::new();
            for i in 0..n {
                let (s, out) = (f.session().await, out.clone());
                runs.push(tokio::spawn(async move {
                    let scope = ExportScope::Query {
                        gql: "MATCH (a:A), (b:A), (c:A), (d:A) RETURN a.id AS i, b.id AS j".into(),
                        parameters: Parameters::new(),
                    };
                    let name = format!("r{i}.csv");
                    s.export(scope, Format::Csv, &out, &[&name]).await
                }));
            }
            for r in runs {
                let s = within(WAIT_BOUND, "an export", r).await.unwrap().unwrap();
                assert_eq!(s.rows, 10_000);
            }
            f.db.close().await.unwrap();
        });
    }
}

// rmp #391 and #413.

/// Writes a CSV node file of `n` nodes into `dir`.
fn nodes_csv(dir: &Path, n: usize) {
    use std::fmt::Write;
    std::fs::create_dir_all(dir).unwrap();
    let mut t = String::from("id:ID,v:long\n");
    for i in 0..n {
        writeln!(t, "n{i},{i}").unwrap();
    }
    std::fs::write(dir.join("n.csv"), t).unwrap();
}

fn import_of(dir: &Path, graph: &str, mode: ImportMode, report: &str) -> ImportRequest {
    let mut file = InputFile::new("n.csv");
    file.labels = vec!["B".into()];
    let mut r = ImportRequest::csv(graph, dir, vec![file], vec![], report);
    r.mode = mode;
    r
}

const IMPORTED: usize = 60_000;

/// An import stops at its session's time limit, at `cancel` and at a
/// termination with 25N14 and adds nothing; while it runs the transaction
/// list shows it with its principal.
#[test]
fn an_import_is_listed_and_stops() {
    current(async {
        let f = Fixture::new().await;
        let input = f._dir.path().join("in");
        nodes_csv(&input, IMPORTED);
        let s = f.session().await;
        let mut round = 0;
        for mode in [ImportMode::FastLoad, ImportMode::Transactional] {
            for how in ["timed out", "cancelled", "terminated"] {
                rows(&s, "CREATE GRAPH /public/g ANY").await;
                round += 1;
                let limits = Limits {
                    time: (how == "timed out").then_some(ms(50)),
                    ..Limits::default()
                };
                s.set_limits(limits);
                let req = import_of(&input, "/public/g", mode, &format!("rep{round}"));
                let s2 = s.clone();
                let run = tokio::spawn(async move { s2.import(req).await });
                let l = session(&f.db, "other").await;
                if how != "timed out" {
                    let t0 = Instant::now();
                    let t = loop {
                        let s = f.session().await;
                        if let Some(t) = s.list_transactions().await.unwrap().pop() {
                            break t;
                        }
                        assert!(t0.elapsed() < WAIT_BOUND, "the import is not listed");
                        tokio::time::sleep(ms(1)).await;
                    };
                    assert_eq!(t.principal, OWNER);
                    assert_eq!(t.status, "Running");
                    if how == "cancelled" {
                        assert!(s.cancel());
                    } else {
                        assert!(l.terminate_transaction(t.id).await.unwrap());
                    }
                }
                let r = within(ms(1500), "the import", run).await.unwrap();
                let e = r.expect_err("the import was stopped");
                assert_eq!(e.code(), "25N14", "{mode:?} {how}: {}", e.message());
                assert!(e.message().contains(how), "{}", e.message());
                s.set_limits(Limits::default());
                assert_eq!(f.listed().await, 0);
                assert_eq!(
                    int(&s, "USE /public/g MATCH (n) RETURN count(*) AS c").await,
                    0
                );
                rows(&s, "DROP GRAPH /public/g").await;
            }
        }
        // Not stopped, the same import succeeds.
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        let req = import_of(&input, "/public/g", ImportMode::FastLoad, "last");
        assert_eq!(s.import(req).await.unwrap().nodes, IMPORTED as u64);
        f.db.close().await.unwrap();
    });
}

/// An operation that runs in transactions of its own.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Operation {
    FastLoad,
    Transactional,
    Constraint,
}

impl Operation {
    async fn run(self, s: Session, input: PathBuf) -> Result<(), Error> {
        match self {
            Operation::Constraint => s
                .create_constraint(GRAPH, ConstraintKind::Unique, Entity::Node, "B", &["v"])
                .await
                .map(drop),
            _ => {
                let mode = if self == Operation::FastLoad {
                    ImportMode::FastLoad
                } else {
                    ImportMode::Transactional
                };
                s.import(import_of(&input, "/public/g", mode, "rep"))
                    .await
                    .map(drop)
            }
        }
    }
}

/// Closes a database with `timeout` while `op` runs, or waits for a lock
/// with `blocked`: the pending call returns within 1 s of the close, and
/// the database reopens at once, intact, as `op` reported it.
async fn close_during(op: Operation, timeout: Duration, blocked: bool) {
    let what = format!("{op:?}, {timeout:?}, blocked {blocked}");
    let f = Fixture::new().await;
    let input = f._dir.path().join("in");
    nodes_csv(&input, IMPORTED);
    let s = f.session().await;
    rows(&s, "CREATE GRAPH /public/g ANY").await;
    if op == Operation::Constraint {
        s.import(import_of(&input, GRAPH, ImportMode::Transactional, "seed"))
            .await
            .unwrap();
    }
    // An uncommitted DROP GRAPH holds the graph.
    let hs = f.session().await;
    let holder = hs.begin(TransactionOptions::default()).await.unwrap();
    if blocked {
        let gql = if op == Operation::Constraint {
            "DROP GRAPH /public/lpg"
        } else {
            "DROP GRAPH /public/g"
        };
        holder.execute(gql, Parameters::new()).await.unwrap();
    } else {
        holder.rollback().await.unwrap();
    }
    let run = tokio::spawn(op.run(s, input));
    if blocked {
        f.waiting(1).await;
    } else {
        // Anywhere in its work.
        tokio::time::sleep(ms(60)).await;
    }
    let t0 = Instant::now();
    f.db.close_with_timeout(timeout).await.unwrap();
    let closed = Instant::now();
    assert!(
        closed - t0 < timeout + ms(1500),
        "{what}: {:?}",
        closed - t0
    );
    let r = within(ms(1000), &what, run).await.unwrap();
    if blocked {
        assert_eq!(r.as_ref().unwrap_err().code(), "25N14", "{what}");
    }
    let n = i64::try_from(IMPORTED).unwrap();
    if op == Operation::Constraint {
        assert_eq!(
            f.after_reopen("MATCH (n:B) RETURN count(*) AS c").await,
            n,
            "{what}"
        );
        let db = f.reopen().await;
        let s = session(&db, OWNER).await;
        let taken = rows_with(&s, "INSERT (:B {v: 1})", Parameters::new()).await;
        assert_eq!(taken.is_err(), r.is_ok(), "{what}: {taken:?}");
        db.close().await.unwrap();
    } else {
        let got = f
            .after_reopen("USE /public/g MATCH (n) RETURN count(*) AS c")
            .await;
        assert_eq!(got, if r.is_ok() { n } else { 0 }, "{what}");
    }
}

#[test]
fn close_with_no_timeout_stops_and_awaits_a_running_operation() {
    for op in [
        Operation::FastLoad,
        Operation::Transactional,
        Operation::Constraint,
    ] {
        both(|| close_during(op, ms(0), false));
        current(close_during(op, ms(0), true));
    }
}

#[test]
fn close_after_five_seconds_stops_and_awaits_an_operation() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let mut runs = Vec::new();
            for (op, blocked) in [
                (Operation::FastLoad, true),
                (Operation::Transactional, true),
                (Operation::Constraint, true),
                // Ends by itself while `close` waits.
                (Operation::Constraint, false),
            ] {
                runs.push(tokio::spawn(close_during(op, ms(5000), blocked)));
            }
            for r in runs {
                r.await.unwrap();
            }
        });
}

/// An import whose input keeps it at work far longer: `close` stops it at
/// the end of its five seconds, not before, and nothing of it is stored.
#[test]
fn close_after_five_seconds_stops_an_import_at_work() {
    async fn import_at_work(mode: ImportMode) {
        let storage = ends::TestStorage::default();
        let reads = storage.reads.clone();
        let f = Fixture::on(CAP, Arc::new(storage), None).await;
        let input = f._dir.path().join("in");
        // Read in 64 KiB steps of 300 ms: over 12 s.
        nodes_csv(&input, 250_000);
        let size = std::fs::metadata(input.join("n.csv")).unwrap().len();
        assert!(size / (64 << 10) > 40, "the input is too small: {size}");
        let s = f.session().await;
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        let run = tokio::spawn(async move {
            let r = s.import(import_of(&input, "/public/g", mode, "rep")).await;
            r.map(drop)
        });
        ends::until("the import reads", || reads.load(Ordering::SeqCst) > 0).await;
        let t0 = Instant::now();
        let db = f.db.clone();
        let close = tokio::spawn(async move { db.close_with_timeout(ms(5000)).await });
        tokio::time::sleep(ms(4000)).await;
        assert!(!run.is_finished(), "{mode:?}: stopped before the timeout");
        let read = reads.load(Ordering::SeqCst);
        let r = run.await.unwrap();
        let took = t0.elapsed();
        assert_eq!(r.unwrap_err().code(), "25N14", "{mode:?}");
        assert!(took >= ms(5000), "{mode:?}: stopped after {took:?}");
        assert!(took <= ms(6000), "{mode:?}: stopped after {took:?}");
        assert!(reads.load(Ordering::SeqCst) > read, "{mode:?}: it was idle");
        within(ms(1000), "close", close).await.unwrap().unwrap();
        let gql = "USE /public/g MATCH (n) RETURN count(*) AS c";
        assert_eq!(f.after_reopen(gql).await, 0, "{mode:?}");
    }
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let fast = tokio::spawn(import_at_work(ImportMode::FastLoad));
            let transactional = tokio::spawn(import_at_work(ImportMode::Transactional));
            fast.await.unwrap();
            transactional.await.unwrap();
        });
}

// rmp #414 and #419.

/// `close` ends although a transaction waits for a lock that a younger one
/// holds, and although an authoriser never answers.
#[test]
fn close_ends_whatever_the_statements_wait_for() {
    both(|| async {
        let f = Fixture::new().await;
        let ws = f.session().await;
        let older = ws.begin(TransactionOptions::default()).await.unwrap();
        older.execute(READ, Parameters::new()).await.unwrap();
        let (_hs, _younger) = f.holder().await;
        let run = tokio::spawn(async move {
            let r = older.execute(UPDATE, Parameters::new()).await;
            r.map(drop)
        });
        f.waiting(1).await;
        within(ms(2000), "close", f.db.close_with_timeout(ms(1000)))
            .await
            .unwrap();
        let r = within(ms(1000), "the waiter", run).await.unwrap();
        assert_eq!(r.unwrap_err().code(), "25N14");
        assert_eq!(f.after_reopen(READ).await, 0);

        let f = Fixture::new().await;
        f.auth.stuck.store(true, Ordering::SeqCst);
        let asked = f.auth.asked.load(Ordering::SeqCst);
        let run = spawn(&f.session().await, UPDATE);
        let t0 = Instant::now();
        while f.auth.asked.load(Ordering::SeqCst) == asked {
            assert!(t0.elapsed() < WAIT_BOUND);
            tokio::time::sleep(ms(1)).await;
        }
        within(ms(2000), "close", f.db.close_with_timeout(ms(1000)))
            .await
            .unwrap();
        let (r, _) = within(ms(1000), "the statement", run).await.unwrap();
        assert_eq!(r.unwrap_err().code(), "25N14");
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

/// A statement whose authoriser does not answer fails with 25N14 at its
/// time limit.
#[test]
fn a_time_limit_ends_the_wait_for_the_authoriser() {
    both(|| async {
        let f = Fixture::new().await;
        f.auth.stuck.store(true, Ordering::SeqCst);
        let s = f.session().await;
        s.set_limits(Limits {
            time: Some(ms(200)),
            ..Limits::default()
        });
        let t0 = Instant::now();
        let e = within(ms(1200), "the statement", error(&s, READ)).await;
        assert!(t0.elapsed() >= ms(200));
        assert_eq!(e.code(), "25N14");
        assert!(e.message().contains("timed out"));
        f.db.close().await.unwrap();
    });
}

/// FR-DB-008: while `close` waits, a session with an active transaction
/// goes on and commits, and `close` then returns; everything new fails
/// with 08N09, and after `close` everything does.
#[test]
fn a_transaction_commits_while_close_waits_for_it() {
    both(|| async {
        let f = Fixture::new().await;
        let (hs, t) = f.holder().await;
        let idle = f.session().await;
        let db = f.db.clone();
        let close = tokio::spawn(async move { db.close_with_timeout(WAIT_BOUND).await });
        let t0 = Instant::now();
        while f.db.session(OWNER, None, None).await.is_ok() {
            assert!(t0.elapsed() < WAIT_BOUND);
            tokio::time::sleep(ms(1)).await;
        }
        let closed = |r: Result<(), Error>| assert_eq!(r.unwrap_err().code(), "08N09");
        closed(idle.begin(TransactionOptions::default()).await.map(drop));
        closed(idle.execute(READ, Parameters::new()).await.map(drop));
        closed(
            idle.create_index(GRAPH, IndexKind::Range, Entity::Node, "A", &["id"])
                .await
                .map(drop),
        );
        closed(f.db.close().await);
        // The transaction goes on: a read, a write and its commit.
        assert_eq!(int(&hs, READ).await, 1);
        t.execute(UPDATE, Parameters::new()).await.unwrap();
        assert!(!close.is_finished());
        t.commit().await.unwrap();
        within(ms(1000), "close", close).await.unwrap().unwrap();
        for s in [&hs, &idle] {
            closed(s.begin(TransactionOptions::default()).await.map(drop));
            closed(s.execute(READ, Parameters::new()).await.map(drop));
            closed(s.list_transactions().await.map(drop));
        }
        assert_eq!(f.after_reopen(READ).await, 2);
    });
}

// rmp #425.

/// A dropped `commit` goes on, and the session is busy until it ends; a
/// dropped `rollback` too.
#[test]
fn a_dropped_commit_or_rollback_goes_on() {
    both(|| async {
        let f = Fixture::new().await;
        let (s, t) = f.holder().await;
        let e = f.db.engine_handle();
        {
            // The commit cannot apply while the test holds the latch.
            let store = e.store();
            let latch = store.lock();
            let mut c = Box::pin(t.commit());
            assert!(!poll_once(c.as_mut()));
            drop(c);
            assert_eq!(error(&s, READ).await.code(), "25N03");
            drop(latch);
        }
        assert_eq!(rows(&f.session().await, "RETURN 1 AS x").await.len(), 1);
        until_free(&s).await;
        assert_eq!(int(&s, READ).await, 1, "the commit went on");
        assert_eq!(f.listed().await, 0);

        let t = s.begin(TransactionOptions::default()).await.unwrap();
        t.execute(UPDATE, Parameters::new()).await.unwrap();
        let mut r = Box::pin(t.rollback());
        if !poll_once(r.as_mut()) {
            drop(r);
        }
        until_free(&s).await;
        f.none_listed_within(ms(1000)).await;
        assert_eq!(int(&s, READ).await, 1);
        // Never polled, `commit` does nothing: the transaction is active.
        let t = s.begin(TransactionOptions::default()).await.unwrap();
        drop(t.commit());
        assert_eq!(f.listed().await, 1);
        rows(&s, "ROLLBACK").await;
        drop(e);
        f.db.close().await.unwrap();
    });
}

/// A dropped `import` and a dropped `create_constraint` stop and change
/// nothing; the session is busy until their work has stopped.
#[test]
fn a_dropped_import_or_constraint_creation_stops() {
    use crate::index::build::Phase;
    both(|| async {
        let f = Fixture::new().await;
        let input = f._dir.path().join("in");
        nodes_csv(&input, 10);
        let s = f.session().await;
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        let e = f.db.engine_handle();
        for (phase, op) in [
            (Phase::LoadLocked, Operation::FastLoad),
            (Phase::Validating, Operation::Constraint),
        ] {
            let (at, reached) = std::sync::mpsc::channel();
            let (go, wait) = std::sync::mpsc::channel::<()>();
            let (at, wait) = (std::sync::Mutex::new(at), std::sync::Mutex::new(wait));
            *e.core().builds.hook.lock().unwrap() = Some(Arc::new(move |p| {
                if p == phase {
                    at.lock().unwrap().send(()).unwrap();
                    let _ = wait.lock().unwrap().recv_timeout(WAIT_BOUND);
                }
            }));
            let run = tokio::spawn(op.run(s.clone(), input.clone()));
            super::api::wait_for(&reached).await;
            run.abort();
            assert!(run.await.unwrap_err().is_cancelled());
            assert_eq!(error(&s, READ).await.code(), "25N03", "{op:?}");
            go.send(()).unwrap();
            until_free(&s).await;
            f.none_listed_within(ms(1000)).await;
            *e.core().builds.hook.lock().unwrap() = None;
        }
        assert_eq!(
            int(&s, "USE /public/g MATCH (n) RETURN count(*) AS c").await,
            0
        );
        // No constraint: two nodes may have the same value.
        rows(&s, "INSERT (:B {v: 1}), (:B {v: 1})").await;
        drop(e);
        f.db.close().await.unwrap();
    });
}

/// A dropped `create_index` and a dropped `export` stop: no index, no file.
#[test]
fn a_dropped_index_creation_or_export_stops() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        rows(&s, "CREATE GRAPH /public/g ANY").await;
        let hs = f.session().await;
        let holder = hs.begin(TransactionOptions::default()).await.unwrap();
        holder
            .execute("DROP GRAPH /public/g", Parameters::new())
            .await
            .unwrap();
        let e = f.db.engine_handle();
        let before = e.core().catalog.schema().len();
        let s2 = s.clone();
        let run = tokio::spawn(async move {
            s2.create_index("/public/g", IndexKind::Range, Entity::Node, "A", &["id"])
                .await
        });
        f.waiting(1).await;
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        until_free(&s).await;
        holder.rollback().await.unwrap();
        f.none_listed_within(ms(1000)).await;
        assert_eq!(e.core().catalog.schema().len(), before);
        drop(e);

        let out = f._dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        for query in [false, true] {
            let scope = if query {
                ExportScope::Query {
                    gql: "CALL t.spin()".into(),
                    parameters: Parameters::new(),
                }
            } else {
                f.auth.stuck.store(true, Ordering::SeqCst);
                ExportScope::Graph(GRAPH.into())
            };
            let asked = f.auth.asked.load(Ordering::SeqCst);
            let (s2, o2) = (s.clone(), out.clone());
            let run = tokio::spawn(async move {
                s2.export(scope, Format::JsonLines, &o2, &["x.jsonl"]).await
            });
            if query {
                f.spinning(1).await;
            } else {
                let t0 = Instant::now();
                while f.auth.asked.load(Ordering::SeqCst) == asked {
                    assert!(t0.elapsed() < WAIT_BOUND);
                    tokio::time::sleep(ms(1)).await;
                }
            }
            run.abort();
            assert!(run.await.unwrap_err().is_cancelled());
            f.auth.stuck.store(false, Ordering::SeqCst);
            until_free(&s).await;
            f.none_listed_within(ms(1000)).await;
            wait_until("the export removes its files", || {
                std::fs::read_dir(&out).unwrap().next().is_none()
            });
        }
        f.db.close().await.unwrap();
    });
}

/// A dropped `backup` goes on to a complete backup, and a dropped `close`
/// to a clean close.
#[test]
fn a_dropped_backup_or_close_goes_on() {
    both(|| async {
        let f = Fixture::new().await;
        rows(&f.session().await, UPDATE).await;
        let artefact = f._dir.path().join("backup");
        std::fs::create_dir(&artefact).unwrap();
        let mut b = Box::pin(f.db.backup(&artefact));
        assert!(!poll_once(b.as_mut()));
        drop(b);
        let t0 = Instant::now();
        let restored = loop {
            let to = tempfile::tempdir_in(f._dir.path()).unwrap();
            let r = Database::restore(
                &artefact,
                to.path(),
                no_flush(),
                CAP,
                Options::new(f.auth.clone()),
            )
            .await;
            match r {
                Ok(db) => break (db, to),
                Err(e) => assert!(t0.elapsed() < WAIT_BOUND, "no backup: {e}"),
            }
            tokio::time::sleep(ms(5)).await;
        };
        assert_eq!(int(&session(&restored.0, OWNER).await, READ).await, 1);
        restored.0.close().await.unwrap();

        let mut c = Box::pin(f.db.close());
        assert!(!poll_once(c.as_mut()));
        drop(c);
        let t0 = Instant::now();
        let db = loop {
            match Database::open(&f.path, no_flush(), CAP, Options::new(f.auth.clone())).await {
                Ok(db) => break db,
                Err(e) => assert!(t0.elapsed() < WAIT_BOUND, "not closed: {e}"),
            }
            tokio::time::sleep(ms(5)).await;
        };
        assert_eq!(int(&session(&db, OWNER).await, READ).await, 1);
        db.close().await.unwrap();
    });
}

// rmp #426.

/// The age of the oldest snapshot, in commits, and the versions kept for it
/// grow while an idle reader stays open, and drop to 0 once it is
/// terminated.
#[test]
fn an_idle_reader_shows_in_the_metrics() {
    use crate::storage::engine::{Engine, Tuning};
    current(async {
        let d = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let tuning = Tuning {
            gc_interval: ms(20),
            ..Tuning::default()
        };
        let engine = Engine::create_with(
            d.path(),
            no_flush(),
            CAP,
            OWNER,
            sink.clone(),
            tuning,
            &crate::storage::spill::temp::TempPlan::with_dirs(None),
        )
        .unwrap();
        let options = Options::new(Arc::new(SlowAuth::default())).with_metrics(sink.clone());
        let db = Database::wrap(engine, options);
        let s = session(&db, OWNER).await;
        rows(&s, "INSERT (:A {id: 1, v: 0})").await;
        let gauges = || {
            let m = sink.snapshot();
            (
                m.gauge("transaction.oldest_snapshot_age").unwrap_or(0),
                m.gauge("transaction.versions_kept").unwrap_or(0),
            )
        };
        let rs = session(&db, OWNER).await;
        let reader = rs.begin(TransactionOptions::default()).await.unwrap();
        for n in [10, 20] {
            for _ in 0..10 {
                rows(&s, UPDATE).await;
            }
            // Every update keeps at least the version it replaced.
            wait_until("the gauges grow", || {
                let (age, kept) = gauges();
                age >= n && kept >= n
            });
        }
        assert!(s.terminate_transaction(reader.id()).await.unwrap());
        wait_until("the gauges drop", || gauges() == (0, 0));
        drop(reader);
        db.close().await.unwrap();
    });
}

// rmp #417.

/// A chain of `n` diamonds, nodes `(:D {id})` from 0 to `n` with two paths
/// of two edges between neighbours: `2^n` shortest paths end to end.
fn diamonds(n: usize) -> String {
    let mut gql = String::from("INSERT (n0:D {id: 0})");
    for i in 0..n {
        let j = i + 1;
        gql += &format!(
            ", (a{i}:M), (b{i}:M), (n{j}:D {{id: {j}}}), (n{i})-[:E]->(a{i}), \
             (n{i})-[:E]->(b{i}), (a{i})-[:E]->(n{j}), (b{i})-[:E]->(n{j})"
        );
    }
    gql
}

/// `n` items of a `SET` on the variable `n`, each from the parameter `$x`.
fn assignments(n: usize) -> String {
    let items: Vec<String> = (0..n).map(|i| format!("n.p{i} = $x + {i}")).collect();
    items.join(", ")
}

/// The files under `dir`, in every folder.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// Loops whose length the data or the text sets, and that hand no row on
/// while they run, end within a second of the time limit, of `cancel` and
/// of `terminate_transaction`; nothing they wrote is seen and their
/// temporary files are gone.
#[test]
fn long_loops_of_a_statement_stop() {
    current(async {
        let f = Fixture::new().await;
        let s = f.session().await;
        rows(&s, &diamonds(40)).await;
        let labels: Vec<String> = (0..500).map(|i| format!("L{i}")).collect();
        let list = vec!["1"; 1_000].join(", ");
        let statements = [
            (
                "ALL SHORTEST",
                "MATCH p = ALL SHORTEST (a:D {id: 0})-[:E]->+(b:D {id: 40}) \
                 RETURN count(p) AS n"
                    .to_owned(),
            ),
            (
                "SET",
                format!(
                    "MATCH (n:A) FOR i IN [{list}] FOR j IN [{list}] SET {}",
                    assignments(500)
                ),
            ),
            (
                "INSERT",
                format!(
                    "FOR i IN [{list}] FOR j IN [{list}] INSERT (:{})",
                    labels.join("&")
                ),
            ),
        ];
        let tmp = f.path.join("tmp");
        let kept = files_under(&tmp);
        for (what, gql) in &statements {
            for how in ["timed out", "cancelled", "terminated"] {
                let limit = ms(3_000);
                let s = f.session().await;
                if how == "timed out" {
                    s.set_limits(Limits {
                        time: Some(limit),
                        ..Limits::default()
                    });
                }
                let mut due = Instant::now() + limit;
                let (gql, runner) = (gql.clone(), s.clone());
                let run = tokio::spawn(async move {
                    let ps = Parameters::from([("x".to_owned(), Value::Int(1))]);
                    let r = rows_with(&runner, &gql, ps).await.map(drop);
                    (r, Instant::now())
                });
                if how != "timed out" {
                    // Well into the loop, past the parser and the planner.
                    tokio::time::sleep(limit).await;
                    let l = f.session().await;
                    let ids = l.list_transactions().await.unwrap();
                    assert_eq!(ids.len(), 1, "{what} still runs");
                    due = Instant::now();
                    if how == "cancelled" {
                        assert!(s.cancel());
                    } else {
                        assert!(l.terminate_transaction(ids[0].id).await.unwrap());
                    }
                }
                let (r, at) = tokio::time::timeout(WAIT_BOUND, run)
                    .await
                    .unwrap_or_else(|_| panic!("{what} {how} never ended"))
                    .unwrap();
                let e = r.expect_err(what);
                assert_eq!(e.code(), "25N14", "{what} {how}: {e}");
                assert!(e.message().contains(how), "{what}: {}", e.message());
                let late = at.saturating_duration_since(due);
                assert!(late <= ms(1_000), "{what} {how}: {late:?} late");
                assert_eq!(files_under(&tmp), kept, "{what} {how}");
            }
        }
        assert_eq!(int(&s, "MATCH (n:A) RETURN count(n.p0) AS v").await, 0);
        assert_eq!(int(&s, "MATCH (n:L0) RETURN count(*) AS v").await, 0);
        f.db.close().await.unwrap();
    });
}

/// A `SET` of 5 000 items over 60 rows, and an `INSERT` of a node with
/// 5 000 labels, complete with the right result.
#[test]
fn long_lists_of_items_and_labels_complete() {
    current(async {
        const N: usize = 5_000;
        let f = Fixture::with_cap(256 << 20).await;
        let s = f.session().await;
        let ids: Vec<String> = (0..60).map(|i| i.to_string()).collect();
        rows(
            &s,
            &format!("FOR i IN [{}] INSERT (:W {{id: i}})", ids.join(", ")),
        )
        .await;
        let ps = Parameters::from([("x".to_owned(), Value::Int(7))]);
        rows_with(&s, &format!("MATCH (n:W) SET {}", assignments(N)), ps)
            .await
            .unwrap();
        for i in [0, 1, N / 2, N - 1] {
            let gql = format!("MATCH (n:W) WHERE n.p{i} = {} RETURN count(*) AS v", 7 + i);
            assert_eq!(int(&s, &gql).await, 60, "p{i}");
        }
        assert_eq!(int(&s, "MATCH (n:W) RETURN sum(n.id) AS v").await, 59 * 30);
        let labels: Vec<String> = (0..N).map(|i| format!("L{i}")).collect();
        rows(&s, &format!("INSERT (:{})", labels.join("&"))).await;
        let last = format!("MATCH (n:L0&L{}) RETURN count(*) AS v", N - 1);
        assert_eq!(int(&s, &last).await, 1);
        f.db.close().await.unwrap();
    });
}
