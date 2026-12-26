use super::*;

fn key(k: &str) -> Resource {
    Resource::Key {
        tree: 1,
        key: k.as_bytes().into(),
    }
}

/// Waits, without timing, until `n` requests wait in `lt`; a missing wait
/// fails the test after [`crate::test_support::WAIT_BOUND`].
#[cfg(not(any(loom, shuttle)))]
fn until_waiting(lt: &LockTable, n: usize) {
    crate::test_support::wait_until("lock requests wait", || lt.waiting() >= n);
}

#[cfg(not(any(loom, shuttle)))]
mod threads {
    use super::*;
    use crate::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn shared_locks_coexist_and_exclusive_waits_for_them() {
        let lt = LockTable::default();
        let a = key("a");
        assert_eq!(lt.lock(1, &a, Mode::S).unwrap(), Granted::Now);
        assert_eq!(lt.lock(2, &a, Mode::S).unwrap(), Granted::Now);
        assert_eq!(lt.lock(1, &a, Mode::S).unwrap(), Granted::Already);
        let done = AtomicU64::new(0);
        std::thread::scope(|s| {
            s.spawn(|| {
                assert_eq!(lt.lock(3, &a, Mode::X).unwrap(), Granted::AfterWait);
                done.store(1, Ordering::SeqCst);
                lt.release_all(3);
            });
            until_waiting(&lt, 1);
            lt.release_all(1);
            // Still held in S by 2.
            assert_eq!(lt.waiting(), 1);
            assert_eq!(done.load(Ordering::SeqCst), 0);
            lt.release_all(2);
        });
        assert_eq!(done.load(Ordering::SeqCst), 1);
        assert!(lt.is_empty());
    }

