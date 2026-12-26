//! `ROLLBACK` in the text of a stopped or failed transaction, which succeeds
//! as `Transaction::rollback` does (rmp #434, FR-GQL-005).

use super::background::{HookSink, hooked, released};
use super::ends::*;
use super::*;

use std::pin::pin;

use crate::obs::names::transactions;

/// How a transaction is stopped: the word of its error message.
const STOPS: [&str; 3] = ["timed out", "cancelled", "terminated"];

/// Counts the rollbacks `sink` is told of from now on.
fn rollbacks(sink: &HookSink) -> Arc<AtomicU64> {
    let n = Arc::new(AtomicU64::new(0));
    let seen = n.clone();
    sink.set(move |name| {
        if name == transactions::ROLLBACKS {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });
    n
}

/// A transaction of `s` with a write, stopped by `how` with no statement
/// running. The thread of the time limits may still undo the writes of one
/// that timed out: a request that ends it then leaves the end to that thread
/// ([`Txs::abandon`](crate::api::database::Txs::abandon)), so it is not
/// listed any more soon after, not at once.
async fn stopped(f: &Fixture, s: &Session, how: &str) -> Transaction {
    s.set_limits(Limits {
        time: (how == "timed out").then_some(ms(100)),
        ..Limits::default()
    });
    let t = s.begin(TransactionOptions::default()).await.unwrap();
    s.set_limits(Limits::default());
    let r = t.execute(UPDATE, Parameters::new()).await;
    match how {
        // On a loaded machine the limit may end the update itself.
        "timed out" => {}
        "cancelled" => {
            r.unwrap();
            assert!(t.cancel());
        }
        _ => {
            r.unwrap();
            let other = f.session().await;
            assert!(other.terminate_transaction(t.id()).await.unwrap());
        }
    }
    until("the transaction is stopped", || {
        let all = f.db.inner.txs.transactions();
        all.iter()
            .any(|x| x.id == t.id() && x.status.reason().is_some())
    })
    .await;
    t
}

/// After each kind of stop, `ROLLBACK`, alone or among comments, through the
/// session or the handle, succeeds and ends the transaction once: its writes
/// are gone, its lock is free, a second one fails with 2D000.
#[test]
fn a_rollback_of_a_stopped_transaction_succeeds() {
    both(|| async {
        let (f, sink) = hooked().await;
        let (s, other) = (f.session().await, f.session().await);
        let mut updates = 0;
        for how in STOPS {
            for (text, through) in [
                ("ROLLBACK", false),
                ("/* a */ rollback\n/* b */", false),
                ("ROLLBACK // x", false),
                ("ROLLBACK -- x", false),
                ("ROLLBACK", true),
            ] {
                let t = stopped(&f, &s, how).await;
                let n = rollbacks(&sink);
                let r = if through {
                    t.execute(text, Parameters::new()).await
                } else {
                    s.execute(text, Parameters::new()).await
                };
                let mut st = r.unwrap_or_else(|e| panic!("{how}, {text:?}: {e}"));
                assert!(st.columns().is_empty());
                assert_eq!(st.next().await.unwrap(), None);
                let summary = st.summary().expect("the statement has ended");
                assert_eq!(summary.gqlstatus.code(), "00001");
                f.none_listed_within(ms(5000)).await;
                // It is counted just after it leaves the list.
                until("the rollback is counted", || n.load(Ordering::SeqCst) > 0).await;
                assert_eq!(n.load(Ordering::SeqCst), 1, "{how}, {text:?}");
                assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
                assert_eq!(t.rollback().await.unwrap_err().code(), "2D000");
                assert_eq!(n.load(Ordering::SeqCst), 1, "{how}, {text:?}");
                within(ms(5000), "the other update", rows(&other, UPDATE)).await;
                updates += 1;
                assert_eq!(int(&s, READ).await, updates, "{how}, {text:?}");
            }
        }
        // PROFILE of it, too.
        stopped(&f, &s, "cancelled").await;
        s.profile("ROLLBACK", Parameters::new()).await.unwrap();
        assert_eq!(f.listed().await, 0);
        f.db.close().await.unwrap();
        assert_eq!(f.after_reopen(READ).await, updates);
    });
}

/// Every other request on a stopped transaction still fails with 25N14 and
/// the reason: `COMMIT`, which stores nothing, and a statement with its
/// `ROLLBACK`. They end the transaction. `explain` of `ROLLBACK` plans it and does not.
#[test]
fn only_a_rollback_of_a_stopped_transaction_succeeds() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        let with_statement = format!("{READ} ROLLBACK");
        for how in STOPS {
            for text in ["COMMIT", with_statement.as_str()] {
                stopped(&f, &s, how).await;
                let e = error(&s, text).await;
                assert_eq!(e.code(), "25N14", "{how}, {text}: {e}");
                assert!(e.message().contains(how), "{text}: {e}");
                f.none_listed_within(ms(5000)).await;
                assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
                assert_eq!(int(&s, READ).await, 0, "{how}, {text}");
            }
            stopped(&f, &s, how).await;
            // While the thread that stopped the transaction undoes its writes,
            // there is none to plan in, and `explain` says that it is stopped.
            let mut waits = 0;
            while let Err(e) = s.explain("ROLLBACK", Parameters::new()).await {
                assert_eq!(e.code(), "25N14", "{how}: {e}");
                waits += 1;
                assert!(waits < 5_000, "{how}: {e}");
                tokio::time::sleep(ms(1)).await;
            }
            assert_eq!(f.listed().await, 1);
            rows(&s, "ROLLBACK").await;
            assert_eq!(f.listed().await, 0);
        }
        f.db.close().await.unwrap();
    });
}

