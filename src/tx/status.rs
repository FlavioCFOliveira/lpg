//! The status of a transaction ([TS-20] Limits and cancellation; rmp #49,
//! #408).
//!
//! One atomic per transaction holds whether it may go on and, once it may
//! not, why: an API cancel (FR-API-009), a termination (FR-OBS-004) or its
//! time limit's timer (FR-API-007). Operators read it before each batch
//! and every [`crate::query::exec::CHECK_EVERY`] loop iterations, through
//! the cursor's status check; a stopped status fails the statement with
//! 25N14 and the reason, and the statement's failure aborts the
//! transaction.
//!
//! **Cancel against commit.** A commit first moves the status from
//! `ACTIVE` to `COMMITTING` with a compare-and-swap; a cancel, termination
//! or timeout moves it from `ACTIVE` to its reason the same way. Exactly
//! one of the two swaps succeeds, so either the commit proceeds and the
//! stop has no effect, or the stop wins and the commit aborts the
//! transaction; never both. The `loom` model below checks it, and fails
//! when the commit ignores the status (mutation).
//!
//! A commit need not be the last of its operation: a database import
//! commits its catalog, then each graph. A stop that finds a commit under
//! way is therefore recorded, and takes effect when the operation goes on
//! ([`Status::resume`]). Nothing reads it after an operation's last commit.
//!
//! The atomic is the only shared state the swaps decide: no data is
//! published through it, so `AcqRel` on the swaps and `Acquire` on the
//! loads are enough; the single location's modification order gives the
//! mutual exclusion. zu @ `a821319` keeps one atomic interrupt flag per
//! query (`crates/zu-common/src/interrupt.rs`, studied); Memgraph checks an
//! abort reason per transaction in its cursors
//! (`src/query/plan/operator.cpp:510-528`, BSL, studied only).
//!
//! **Waits.** A stop also ends the two waits that reach no check: a lock
//! wait ([`LockTable::wake`]) and the wait for the application's authoriser
//! ([`Status::stopped`]). PostgreSQL's cancel does the same: the signal
//! handler sets the interrupt flags and then the process latch
//! (`src/backend/tcop/postgres.c`, `StatementCancelHandler`), which wakes
//! `ProcSleep`, whose loop checks for interrupts and leaves the lock queue
//! (`src/backend/storage/lmgr/proc.c`, `LockErrorCleanup`).
//!
//! **Where it is checked.** The status belongs to a request of a session,
//! or to its explicit transaction, and an engine handle made for it carries
//! it ([`crate::storage::engine::Engine::with_status`]): every kernel
//! transaction begun through that handle, and every bulk operation that
//! uses it, fails with [`StorageError::Stopped`] once it is stopped.
//!
//! [TS-20]: ../../docs/technical-spec/query-engine.md

use std::future::poll_fn;
use std::task::{Poll, Waker};

use super::lock::LockTable;
use crate::error::Error;
use crate::storage::error::Error as StorageError;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::sync::{Arc, Mutex, PoisonError};

/// The transaction may go on.
const ACTIVE: u32 = 0;
/// A commit is under way: stops have no effect.
const COMMITTING: u32 = 1;
/// Stopped by an API cancel.
const CANCELLED: u32 = 2;
/// Stopped by a termination.
const TERMINATED: u32 = 3;
/// Stopped by the time limit.
const TIMED_OUT: u32 = 4;
/// Added to the reason of a stop that came while a commit was under way
/// ([`Status::resume`]).
const PENDING: u32 = 8;

/// Why a transaction was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    Cancelled,
    Terminated,
    TimedOut,
}

impl Reason {
    fn code(self) -> u32 {
        match self {
            Reason::Cancelled => CANCELLED,
            Reason::Terminated => TERMINATED,
            Reason::TimedOut => TIMED_OUT,
        }
    }

    /// The reason in words, for the error message and the transaction
    /// list.
    pub(crate) fn text(self) -> &'static str {
        match self {
            Reason::Cancelled => "cancelled",
            Reason::Terminated => "terminated",
            Reason::TimedOut => "timed out",
        }
    }

    /// The error of a statement of a transaction stopped for this reason
    /// (25N14, `interfaces.md`).
    pub(crate) fn error(self) -> Error {
        StorageError::Stopped(self).into()
    }
}