    /// A new S request waits behind a waiting X request (TS-15 Queue), and
    /// is granted after it.
    #[test]
    fn a_shared_request_waits_behind_a_waiting_exclusive_one() {
        let lt = LockTable::default();
        let a = key("a");
        lt.lock(1, &a, Mode::S).unwrap();
        let order = AtomicU64::new(0);
        let (x_at, s_at) = (AtomicU64::new(0), AtomicU64::new(0));
        std::thread::scope(|s| {
            s.spawn(|| {
                lt.lock(2, &a, Mode::X).unwrap();
                x_at.store(order.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                lt.release_all(2);
            });
            until_waiting(&lt, 1);
            s.spawn(|| {
                lt.lock(3, &a, Mode::S).unwrap();
                s_at.store(order.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                lt.release_all(3);
            });
            until_waiting(&lt, 2);
            lt.release_all(1);
        });
        assert_eq!(
            (x_at.load(Ordering::SeqCst), s_at.load(Ordering::SeqCst)),
            (1, 2)
        );
        assert!(lt.is_empty());
    }

    /// An S holder's upgrade goes ahead of a waiting X request; a second
    /// upgrader closes a cycle and fails with `Deadlock` (TS-15 Upgrade).
    #[test]
    fn upgrades_go_first_and_two_upgraders_deadlock() {
        let lt = LockTable::default();
        let a = key("a");
        lt.lock(1, &a, Mode::S).unwrap();
        lt.lock(2, &a, Mode::S).unwrap();
        std::thread::scope(|s| {
            let w = s.spawn(|| lt.lock(3, &a, Mode::X));
            until_waiting(&lt, 1);
            let up = s.spawn(|| lt.lock(1, &a, Mode::X));
            until_waiting(&lt, 2);
            // 2 also upgrades: 1 waits for 2's S, 2 would wait for 1's S.
            assert!(matches!(lt.lock(2, &a, Mode::X), Err(Error::Deadlock)));
            lt.release_all(2);
            assert_eq!(up.join().unwrap().unwrap(), Granted::Upgraded);
            assert_eq!(lt.held(1), vec![(a.clone(), Mode::X)]);
            assert_eq!(lt.waiting(), 1);
            lt.release_all(1);
            assert_eq!(w.join().unwrap().unwrap(), Granted::AfterWait);
            lt.release_all(3);
        });
        assert!(lt.is_empty());
    }

    /// FR-TX-007 at the lock table: T1 holds A and waits for B; T2 holds B
    /// and requests A, which closes the cycle: T2's request fails with
    /// `Deadlock` (50N05) and T1 gets B once T2 releases.
    #[test]
    fn the_request_that_closes_a_two_transaction_cycle_fails() {
        let lt = LockTable::default();
        let (a, b) = (key("a"), key("b"));
        lt.lock(1, &a, Mode::X).unwrap();
        lt.lock(2, &b, Mode::X).unwrap();
        std::thread::scope(|s| {
            let t1 = s.spawn(|| lt.lock(1, &b, Mode::X));
            until_waiting(&lt, 1);
            let e = lt.lock(2, &a, Mode::X).unwrap_err();
            assert!(matches!(e, Error::Deadlock));
            assert_eq!(e.gqlstatus().code(), "50N05");
            lt.release_all(2);
            assert_eq!(t1.join().unwrap().unwrap(), Granted::AfterWait);
        });
        lt.release_all(1);
        assert!(lt.is_empty());
    }

    #[test]
    fn the_request_that_closes_a_three_transaction_cycle_fails() {
        let lt = LockTable::default();
        let (a, b, c) = (key("a"), key("b"), key("c"));
        lt.lock(1, &a, Mode::X).unwrap();
        lt.lock(2, &b, Mode::X).unwrap();
        lt.lock(3, &c, Mode::X).unwrap();
        std::thread::scope(|s| {
            let t1 = s.spawn(|| lt.lock(1, &b, Mode::X));
            until_waiting(&lt, 1);
            let t2 = s.spawn(|| lt.lock(2, &c, Mode::X));
            until_waiting(&lt, 2);
            assert!(matches!(lt.lock(3, &a, Mode::X), Err(Error::Deadlock)));
            lt.release_all(3);
            assert_eq!(t2.join().unwrap().unwrap(), Granted::AfterWait);
            lt.release_all(2);
            assert_eq!(t1.join().unwrap().unwrap(), Granted::AfterWait);
            lt.release_all(1);
        });
        assert!(lt.is_empty());
    }

    /// A cycle closed only through a waiting-request edge: T1 holds S(a);
    /// T2 waits for X(a) behind it; T3 holds X(b) and waits for S(a) behind
    /// T2's waiting request; T1's request for X(b) closes T1 → T3 → T2 →
    /// T1 and fails.
    #[test]
    fn a_cycle_through_a_waiting_request_is_found() {
        let lt = LockTable::default();
        let (a, b) = (key("a"), key("b"));
        lt.lock(1, &a, Mode::S).unwrap();
        lt.lock(3, &b, Mode::X).unwrap();
        std::thread::scope(|s| {
            let t2 = s.spawn(|| {
                let r = lt.lock(2, &a, Mode::X);
                lt.release_all(2);
                r
            });
            until_waiting(&lt, 1);
            let t3 = s.spawn(|| {
                let r = lt.lock(3, &a, Mode::S);
                lt.release_all(3);
                r
            });
            until_waiting(&lt, 2);
            assert!(matches!(lt.lock(1, &b, Mode::X), Err(Error::Deadlock)));
            lt.release_all(1);
            assert_eq!(t2.join().unwrap().unwrap(), Granted::AfterWait);
            assert_eq!(t3.join().unwrap().unwrap(), Granted::AfterWait);
        });
        assert!(lt.is_empty());
    }
}

/// `loom` model of grant and release (TS-30): T1 holds S(a); T2 asks for
/// X(a) and waits; T3 then asks for S(a). In every interleaving, T2 is
/// granted before T3, which waits behind T2's waiting request.
#[cfg(loom)]
#[test]
fn loom_lock_grants_follow_the_queue() {
    use crate::sync::Arc;
    use crate::sync::atomic::{AtomicU64, Ordering};
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        let order = Arc::new(AtomicU64::new(0));
        lt.lock(1, &key("a"), Mode::S).unwrap();
        let t2 = {
            let (lt, order) = (Arc::clone(&lt), Arc::clone(&order));
            loom::thread::spawn(move || {
                lt.lock(2, &key("a"), Mode::X).unwrap();
                let at = order.fetch_add(1, Ordering::SeqCst);
                lt.release_all(2);
                at
            })
        };
        while lt.waiting() < 1 {
            loom::thread::yield_now();
        }
        let t3 = {
            let (lt, order) = (Arc::clone(&lt), Arc::clone(&order));
            loom::thread::spawn(move || {
                lt.lock(3, &key("a"), Mode::S).unwrap();
                let at = order.fetch_add(1, Ordering::SeqCst);
                lt.release_all(3);
                at
            })
        };
        lt.release_all(1);
        let (x, s) = (t2.join().unwrap(), t3.join().unwrap());
        assert!(x < s, "X granted at {x}, the later S at {s}");
        assert!(lt.is_empty());
    });
}