/// Statements that fail and abort their transaction, with their codes: at
/// run time, in the parser and in a procedure that panics.
const FAILURES: [(&str, &str); 3] = [
    ("RETURN 1 / 0 AS x", "22012"),
    ("RETURN", "42001"),
    ("CALL t.panic()", "50N00"),
];

/// A transaction of `s` with a write, aborted by the failure of `gql`.
async fn failed(s: &Session, (gql, code): (&str, &str)) -> Transaction {
    let t = s.begin(TransactionOptions::default()).await.unwrap();
    t.execute(UPDATE, Parameters::new()).await.unwrap();
    assert_eq!(error(s, gql).await.code(), code, "{gql}");
    t
}

/// `ROLLBACK` of a transaction that a failed statement aborted succeeds,
/// as `Transaction::rollback` does, and ends it once; a second one fails with
/// 2D000. Another request fails with 25N05 and stores nothing.
#[test]
fn a_rollback_after_a_failed_statement_succeeds() {
    both(|| async {
        let (f, sink) = hooked().await;
        let s = f.session().await;
        let with_statement = format!("{READ} ROLLBACK");
        for failure in FAILURES {
            for text in ["ROLLBACK", "/* a */ ROLLBACK", "ROLLBACK // x"] {
                let n = rollbacks(&sink);
                let t = failed(&s, failure).await;
                rows(&s, text).await;
                assert_eq!(n.load(Ordering::SeqCst), 1, "{failure:?}");
                assert_eq!(f.listed().await, 0, "{failure:?}");
                assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
                // The handle's transaction is not the session's any more,
                // also when the session has another one, which goes on.
                for _ in 0..2 {
                    let r = t.execute("ROLLBACK", Parameters::new()).await;
                    assert_eq!(r.map(drop).unwrap_err().code(), "25N05");
                    if s.inner.active().is_none() {
                        rows(&s, "START TRANSACTION").await;
                    }
                }
                rows(&s, "COMMIT").await;
                assert_eq!(int(&s, READ).await, 0, "{failure:?}");
            }
            let t = failed(&s, failure).await;
            t.execute("ROLLBACK", Parameters::new()).await.unwrap();
            for text in ["COMMIT", with_statement.as_str()] {
                failed(&s, failure).await;
                let e = error(&s, text).await;
                assert_eq!(e.code(), "25N05", "{failure:?}, {text}: {e}");
                assert_eq!(f.listed().await, 0, "{failure:?}, {text}");
                assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
                assert_eq!(int(&s, READ).await, 0, "{failure:?}, {text}");
            }
        }
        // `explain` plans it and ends nothing.
        failed(&s, FAILURES[0]).await;
        s.explain("ROLLBACK", Parameters::new()).await.unwrap();
        assert_eq!(f.listed().await, 1);
        rows(&s, "ROLLBACK").await;
        // A transaction whose commit has begun may be stored: its 25N05 is
        // no success.
        failed(&s, FAILURES[0]).await;
        let status = s.inner.active().unwrap().status.clone();
        status.begin_commit().unwrap();
        assert_eq!(error(&s, "ROLLBACK").await.code(), "25N05");
        // An unusable database keeps its own error.
        failed(&s, FAILURES[0]).await;
        f.db.inner.txs.break_down();
        assert_eq!(error(&s, "ROLLBACK").await.code(), "08N09");
        let _ = within(ms(5000), "close", f.db.close_with_timeout(ms(0))).await;
        assert_eq!(error(&s, "ROLLBACK").await.code(), "08N09");
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}

/// With no request thread to be had, `ROLLBACK` runs on the reserved thread,
/// and succeeds whether its transaction was stopped before it, once it was
/// made, or between its opening and its end.
#[test]
fn a_stop_never_fails_a_rollback_on_the_reserved_thread() {
    both(|| async {
        for when in ["before", "once made", "once opened"] {
            let (f, sink) = hooked().await;
            let mut idle = sessions(&f, 60).await;
            let (s, first, second) = (f.session().await, f.session().await, f.session().await);
            for x in [&s, &first, &second] {
                rows(x, "START TRANSACTION").await;
            }
            let (_hs, holder) = f.holder().await;
            let waiters = occupy(&f, &mut idle).await;
            // Each rollback the reserved thread ends holds it.
            let (g, hold) = gate();
            sink.set(move |name| {
                let here = std::thread::current();
                if name == transactions::ROLLBACKS && here.name() == Some("lpg-request-end") {
                    hold();
                }
            });
            if when == "before" {
                assert!(s.cancel());
            }
            let mut a = pin!(first.execute("ROLLBACK", Parameters::new()));
            assert!(!poll_once(a.as_mut()));
            // The reserved thread has opened it; the next poll has it end.
            until("the first rollback reaches the thread", || {
                assert!(!poll_once(a.as_mut()));
                g.is_reached()
            })
            .await;
            let mut r = pin!(s.execute("ROLLBACK", Parameters::new()));
            assert!(!poll_once(r.as_mut()));
            if when == "once made" {
                assert!(s.cancel());
            }
            let mut b = pin!(second.execute("ROLLBACK", Parameters::new()));
            assert!(!poll_once(b.as_mut()));
            if when == "once opened" {
                // `first` ends, `s` and `second` are opened; `second` then
                // holds the thread, with the end of `s` behind it.
                g.open();
                until("the second rollback reaches the thread", || {
                    assert!(!poll_once(b.as_mut()));
                    g.is_reached()
                })
                .await;
                assert!(!poll_once(r.as_mut()));
                assert!(s.cancel());
            }
            for _ in 0..3 {
                g.open();
            }
            within(ms(5000), when, r)
                .await
                .unwrap_or_else(|e| panic!("stopped {when}: {e}"));
            a.await.unwrap();
            b.await.unwrap();
            sink.clear();
            assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
            // It ends the waits for its lock.
            holder.rollback().await.unwrap();
            released(waiters).await;
        }
    });
}

/// A cancel that races with `ROLLBACK` never makes it fail, and the
/// transaction is counted as one rollback.
#[test]
fn a_cancel_that_races_with_a_rollback_never_fails_it() {
    both(|| async {
        let (f, sink) = hooked().await;
        let s = f.session().await;
        for i in 0..200_u32 {
            rows(&s, "START TRANSACTION").await;
            let n = rollbacks(&sink);
            let s2 = s.clone();
            let cancel = std::thread::spawn(move || {
                for _ in 0..i * 50 {
                    std::hint::spin_loop();
                }
                s2.cancel()
            });
            rows(&s, "ROLLBACK").await;
            cancel.join().unwrap();
            assert_eq!(n.load(Ordering::SeqCst), 1, "round {i}");
            assert_eq!(error(&s, "ROLLBACK").await.code(), "2D000");
        }
        f.db.close().await.unwrap();
    });
}

/// While `close` waits, `ROLLBACK` of a stopped transaction succeeds and
/// lets it go on. On a closed and on an unusable database it fails with
/// 08N09, the database's own error.
#[test]
fn a_database_that_is_closed_or_unusable_keeps_its_own_error() {
    both(|| async {
        let f = Fixture::new().await;
        let s = f.session().await;
        stopped(&f, &s, "cancelled").await;
        let db = f.db.clone();
        let close = tokio::spawn(async move { db.close_with_timeout(WAIT_BOUND).await });
        let mut refused = None;
        while refused.is_none() {
            refused = f.db.session(OWNER, None, None).await.map(drop).err();
            tokio::task::yield_now().await;
        }
        assert_eq!(refused.unwrap().code(), "08N09");
        rows(&s, "ROLLBACK").await;
        within(ms(5000), "close", close).await.unwrap().unwrap();
        assert_eq!(error(&s, "ROLLBACK").await.code(), "08N09");
        assert_eq!(f.after_reopen(READ).await, 0);

        let f = Fixture::new().await;
        let (s, closed) = (f.session().await, f.session().await);
        stopped(&f, &s, "cancelled").await;
        stopped(&f, &closed, "terminated").await;
        f.db.inner.txs.break_down();
        assert_eq!(error(&s, "ROLLBACK").await.code(), "08N09");
        let _ = within(ms(5000), "close", f.db.close_with_timeout(ms(0))).await;
        assert_eq!(error(&closed, "ROLLBACK").await.code(), "08N09");
        assert_eq!(f.after_reopen(READ).await, 0);
    });
}