/// The status of one transaction, or of one request that has begun none
/// yet (module documentation).
#[derive(Debug)]
pub(crate) struct Status {
    state: AtomicU32,
    /// The lock table whose waits a stop ends. The table holds no file, so
    /// a status does not keep a closed database's files open.
    locks: Arc<LockTable>,
    /// The task that waits in [`Status::stopped`]: at most one, since a
    /// request runs on one thread.
    waker: Mutex<Option<Waker>>,
}

impl Status {
    /// An active status, whose stop ends the waits of `locks`.
    pub(crate) fn new(locks: Arc<LockTable>) -> Status {
        Status {
            state: AtomicU32::new(ACTIVE),
            locks,
            waker: Mutex::new(None),
        }
    }

    /// Stops the transaction for `reason` if it is active, and ends its
    /// waits. Returns whether this call stopped it. An earlier stop makes it
    /// a no-op; a commit under way goes on, and the stop takes effect only
    /// if the operation goes on after it ([`Status::resume`]).
    pub(crate) fn stop(&self, reason: Reason) -> bool {
        if !self.mark(reason) {
            return false;
        }
        self.locks.wake();
        self.wake();
        true
    }

    /// Stops every active status of `all` for `reason`, waking the waiters
    /// of the lock table once, after the last: with a wake-up per status,
    /// n waiting transactions would wake n times each.
    pub(crate) fn stop_all<'a>(all: impl Iterator<Item = &'a Status>, reason: Reason) {
        let mut last = None;
        for s in all {
            if s.mark(reason) {
                s.wake();
                last = Some(s);
            }
        }
        if let Some(s) = last {
            s.locks.wake();
        }
    }

    fn wake(&self) {
        let w = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(w) = w {
            w.wake();
        }
    }

    /// Completes with the reason once the transaction is stopped.
    pub(crate) async fn stopped(&self) -> Reason {
        poll_fn(|cx| {
            // Registered before the check: a stop after the check finds the
            // waker under the mutex.
            *self.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
            match self.reason() {
                Some(r) => Poll::Ready(r),
                None => Poll::Pending,
            }
        })
        .await
    }

    /// The swap of [`Status::stop`], without its wake-ups.
    fn mark(&self, reason: Reason) -> bool {
        let mut now = ACTIVE;
        loop {
            let next = match now {
                ACTIVE => reason.code(),
                COMMITTING => PENDING + reason.code(),
                _ => return false,
            };
            match self
                .state
                .compare_exchange(now, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return now == ACTIVE,
                Err(other) => now = other,
            }
        }
    }

    /// Starts the commit: from now on stops have no effect, until
    /// [`Status::resume`].
    ///
    /// # Errors
    ///
    /// The reason the transaction was stopped, if it was.
    pub(crate) fn begin_commit(&self) -> Result<(), Reason> {
        match self
            .state
            .compare_exchange(ACTIVE, COMMITTING, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(()),
            Err(now) => match Status::reason_of(now) {
                Some(r) => Err(r),
                // Already committing: the caller holds the transaction, so
                // this does not happen; it is not a stop either.
                None => Ok(()),
            },
        }
    }

    /// Whether a commit has begun and no [`Status::resume`] came after it.
    pub(crate) fn commit_begun(&self) -> bool {
        let now = self.state.load(Ordering::Acquire);
        now == COMMITTING || now > PENDING
    }

    /// Lets stops take effect again after a commit that was not the
    /// operation's last: one that came during the commit takes effect now,
    /// and the operation sees it at its next check. The operation itself
    /// calls this, so it is in none of the waits a stop ends.
    pub(crate) fn resume(&self) {
        let mut now = COMMITTING;
        loop {
            let next = match now {
                COMMITTING => ACTIVE,
                n if n > PENDING => n - PENDING,
                _ => return,
            };
            match self
                .state
                .compare_exchange(now, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(other) => now = other,
            }
        }
    }

    fn reason_of(v: u32) -> Option<Reason> {
        match v {
            CANCELLED => Some(Reason::Cancelled),
            TERMINATED => Some(Reason::Terminated),
            TIMED_OUT => Some(Reason::TimedOut),
            _ => None,
        }
    }

    /// Why the transaction was stopped, if it was.
    pub(crate) fn reason(&self) -> Option<Reason> {
        Status::reason_of(self.state.load(Ordering::Acquire))
    }

    /// The status check of the transaction's statements.
    ///
    /// # Errors
    ///
    /// 25N14 with the reason once the transaction is stopped.
    pub(crate) fn check(&self) -> Result<(), Error> {
        match self.reason() {
            Some(r) => Err(r.error()),
            None => Ok(()),
        }
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use super::*;
    use crate::sync::atomic::AtomicBool;

    /// A cancel racing a commit: the commit side either begins the commit
    /// or aborts; the cancel side reports whether it stopped the
    /// transaction. With `ignore_status` the commit stores `COMMITTING`
    /// without looking (the mutation).
    fn model(ignore_status: bool) {
        loom::model(move || {
            let status = Arc::new(Status::new(Arc::default()));
            let committed = Arc::new(AtomicBool::new(false));
            let s = status.clone();
            let c = committed.clone();
            let commit = loom::thread::spawn(move || {
                let ok = if ignore_status {
                    s.state.store(COMMITTING, Ordering::Release);
                    true
                } else {
                    s.begin_commit().is_ok()
                };
                c.store(ok, Ordering::Release);
            });
            let stopped = status.stop(Reason::Cancelled);
            commit.join().expect("the commit thread");
            let committed = committed.load(Ordering::Acquire);
            // Exactly one: the commit completes and the cancel had no
            // effect, or the cancel stopped it and the commit aborts.
            assert!(
                committed != stopped,
                "committed: {committed}, cancel took effect: {stopped}"
            );
        });
    }

    #[test]
    fn loom_a_cancel_racing_a_commit_either_aborts_or_has_no_effect() {
        model(false);
    }

    #[test]
    fn loom_the_model_fails_when_the_commit_ignores_the_status() {
        let r = std::panic::catch_unwind(|| model(true));
        assert!(r.is_err(), "the mutation was not detected");
    }

    /// A stop racing an intermediate commit and the `resume` after it: the
    /// operation is stopped when it goes on, whichever comes first. Before
    /// rmp #413's review the stop was lost when it came during the commit.
    #[test]
    fn loom_a_stop_during_an_intermediate_commit_takes_effect_after_it() {
        loom::model(|| {
            let status = Arc::new(Status::new(Arc::default()));
            let s = status.clone();
            let work = loom::thread::spawn(move || {
                if s.begin_commit().is_ok() {
                    s.resume();
                }
            });
            status.stop(Reason::TimedOut);
            work.join().expect("the operation's thread");
            assert_eq!(status.reason(), Some(Reason::TimedOut));
        });
    }
}

#[cfg(all(test, not(any(loom, shuttle))))]
mod tests {
    use super::*;

    #[test]
    fn a_stop_during_a_commit_is_kept_until_the_operation_goes_on() {
        let s = Status::new(Arc::default());
        assert_eq!(s.begin_commit(), Ok(()));
        assert!(!s.stop(Reason::Cancelled), "a commit under way goes on");
        assert!(!s.stop(Reason::TimedOut), "the first reason stays");
        assert_eq!(s.reason(), None);
        assert_eq!(s.begin_commit(), Ok(()));
        s.resume();
        assert_eq!(s.reason(), Some(Reason::Cancelled));
        assert_eq!(s.begin_commit(), Err(Reason::Cancelled));
        s.resume();
        assert_eq!(s.reason(), Some(Reason::Cancelled));

        // Without a stop, `resume` makes the operation stoppable again.
        let s = Status::new(Arc::default());
        assert_eq!(s.begin_commit(), Ok(()));
        s.resume();
        assert!(s.stop(Reason::Terminated));
        assert_eq!(s.reason(), Some(Reason::Terminated));
    }
}