/// `loom` model of deadlock detection on a two-transaction cycle (TS-30):
/// T1 holds a and T2 holds b, taken before the threads start (locks belong
/// to transactions, not threads); then each asks for the other's. In every
/// interleaving, exactly one request fails with `Deadlock` and the other is
/// granted.
#[cfg(loom)]
#[test]
fn loom_two_transaction_cycle_fails_exactly_one_request() {
    use crate::sync::Arc;
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        lt.lock(1, &key("a"), Mode::X).unwrap();
        lt.lock(2, &key("b"), Mode::X).unwrap();
        let run = |tx: TxId, second: &'static str| {
            let lt = Arc::clone(&lt);
            loom::thread::spawn(move || {
                let r = lt.lock(tx, &key(second), Mode::X);
                lt.release_all(tx);
                r.is_err()
            })
        };
        let t1 = run(1, "b");
        let t2 = run(2, "a");
        let failed = usize::from(t1.join().unwrap()) + usize::from(t2.join().unwrap());
        assert_eq!(failed, 1);
        assert!(lt.is_empty());
    });
}

/// `loom` model of deadlock detection on a three-transaction cycle: T1
/// holds a and asks for b, T2 holds b and asks for c, T3 holds c and asks
/// for a. Exactly one request fails in every interleaving.
#[cfg(loom)]
#[test]
fn loom_three_transaction_cycle_fails_exactly_one_request() {
    use crate::sync::Arc;
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        for (tx, k) in [(1, "a"), (2, "b"), (3, "c")] {
            lt.lock(tx, &key(k), Mode::X).unwrap();
        }
        let run = |tx: TxId, second: &'static str| {
            let lt = Arc::clone(&lt);
            loom::thread::spawn(move || {
                let r = lt.lock(tx, &key(second), Mode::X);
                lt.release_all(tx);
                r.is_err()
            })
        };
        let ts = [run(1, "b"), run(2, "c"), run(3, "a")];
        let failed: usize = ts.into_iter().map(|t| usize::from(t.join().unwrap())).sum();
        assert_eq!(failed, 1);
        assert!(lt.is_empty());
    });
}

/// `loom` model of a cycle closed through a waiting-request edge (see
/// `a_cycle_through_a_waiting_request_is_found`): T1's request fails with
/// `Deadlock` in every interleaving, and the others then complete.
#[cfg(loom)]
#[test]
fn loom_cycle_through_a_waiting_request_fails_the_requester() {
    use crate::sync::Arc;
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        lt.lock(1, &key("a"), Mode::S).unwrap();
        lt.lock(3, &key("b"), Mode::X).unwrap();
        let t2 = {
            let lt = Arc::clone(&lt);
            loom::thread::spawn(move || {
                lt.lock(2, &key("a"), Mode::X).unwrap();
                lt.release_all(2);
            })
        };
        while lt.waiting() < 1 {
            loom::thread::yield_now();
        }
        let t3 = {
            let lt = Arc::clone(&lt);
            loom::thread::spawn(move || {
                lt.lock(3, &key("a"), Mode::S).unwrap();
                lt.release_all(3);
            })
        };
        while lt.waiting() < 2 {
            loom::thread::yield_now();
        }
        assert!(matches!(
            lt.lock(1, &key("b"), Mode::X),
            Err(Error::Deadlock)
        ));
        lt.release_all(1);
        t2.join().unwrap();
        t3.join().unwrap();
        assert!(lt.is_empty());
    });
}

