//! What the crate's own threads do for the callers: the reserved threads,
//! the clean-ups after a drop, their panics, and the ends of a transaction
//! that used to be missed (rmp #409, #410, #413, #414, #420; TS-02).

use super::ends::*;
use super::*;

use std::sync::mpsc;

use crate::api::tests::obs::background;
use crate::api::{PANIC_TIME_LIMIT, most_threads, threads};
use crate::index::build::Phase;
use crate::obs::MetricsSink;
use crate::obs::names::transactions;

type Hook = Arc<dyn Fn(&'static str) + Send + Sync>;

/// A sink whose counters call the hook with their name.
#[derive(Default)]
pub(super) struct HookSink(Mutex<Option<Hook>>);

impl HookSink {
    pub(super) fn set(&self, hook: impl Fn(&'static str) + Send + Sync + 'static) {
        *self.0.lock().unwrap() = Some(Arc::new(hook));
    }

    /// Panics once, at the next `counter` on the thread `thread`, or on any.
    fn panic_at(&self, counter: &'static str, thread: Option<&'static str>) {
        let armed = AtomicBool::new(true);
        self.set(move |name| {
            let here = std::thread::current();
            if name == counter
                && (thread.is_none() || here.name() == thread)
                && armed.swap(false, Ordering::SeqCst)
            {
                panic!("the sink refuses {counter}");
            }
        });
    }

    pub(super) fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }
}

impl MetricsSink for HookSink {
    fn counter(&self, name: &'static str, _: u64) {
        // Not under the lock, which a panic would poison.
        let hook = self.0.lock().unwrap().clone();
        if let Some(h) = hook {
            h(name);
        }
    }

    fn gauge(&self, _: &'static str, _: u64) {}

    fn histogram(&self, _: &'static str, _: u64) {}
}

pub(super) async fn hooked() -> (Fixture, Arc<HookSink>) {
    let sink = Arc::new(HookSink::default());
    let f = Fixture::on(CAP, no_flush(), Some(sink.clone())).await;
    (f, sink)
}

/// Waits until no clean-up of `f` runs.
async fn cleared(f: &Fixture) {
    until("the clean-ups end", || f.db.inner.txs.clearing() == 0).await;
}

/// Ends the waits for the lock and lets threads be created again.
pub(super) async fn released(waiters: Vec<Waiter>) {
    any_thread();
    for w in waiters {
        let _ = within(WAIT_BOUND, "a waiter", w).await.unwrap();
    }
}

/// Waits until a panic of `thread` is reported.
async fn reported(thread: &str, unusable: bool) {
    let needles = [
        format!("thread={thread}"),
        format!("unusable={unusable}"),
        "a background thread panicked".to_owned(),
    ];
    let needles: Vec<&str> = needles.iter().map(String::as_str).collect();
    until("the panic is reported", || {
        background().has_background(&needles)
    })
    .await;
}

// A panic in each thread (rmp #420).

/// A panic in the reserved thread of the commits and rollbacks is the
/// caller's error and an event. That of a commit that is stored tells that the
/// outcome is unknown, never that the commit failed (rmp #520). The transaction has ended, the database goes
/// on, and so does the thread.
#[test]
fn a_panic_in_the_reserved_end_thread_is_reported() {
    background();
    current(async {
        let (f, sink) = hooked().await;
        let mut idle = sessions(&f, 60).await;
        let (_hs, holder) = f.holder().await;
        let waiters = occupy(&f, &mut idle).await;
        sink.panic_at(transactions::COMMITTED, Some("lpg-request-end"));
        let r = within(WAIT_BOUND, "the commit", holder.commit()).await;
        let e = r.unwrap_err();
        assert_eq!(e.code(), "08007");
        assert_eq!(e.cause().map(Error::code), Some("50N00"));
        reported("lpg-request-end", false).await;
        sink.clear();
        released(waiters).await;
        f.none_listed_within(ms(1000)).await;

        // The thread ends another transaction.
        let v = int(&f.session().await, READ).await;
        let (_hs, holder) = f.holder().await;
        let waiters = occupy(&f, &mut idle).await;
        within(WAIT_BOUND, "the rollback", holder.rollback())
            .await
            .unwrap();
        released(waiters).await;
        assert!(int(&f.session().await, READ).await >= v);
        f.db.close().await.unwrap();
    });
}

/// A panic in the reserved thread of `close`, here while it rolls back an
/// idle transaction: every other transaction ends, the caller has the error,
/// the event is reported, the files are closed, and the database reopens.
#[test]
fn a_panic_in_the_reserved_close_thread_is_reported() {
    background();
    current(async {
        let (f, sink) = hooked().await;
        let mut idle = sessions(&f, 60).await;
        let (_hs, _holder) = f.holder().await;
        let waiters = occupy(&f, &mut idle).await;
        sink.panic_at(transactions::ROLLBACKS, Some("lpg-request-close"));
        let close = f.db.close_with_timeout(ms(0));
        let r = within(ms(5000), "close", close).await;
        assert_eq!(r.unwrap_err().code(), "50N00");
        reported("lpg-request-close", false).await;
        for w in waiters {
            let (r, _) = within(WAIT_BOUND, "a waiter", w).await.unwrap();
            assert_eq!(r.unwrap_err().code(), "25N14");
        }
        any_thread();
        assert_eq!(f.db.close().await.unwrap_err().code(), "08N09");
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

/// A panic in the thread of the time limits makes the database whose
/// transaction it ended unusable and is reported; the limits of another
/// database hold.
#[test]
fn a_panic_in_the_time_thread_is_reported_and_closes_the_database() {
    background();
    current(async {
        let (f, other) = (Fixture::new().await, Fixture::new().await);
        let limits = Limits {
            time: Some(ms(200)),
            ..Limits::default()
        };
        let s = f.session().await;
        s.set_limits(limits);
        PANIC_TIME_LIMIT.store(true, Ordering::SeqCst);
        rows(&s, "START TRANSACTION").await;
        reported("lpg-request-time", true).await;
        assert!(!PANIC_TIME_LIMIT.load(Ordering::SeqCst));
        assert_eq!(error(&s, READ).await.code(), "08N09");
        let r = f.db.session(OWNER, None, None).await;
        assert_eq!(r.map(drop).unwrap_err().code(), "08N09");

        let s = other.session().await;
        s.set_limits(limits);
        rows(&s, "START TRANSACTION").await;
        // It stays listed until its session ends it.
        until("the other limit stops its transaction", || {
            let all = other.db.inner.txs.transactions();
            all.iter().all(|t| t.status.reason().is_some())
        })
        .await;
        assert_eq!(error(&s, READ).await.code(), "25N14");
        rows(&s, "ROLLBACK").await;
        assert_eq!(other.listed().await, 0);
        s.set_limits(Limits::default());
        assert_eq!(int(&s, READ).await, 0);
        other.db.close().await.unwrap();
        // It does not hang; what it returns is the unusable database's.
        let _ = within(ms(5000), "close", f.db.close_with_timeout(ms(0))).await;
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

// The reserved thread and its lane (rmp #410).

/// A request that writes and then commits does not take the thread reserved
/// for commits, on which it would wait for the holder's lock with the
/// holder's commit behind it: without a thread it fails and its transaction
/// ends.
#[test]
fn a_statement_with_its_commit_never_takes_the_reserved_thread() {
    both(|| async {
        let f = Fixture::new().await;
        let mut idle = sessions(&f, 60).await;
        let (_hs, holder) = f.holder().await;
        let s = f.session().await;
        let gql = format!("START TRANSACTION {UPDATE} RETURN n.v AS v COMMIT");
        let mut st = s.execute(&gql, Parameters::new()).await.unwrap();
        let waiters = occupy(&f, &mut idle).await;
        let r = within(ms(5000), "the statement", st.next()).await;
        assert_eq!(r.unwrap_err().code(), "51N66");
        within(ms(5000), "the commit", holder.commit())
            .await
            .unwrap();
        released(waiters).await;
        f.none_listed_within(ms(1000)).await;
        // The session has no transaction left.
        rows(&s, "START TRANSACTION").await;
        rows(&s, "ROLLBACK").await;
        f.db.close().await.unwrap();
    });
}

/// `COMMIT` with a comment ends a transaction as `COMMIT` does when no
/// request thread is to be had.
#[test]
fn a_commit_with_a_comment_takes_the_reserved_thread() {
    both(|| async {
        for (end, v) in [("COMMIT /* x */", 1), ("/* x */\n ROLLBACK", 0)] {
            let f = Fixture::new().await;
            let mut idle = sessions(&f, 60).await;
            let s = f.session().await;
            rows(&s, &format!("START TRANSACTION {UPDATE}")).await;
            let waiters = occupy(&f, &mut idle).await;
            within(ms(5000), end, rows(&s, end)).await;
            released(waiters).await;
            assert!(int(&f.session().await, READ).await >= v, "{end}");
            f.db.close().await.unwrap();
        }
    });
}

/// With one request thread allowed, a caller that has its result is never
/// refused: not its first pull after `execute`, nor two closes in a row.
#[test]
fn one_thread_serves_a_caller_that_makes_one_call_at_a_time() {
    current(async {
        let (f, g) = (Fixture::new().await, Fixture::new().await);
        most_threads(Some(1));
        let s = f.session().await;
        rows(&s, "START TRANSACTION").await;
        for i in 0..500 {
            let r = rows_with(&s, READ, Parameters::new()).await;
            assert_eq!(r.unwrap_or_else(|e| panic!("{i}: {e}")).len(), 1);
        }
        rows(&s, "COMMIT").await;
        f.db.close().await.unwrap();
        g.db.close().await.unwrap();
        any_thread();
    });
}

// The ends of a transaction (rmp #413, #414).

/// A panic of the application's sink when a transaction begins, in a
/// statement and in `begin`, leaves no transaction that `close` would wait
/// for.
#[test]
fn a_panic_at_the_start_of_a_transaction_leaves_nothing_registered() {
    both(|| async {
        let (f, sink) = hooked().await;
        let s = f.session().await;
        sink.panic_at(transactions::STARTED, None);
        assert_eq!(error(&s, UPDATE).await.code(), "50N00");
        assert_eq!(f.listed().await, 0);
        // `begin` runs on its caller's thread, so the panic is its own.
        sink.panic_at(transactions::STARTED, None);
        let s2 = s.clone();
        let begin = tokio::spawn(async move {
            let _ = s2.begin(TransactionOptions::default()).await;
        });
        assert!(begin.await.unwrap_err().is_panic());
        sink.clear();
        assert_eq!(f.listed().await, 0);
        rows(&s, UPDATE).await;
        within(ms(2000), "close", f.db.close_with_timeout(WAIT_BOUND))
            .await
            .unwrap();
        assert_eq!(f.after_reopen(READ).await, 1);
    });
}

/// A commit that meets `close` is stored, or fails because the transaction
/// was stopped; never because it "has ended" with nobody having ended it.
#[test]
fn a_commit_that_meets_close_is_stored_or_stopped() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            for round in 0..40u32 {
                let f = Fixture::new().await;
                let (_hs, holder) = f.holder().await;
                let commit = tokio::spawn(holder.commit());
                std::thread::sleep(Duration::from_micros(u64::from(round % 10) * 10));
                f.db.close_with_timeout(ms(0)).await.unwrap();
                let v = match commit.await.unwrap() {
                    Ok(()) => 1,
                    Err(e) => {
                        let code = e.code();
                        assert!(matches!(code, "25N14" | "08N09"), "{round}: {e}");
                        0
                    }
                };
                assert_eq!(f.after_reopen(READ).await, v, "{round}");
            }
        });
}

/// A query's export in a transaction that panics while it renames its
/// files, or finds no thread for its rows, fails the transaction and leaves
/// it one that can be stopped and rolled back.
#[test]
fn an_export_that_panics_or_has_no_thread_fails_its_transaction() {
    both(|| async {
        for panics in [true, false] {
            let f = Fixture::new().await;
            let out = f._dir.path().join("out");
            std::fs::create_dir(&out).unwrap();
            let s = f.session().await;
            let t = s.begin(TransactionOptions::default()).await.unwrap();
            t.execute(UPDATE, Parameters::new()).await.unwrap();
            if panics {
                let hook = |p| assert!(p != Phase::ExportRenaming, "a test panic in a rename");
                *f.db.engine_handle().core().builds.hook.lock().unwrap() = Some(Arc::new(hook));
            } else {
                // The export's thread, and none for the pulls it makes.
                until("the clean-ups end", || f.db.inner.txs.clearing() == 0).await;
                most_threads(Some(1));
            }
            let export = s.export(scope_of(true), Format::JsonLines, &out, &["x.jsonl"]);
            let r = within(WAIT_BOUND, "the export", export).await;
            any_thread();
            if panics {
                assert_eq!(r.map(drop).unwrap_err().code(), "50N00");
            } else if let Err(e) = r {
                assert_eq!(e.code(), "51N66", "{e}");
            } else {
                // More threads lived than the one that may be created.
                t.rollback().await.unwrap();
                f.db.close().await.unwrap();
                continue;
            }
            assert!(t.commit().await.is_err(), "the writes are kept");
            f.none_listed_within(ms(1000)).await;
            assert_eq!(int(&s, READ).await, 0);
            within(ms(2000), "close", f.db.close()).await.unwrap();
        }
    });
}

/// The last handles of a database are dropped while the time limit of its
/// transaction expires: the thread of the limits never keeps the database,
/// which reopens at once.
#[test]
fn a_time_limit_never_keeps_a_dropped_database_open() {
    current(async {
        for round in 0..20u32 {
            let f = Fixture::new().await;
            let s = f.session().await;
            s.set_limits(Limits {
                time: Some(ms(5)),
                ..Limits::default()
            });
            let t = s.begin(TransactionOptions::default()).await.unwrap();
            let _ = t.execute(UPDATE, Parameters::new()).await;
            // Around the five milliseconds.
            std::thread::sleep(Duration::from_micros(u64::from(round) * 400));
            drop((t, s));
            let Fixture { _dir, path, db, .. } = f;
            drop(db);
            let db = Database::open(
                &path,
                no_flush(),
                CAP,
                Options::new(Arc::new(SlowAuth::default())),
            )
            .await
            .unwrap_or_else(|e| panic!("{round}: {e}"));
            assert_eq!(int(&session(&db, OWNER).await, READ).await, 0);
            db.close().await.unwrap();
        }
    });
}

// What a drop leaves to the crate's threads (rmp #409).

/// Dropping an idle stream that holds a large sort in temporary files
/// returns within 10 ms, and the session's next request, made at once,
/// waits for the clean-up instead of failing.
#[test]
fn a_dropped_idle_stream_does_not_wait_and_the_next_request_succeeds() {
    both(|| async {
        let f = Fixture::new().await;
        small_quota(&f.db);
        for explicit in [false, true] {
            let f = &f;
            fastest(ms(10), "the drop of an idle stream", || async move {
                let s = f.session().await;
                if explicit {
                    rows(&s, "START TRANSACTION").await;
                }
                let mut st = s.execute(SORTED, Parameters::new()).await.unwrap();
                st.next().await.unwrap().unwrap();
                assert!(!temporary_files(&f.path).is_empty(), "the sort spills");
                let t0 = Instant::now();
                drop(st);
                let took = t0.elapsed();
                // Not 25N03.
                assert_eq!(int(&s, READ).await, 0);
                assert!(temporary_files(&f.path).is_empty(), "it did not wait");
                if explicit {
                    rows(&s, "COMMIT").await;
                }
                took
            })
            .await;
        }
        f.db.close().await.unwrap();
    });
}

/// Dropping a session, whose transaction has a large write set and an open
/// stream with temporary files, returns within 10 ms; the transaction then
/// ends, with its memory and its files.
#[test]
fn a_dropped_session_with_large_writes_does_not_wait() {
    both(|| async {
        let f = Fixture::new().await;
        small_quota(&f.db);
        // The label's token is created by a commit of its own, which stays
        // when the transaction that first uses the label is rolled back.
        let first = f.session().await;
        rows(&first, "INSERT (:W {v: 0})").await;
        rows(&first, "MATCH (n:W) DELETE n").await;
        // The collector frees what earlier commits left at any time: paused,
        // so that only the session changes the level.
        crate::tx::tests::pause_gc(&f.db.engine_handle());
        let before = reserved(&f.db.engine_handle());
        let f = &f;
        fastest(ms(10), "the drop of a session", || async move {
            let e = &f.db.engine_handle();
            let s = f.session().await;
            rows(&s, "START TRANSACTION").await;
            let gql = "MATCH (a:A), (b:A), (c:A), (d:A) INSERT (:W {v: a.id})";
            rows(&s, gql).await;
            assert!(reserved(e) - before > 1 << 20, "the write set is small");
            // One scan of the new nodes. [`SORTED`] scans `:A` over 1 000
            // times, and each scan goes through every write of its
            // transaction to find the elements it adds.
            let files = temporary_files(&f.path).len();
            let gql = "MATCH (n:W) RETURN n.v AS v, n ORDER BY v";
            let mut st = s.execute(gql, Parameters::new()).await.unwrap();
            st.next().await.unwrap().unwrap();
            assert!(temporary_files(&f.path).len() > files, "the sort spills");
            let t0 = Instant::now();
            drop(st);
            drop(s);
            let took = t0.elapsed();
            f.none_listed_within(ms(5000)).await;
            cleared(f).await;
            assert!(temporary_files(&f.path).is_empty());
            assert_eq!(reserved(e), before, "memory is held");
            took
        })
        .await;
        let gql = "MATCH (n:W) RETURN count(*) AS c";
        assert_eq!(int(&f.session().await, gql).await, 0);
        f.db.close().await.unwrap();
        assert_eq!(f.after_reopen(gql).await, 0);
    });
}

/// `close` waits for the clean-up a drop has left behind, and so does the
/// drop of the last handle: the database reopens at once, without a
/// temporary file.
#[test]
fn a_database_reopens_at_once_after_the_drop_of_a_stream() {
    both(|| async {
        for closes in [true, false] {
            let f = Fixture::new().await;
            small_quota(&f.db);
            let s = f.session().await;
            let mut st = s.execute(SORTED, Parameters::new()).await.unwrap();
            st.next().await.unwrap().unwrap();
            let Fixture { _dir, path, db, .. } = f;
            drop(st);
            if closes {
                db.close().await.unwrap();
                assert!(temporary_files(&path).is_empty(), "close did not wait");
            }
            drop(s);
            drop(db);
            assert!(temporary_files(&path).is_empty(), "the drop did not wait");
            let db = Database::open(
                &path,
                no_flush(),
                CAP,
                Options::new(Arc::new(SlowAuth::default())),
            )
            .await
            .expect("the database reopens at once");
            db.close().await.unwrap();
        }
    });
}

/// While the application's sink holds the start of a transaction, in a
/// statement or in `begin`, the stream the session ended before is dropped
/// within 10 ms.
#[test]
fn a_slow_sink_does_not_block_the_drop_of_an_ended_stream() {
    both(|| async {
        let (f, sink) = hooked().await;
        for begin in [false, true] {
            let (f, sink) = (&f, &sink);
            fastest(ms(10), "the drop of an ended stream", || async move {
                let s = f.session().await;
                rows(&s, "START TRANSACTION").await;
                let gql = format!("{READ} COMMIT");
                let mut st = s.execute(&gql, Parameters::new()).await.unwrap();
                while st.next().await.unwrap().is_some() {}
                let (g, hold) = gate();
                let armed = AtomicBool::new(true);
                sink.set(move |name| {
                    if name == transactions::STARTED && armed.swap(false, Ordering::SeqCst) {
                        hold();
                    }
                });
                let (done, ended) = mpsc::channel();
                let s2 = s.clone();
                // `begin` runs on its caller's thread, which must not be
                // this runtime's.
                let caller = std::thread::spawn(move || {
                    let r = threads::wait(async {
                        if begin {
                            let t = s2.begin(TransactionOptions::default()).await?;
                            t.rollback().await
                        } else {
                            rows_with(&s2, READ, Parameters::new()).await.map(drop)
                        }
                    });
                    done.send(r).unwrap();
                });
                g.reached().await;
                let (dropped, took) = mpsc::channel();
                std::thread::spawn(move || {
                    let t0 = Instant::now();
                    drop(st);
                    let _ = dropped.send(t0.elapsed());
                });
                let took = took.recv_timeout(Duration::from_secs(5));
                g.open();
                caller.join().unwrap();
                ended.recv().unwrap().unwrap();
                sink.clear();
                took.expect("the drop waits for the sink")
            })
            .await;
        }
        f.db.close().await.unwrap();
    });
}