/// `loom` model of lock escalation (TS-15 Escalation, rmp #87): T1 holds
/// graph S and X on key a; T2 asks for X on a and waits. T1 upgrades its
/// graph lock to X, then releases its key locks (`release_where`). In every
/// interleaving T2 is granted a while T1 still holds graph X, and nothing
/// is left once both end.
#[cfg(loom)]
#[test]
fn loom_escalation_releases_key_locks_to_their_waiters() {
    use crate::sync::Arc;
    use crate::sync::atomic::{AtomicBool, Ordering};
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        let graph = Resource::Graph(1);
        lt.lock(1, &graph, Mode::S).unwrap();
        lt.lock(1, &key("a"), Mode::X).unwrap();
        let escalated = Arc::new(AtomicBool::new(false));
        let t2 = {
            let (lt, escalated) = (Arc::clone(&lt), Arc::clone(&escalated));
            loom::thread::spawn(move || {
                lt.lock(2, &key("a"), Mode::X).unwrap();
                let after = escalated.load(Ordering::SeqCst);
                lt.release_all(2);
                after
            })
        };
        lt.lock(1, &graph, Mode::X).unwrap();
        escalated.store(true, Ordering::SeqCst);
        let released = lt.release_where(1, |r| matches!(r, Resource::Key { .. }));
        assert_eq!(released, key("a").charge());
        assert!(t2.join().unwrap(), "T2 was granted before the escalation");
        lt.release_all(1);
        assert!(lt.is_empty());
    });
}

/// `loom` model of an escalation that closes a cycle: T1 holds graph S and
/// X on key a; T2 holds graph S and asks for X on a; T1 asks for graph X.
/// In every interleaving exactly one of the two requests fails with
/// `Deadlock`, and the other is granted once the failed transaction
/// releases its locks.
#[cfg(loom)]
#[test]
fn loom_escalation_against_a_waiting_writer_fails_exactly_one_request() {
    use crate::sync::Arc;
    loom::model(|| {
        let lt = Arc::new(LockTable::default());
        let graph = Resource::Graph(1);
        lt.lock(1, &graph, Mode::S).unwrap();
        lt.lock(1, &key("a"), Mode::X).unwrap();
        lt.lock(2, &graph, Mode::S).unwrap();
        let t2 = {
            let lt = Arc::clone(&lt);
            loom::thread::spawn(move || {
                let r = lt.lock(2, &key("a"), Mode::X);
                lt.release_all(2);
                r.is_err()
            })
        };
        let r = lt.lock(1, &graph, Mode::X);
        if r.is_ok() {
            lt.release_where(1, |r| matches!(r, Resource::Key { .. }));
        }
        lt.release_all(1);
        let failed = usize::from(r.is_err()) + usize::from(t2.join().unwrap());
        assert_eq!(failed, 1);
        assert!(lt.is_empty());
    });
}

/// rmp #88: the entry map gives back its capacity once its locks are
/// released, so slots no lock holds stay neither uncharged nor kept: a
/// transaction that held 50 000 locks leaves at most [`KEEP_SLOTS`] slots
/// after its release, and the map refills normally.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn released_locks_give_their_slots_back() {
    let lt = LockTable::default();
    let res = |i: u64| Resource::Existence { graph: 2, node: i };
    for i in 0..50_000 {
        assert_eq!(lt.lock(1, &res(i), Mode::X).unwrap(), Granted::Now);
    }
    assert!(lt.table().entries.capacity() >= 50_000);
    lt.release_all(1);
    assert!(lt.table().entries.capacity() <= KEEP_SLOTS * 2);
    // Escalation's partial release shrinks too.
    for i in 0..50_000 {
        assert_eq!(lt.lock(2, &res(i), Mode::X).unwrap(), Granted::Now);
    }
    lt.lock(2, &Resource::Graph(2), Mode::X).unwrap();
    lt.release_where(2, |r| matches!(r, Resource::Existence { .. }));
    let t = lt.table();
    assert_eq!(t.entries.len(), 1);
    assert!(t.entries.capacity() <= KEEP_SLOTS * 2);
}

/// A table that fills and empties repeatedly keeps its capacity: the marks
/// of the removed entries do not make it grow beyond what its locks are
/// charged.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_table_that_empties_forgets_its_removed_entries() {
    let lt = LockTable::default();
    let mut most = Vec::new();
    for round in 0..50 {
        for i in 0..800 {
            let res = Resource::Existence {
                graph: 2,
                node: round * 800 + i,
            };
            assert_eq!(lt.lock(1, &res, Mode::X).unwrap(), Granted::Now);
        }
        most.push(lt.table().entries.capacity());
        lt.release_all(1);
        assert!(lt.is_empty());
    }
    assert!(most.iter().all(|c| *c == most[0]), "{most:?}");
}

/// rmp #408: a stopped waiter leaves the queue with `Stopped`, and the
/// requests behind it are granted in their order: S requests that waited
/// only behind its X request at once, an X request after them. An upgrade
/// that is stopped keeps its S lock.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_stopped_waiter_leaves_the_queue_to_the_requests_behind_it() {
    use crate::sync::atomic::{AtomicBool, Ordering};
    let lt = LockTable::default();
    let a = key("a");
    let stop = AtomicBool::new(false);
    let stopped = || stop.load(Ordering::SeqCst).then_some(Reason::Cancelled);
    let order = Mutex::new(Vec::new());
    lt.lock(1, &a, Mode::S).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| {
            assert!(matches!(
                lt.lock_unless(2, &a, Mode::X, stopped),
                Err(Error::Stopped(Reason::Cancelled))
            ));
        });
        until_waiting(&lt, 1);
        for (n, tx, mode) in [(2, 3, Mode::S), (3, 4, Mode::X), (4, 5, Mode::S)] {
            let (lt, a, order) = (&lt, &a, &order);
            s.spawn(move || {
                lt.lock(tx, a, mode).unwrap();
                order.lock().unwrap().push(tx);
                lt.release_all(tx);
            });
            until_waiting(lt, n);
        }
        stop.store(true, Ordering::SeqCst);
        lt.wake();
        // 3 is granted beside 1; 4 waits for 1, and 5 behind 4.
        crate::test_support::wait_until("the request behind it is granted", || {
            *order.lock().unwrap() == [3]
        });
        assert_eq!(lt.waiting(), 2);
        lt.release_all(1);
    });
    assert_eq!(*order.lock().unwrap(), [3, 4, 5]);
    assert!(lt.is_empty());

    // An upgrade: T1 and T2 hold S, T1 asks for X and is stopped.
    lt.lock(1, &a, Mode::S).unwrap();
    lt.lock(2, &a, Mode::S).unwrap();
    assert!(matches!(
        lt.lock_unless(1, &a, Mode::X, stopped),
        Err(Error::Stopped(_))
    ));
    assert_eq!(lt.lock(1, &a, Mode::S).unwrap(), Granted::Already);
    lt.release_all(2);
    lt.release_all(1);
    assert!(lt.is_empty());
}

/// `loom` model of a grant racing a stop (rmp #408), over the real
/// [`crate::tx::status::Status`]: T1 holds X on a; T2 waits for X on it,
/// T3 behind T2; T2 is stopped while T1 releases. In every interleaving
/// T2's call returns, granted or stopped, T3 is granted, and nothing is
/// left. With `lose` the stop sets the status without waking the waiters
/// (the mutation).
#[cfg(loom)]
fn stop_model(lose: bool) {
    use crate::sync::Arc;
    use crate::tx::status::Status;
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(3);
    b.check(move || {
        let lt = Arc::new(LockTable::default());
        // With `lose`, the status wakes the waiters of another table.
        let woken = if lose { Arc::default() } else { lt.clone() };
        let status = Arc::new(Status::new(woken));
        lt.lock(1, &key("a"), Mode::X).unwrap();
        let t2 = {
            let (lt, status) = (lt.clone(), status.clone());
            loom::thread::spawn(move || {
                let r = lt.lock_unless(2, &key("a"), Mode::X, || status.reason());
                assert!(matches!(
                    r,
                    Ok(Granted::Now | Granted::AfterWait) | Err(Error::Stopped(_))
                ));
                lt.release_all(2);
            })
        };
        let t3 = {
            let lt = lt.clone();
            loom::thread::spawn(move || {
                lt.lock(3, &key("a"), Mode::S).unwrap();
                lt.release_all(3);
            })
        };
        assert!(status.stop(Reason::Cancelled));
        if lose {
            // Only the stop can end T2's wait.
            t2.join().unwrap();
            lt.release_all(1);
        } else {
            lt.release_all(1);
            t2.join().unwrap();
        }
        t3.join().unwrap();
        assert!(lt.is_empty());
    });
}

#[cfg(loom)]
#[test]
fn loom_a_stop_racing_a_grant_loses_no_waiter_and_no_lock() {
    stop_model(false);
}

#[cfg(loom)]
#[test]
fn loom_the_model_fails_when_a_stop_wakes_no_waiter() {
    let r = std::panic::catch_unwind(|| stop_model(true));
    assert!(r.is_err(), "the mutation was not detected");
}

/// `loom` model of a release in chunks (rmp #409; one lock per chunk here)
/// racing a grant and a stop: T1 holds X on a and b and releases them; T2
/// asks for X on b and is stopped; T3 asks for X on a, then on b, so it can
/// hold a while T1, which has ended, still holds b. In every interleaving
/// T2's call returns, granted or stopped, T3 is granted both without a
/// deadlock, and nothing is left. The bound keeps the model small: three
/// threads, each with several critical sections.
#[cfg(loom)]
#[test]
fn loom_a_release_in_chunks_racing_a_stop_loses_no_waiter_and_no_lock() {
    use crate::sync::Arc;
    use crate::tx::status::Status;
    let mut b = loom::model::Builder::new();
    b.preemption_bound = Some(2);
    b.check(|| {
        let lt = Arc::new(LockTable::default());
        let status = Arc::new(Status::new(lt.clone()));
        lt.lock(1, &key("a"), Mode::X).unwrap();
        lt.lock(1, &key("b"), Mode::X).unwrap();
        let t2 = {
            let (lt, status) = (lt.clone(), status.clone());
            loom::thread::spawn(move || {
                let r = lt.lock_unless(2, &key("b"), Mode::X, || status.reason());
                assert!(matches!(
                    r,
                    Ok(Granted::Now | Granted::AfterWait) | Err(Error::Stopped(_))
                ));
                lt.release_all(2);
            })
        };
        let t3 = {
            let lt = lt.clone();
            loom::thread::spawn(move || {
                assert!(status.stop(Reason::Cancelled));
                lt.lock(3, &key("a"), Mode::X).unwrap();
                lt.lock(3, &key("b"), Mode::X).unwrap();
                lt.release_all(3);
            })
        };
        lt.release_all(1);
        t2.join().unwrap();
        t3.join().unwrap();
        assert!(lt.is_empty());
    });
}

/// A node's existence, a resource with no key.
#[cfg(not(any(loom, shuttle)))]
fn node(node: u64) -> Resource {
    Resource::Existence { graph: 1, node }
}

/// rmp #409: a stop takes no mutex that work on the table holds: it returns
/// while another thread holds the table's mutex. Independent of load: with
/// a stop that takes that mutex it never returns, and the test fails after
/// [`crate::test_support::WAIT_BOUND`].
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_stop_does_not_wait_for_the_table() {
    let lt = LockTable::default();
    let returned = std::thread::scope(|s| {
        let held = lt.table();
        let (tx, rx) = crate::sync::mpsc::channel();
        let lt = &lt;
        s.spawn(move || {
            lt.wake();
            tx.send(()).unwrap();
        });
        let returned = rx.recv_timeout(crate::test_support::WAIT_BOUND);
        // Lets the thread end whatever the result.
        drop(held);
        returned
    });
    returned.expect("the stop waits for the table's mutex");
}

/// rmp #409: while a transaction releases 80 000 locks, stops go on
/// returning, a waiter for another lock is stopped, and the waiter for the
/// last lock released is granted it.
///
/// The number of stops within one release depends on the load: a release
/// takes tens of milliseconds and a stop microseconds, so ten are asked of
/// the best of ten releases, against one or two when a stop has to wait for
/// the release to end.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn stops_return_while_80_000_locks_are_released() {
    use crate::sync::atomic::{AtomicBool, Ordering};
    const LOCKS: u64 = 80_000;
    const STOPS: usize = 10;
    let lt = LockTable::default();
    let other = key("other");
    let mut best = 0;
    for _ in 0..10 {
        for i in 0..LOCKS {
            assert_eq!(lt.lock(1, &node(i), Mode::X).unwrap(), Granted::Now);
        }
        lt.lock(2, &other, Mode::X).unwrap();
        let (releasing, released, stop) = (
            AtomicBool::new(false),
            AtomicBool::new(false),
            AtomicBool::new(false),
        );
        let stopped = || stop.load(Ordering::SeqCst).then_some(Reason::Cancelled);
        let during = std::thread::scope(|s| {
            s.spawn(|| {
                assert!(matches!(
                    lt.lock_unless(3, &other, Mode::X, stopped),
                    Err(Error::Stopped(Reason::Cancelled))
                ));
            });
            s.spawn(|| {
                assert_eq!(
                    lt.lock(4, &node(LOCKS - 1), Mode::X).unwrap(),
                    Granted::AfterWait
                );
                lt.release_all(4);
            });
            until_waiting(&lt, 2);
            let stops = s.spawn(|| {
                while !releasing.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                stop.store(true, Ordering::SeqCst);
                let mut n = 0;
                loop {
                    lt.wake();
                    if released.load(Ordering::SeqCst) {
                        return n;
                    }
                    n += 1;
                }
            });
            releasing.store(true, Ordering::SeqCst);
            lt.release_all(1);
            released.store(true, Ordering::SeqCst);
            stops.join().unwrap()
        });
        lt.release_all(2);
        assert!(lt.is_empty());
        best = best.max(during);
        if best >= STOPS {
            break;
        }
    }
    assert!(best >= STOPS, "{best} stops returned during a release");
}

/// rmp #409: 1 000 requests wait for one lock, and one stop ends them all.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_stop_ends_1_000_waits_for_one_lock() {
    use crate::sync::atomic::{AtomicBool, Ordering};
    const WAITERS: usize = 1_000;
    let lt = LockTable::default();
    let a = key("a");
    let stop = AtomicBool::new(false);
    lt.lock(0, &a, Mode::X).unwrap();
    std::thread::scope(|s| {
        for tx in 1..=WAITERS as TxId {
            let (lt, a, stop) = (&lt, &a, &stop);
            std::thread::Builder::new()
                .stack_size(256 << 10)
                .spawn_scoped(s, move || {
                    let stopped = || stop.load(Ordering::SeqCst).then_some(Reason::Terminated);
                    assert!(matches!(
                        lt.lock_unless(tx, a, Mode::X, stopped),
                        Err(Error::Stopped(Reason::Terminated))
                    ));
                })
                .unwrap();
        }
        until_waiting(&lt, WAITERS);
        stop.store(true, Ordering::SeqCst);
        lt.wake();
    });
    assert_eq!(lt.held(0), [(a, Mode::X)]);
    lt.release_all(0);
    assert!(lt.is_empty());
}

/// Queues the request of `tx` for `res` without waiting for it.
#[cfg(not(any(loom, shuttle)))]
fn queue(t: &mut Table, tx: TxId, res: &Resource, mode: Mode, upgrade: bool) {
    let e = t.entries.entry(res.clone()).or_default();
    let w = Waiter { tx, mode, upgrade };
    let at = if upgrade {
        e.waiting.iter().take_while(|x| x.upgrade).count()
    } else {
        e.waiting.len()
    };
    e.waiting.insert(at, w);
    t.waits_on.insert(tx, res.clone());
}

/// The deadlock search that [`Table::closes_cycle`] replaced (rmp #409),
/// which reads every blocker of every transaction it follows.
#[cfg(not(any(loom, shuttle)))]
fn closes_cycle_by_definition(t: &Table, res: &Resource, w: Waiter) -> bool {
    let e = &t.entries[res];
    let at = if w.upgrade { 0 } else { e.waiting.len() };
    let mut next = Vec::new();
    e.blockers(w, at, &mut next);
    let mut seen = HashSet::new();
    while let Some(b) = next.pop() {
        if b == w.tx {
            return true;
        }
        if seen.insert(b)
            && let Some(res) = t.waits_on.get(&b)
        {
            let e = &t.entries[res];
            let i = e.waiting.iter().position(|x| x.tx == b).unwrap();
            e.blockers(e.waiting[i], i, &mut next);
        }
    }
    false
}

/// rmp #409: with 1 000 requests waiting for one lock, a deadlock search
/// reads each a bounded number of times, whether it finds a cycle through
/// the last of them or none. It counts what the search reads, so it does
/// not depend on time.
#[cfg(not(any(loom, shuttle)))]
#[test]
fn a_deadlock_search_is_linear_in_the_waiters_of_a_lock() {
    const WAITERS: TxId = 1_000;
    for mode in [Mode::X, Mode::S] {
        let lt = LockTable::default();
        let [a, b, c] = ["a", "b", "c"].map(key);
        lt.lock(0, &a, Mode::X).unwrap();
        lt.lock(WAITERS, &b, Mode::X).unwrap();
        lt.lock(WAITERS + 1, &c, Mode::X).unwrap();
        let mut t = lt.table();
        for tx in 1..=WAITERS {
            queue(&mut t, tx, &a, mode, false);
        }
        // One more request for a, then the holder's for a lock of the last
        // waiter, which closes a cycle, and for one of nobody who waits.
        for (tx, res, cycle) in [(WAITERS + 2, &a, false), (0, &b, true), (0, &c, false)] {
            let w = Waiter {
                tx,
                mode: Mode::X,
                upgrade: false,
            };
            t.searched.set(0);
            assert_eq!(t.closes_cycle(res, w), cycle, "{mode:?} {tx} {res:?}");
            let read = t.searched.get();
            assert!(
                read <= 4 * WAITERS as usize,
                "{read} holders and requests read for {WAITERS} waiters"
            );
        }
    }
}

#[cfg(not(any(loom, shuttle)))]
crate::test_support::runner::lpg_test! {
    /// rmp #409: over random tables, a search finds a cycle exactly when
    /// the search it replaced does, so the same request is refused.
    fn the_deadlock_search_finds_the_cycles_of_its_definition(ctx) {
        let mut found = [0; 2];
        for _ in 0..2_000 {
            let (txs, keys) = (ctx.next_in(2..=9u64), ctx.next_in(1..=4u64));
            let mode = |ctx: &mut crate::test_support::TestContext| {
                if ctx.next_in(0..2u32) == 0 { Mode::S } else { Mode::X }
            };
            let mut t = Table::default();
            for k in 0..keys {
                let e = t.entries.entry(node(k)).or_default();
                // One X holder, several S holders, or none.
                let m = mode(ctx);
                for tx in 0..txs {
                    if ctx.next_in(0..3u32) == 0 && (m == Mode::S || e.granted.is_empty()) {
                        e.granted.push((tx, m));
                    }
                }
            }
            // Transaction 0 makes the request; most of the others wait. A
            // holder of the resource waits only for an upgrade.
            let ask = |ctx: &mut crate::test_support::TestContext, t: &Table, tx| {
                let res = node(ctx.next_in(0..keys));
                match t.entries[&res].held(tx) {
                    Some(Mode::X) => None,
                    Some(Mode::S) => Some((res, Mode::X, true)),
                    None => Some((res, mode(ctx), false)),
                }
            };
            for tx in 1..txs {
                if ctx.next_in(0..5u32) > 0
                    && let Some((res, m, upgrade)) = ask(ctx, &t, tx)
                {
                    queue(&mut t, tx, &res, m, upgrade);
                }
            }
            if let Some((res, mode, upgrade)) = ask(ctx, &t, 0) {
                let w = Waiter { tx: 0, mode, upgrade };
                let cycle = closes_cycle_by_definition(&t, &res, w);
                assert_eq!(t.closes_cycle(&res, w), cycle, "{w:?} for {res:?} in {t:?}");
                found[usize::from(cycle)] += 1;
            }
        }
        assert!(found[0] > 100 && found[1] > 100, "no cycle, cycle: {found:?}");
    }
}
