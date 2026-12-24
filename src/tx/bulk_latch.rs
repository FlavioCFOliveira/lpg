//! The latches between a backup and bulk builds (TS-26 Backup; FR-OPS-001).
//!
//! * **Load**, exclusive: held by a backup and by a fast initial load for
//!   their whole run. A load that finds it held waits; a backup fails.
//! * **Install**, shared by the install steps of the builds and exclusive
//!   for a backup: held by a backup for its whole run, and by each step of a
//!   build that writes pages the WAL does not cover and commits their use
//!   ([`crate::storage::btree::bulk`]). A backup waits only for the steps in
//!   progress; such a step waits for a running backup.
//!
//! Load is taken before Install, and Install before the commit latch.
//!
//! **Turns.** Backups made one after the other must not keep the others out
//! for ever. The end of a backup admits the steps that wait at that moment:
//! each of them takes Install even if the next backup has begun meanwhile,
//! and that backup waits for them as for the steps in progress. A step that
//! comes later waits for the later backup. A backup is refused Load while a
//! load waits for it, as it is while one runs. So whoever waits is
//! overtaken by no backup but the one it found.
//!
//! **Stops.** A backup lasts as long as the copy of the data file, so every
//! wait here ends when the waiter's request is stopped, as a wait for a lock
//! does ([`super::lock`]): the waiter checks its status under the mutex
//! before each wait, and a stop sets the status, then calls
//! [`BulkLatches::wake`]. A `std` mutex has no such wait, hence the
//! condition variable. PostgreSQL's condition variables wait the same way:
//! their sleep checks for interrupts each time round its loop
//! (`ConditionVariableTimedSleep`,
//! `src/backend/storage/lmgr/condition_variable.c`).
//!
//! **Release of a stopped build.** A request whose build fails or is stopped
//! while a backup runs cannot release its pages before the backup ends, and
//! does not wait for that: it leaves the build's tree to the backup
//! ([`BulkLatches::step_or_defer`]), which releases it at its end. A crash
//! before that leaves the build's record, whose pages the next open
//! releases, as for any build.

use crate::storage::error::{Error, Result};
use crate::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use crate::tx::status::Reason;

#[derive(Debug, Default)]
struct State {
    /// Whether a backup or a fast load holds Load.
    load: bool,
    /// Whether a backup holds Install, or waits for `installs` to be 0: no
    /// new step starts then, so its wait is bounded by one step of each
    /// running build.
    backup: bool,
    /// The steps that hold Install.
    installs: u32,
    /// The loads that wait for Load.
    loads_waiting: u32,
    /// The steps that wait for the end of the backup that runs.
    steps_waiting: u32,
    /// The steps admitted by the end of a backup that have not taken Install
    /// yet.
    admitted: u32,
    /// How many backups have ended.
    ended: u64,
    /// The trees whose builds the backup releases at its end.
    deferred: Vec<u64>,
}

/// The two latches (module documentation).
#[derive(Debug, Default)]
pub(crate) struct BulkLatches {
    state: Mutex<State>,
    /// Every change that may end a wait wakes all.
    cv: Condvar,
}

/// Load, held.
#[derive(Debug)]
pub(crate) struct LoadGuard<'a>(&'a BulkLatches);

impl Drop for LoadGuard<'_> {
    fn drop(&mut self) {
        self.0.state().load = false;
        self.0.cv.notify_all();
    }
}

/// Install, held by one step.
#[derive(Debug)]
pub(crate) struct InstallGuard<'a>(&'a BulkLatches);

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        self.0.state().installs -= 1;
        self.0.cv.notify_all();
    }
}

impl BulkLatches {
    fn state(&self) -> MutexGuard<'_, State> {
        // The state's updates complete before any call that can panic.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Load, unless it is held or a load waits for it.
    pub(crate) fn try_load(&self) -> Option<LoadGuard<'_>> {
        let mut s = self.state();
        if s.load || s.loads_waiting > 0 {
            return None;
        }
        s.load = true;
        Some(LoadGuard(self))
    }

    /// Load, waiting while it is held.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] if `stopped` returns a reason first.
    pub(crate) fn load(&self, stopped: impl Fn() -> Option<Reason>) -> Result<LoadGuard<'_>> {
        let mut s = self.state();
        s.loads_waiting += 1;
        while s.load {
            if let Some(r) = stopped() {
                s.loads_waiting -= 1;
                return Err(Error::Stopped(r));
            }
            s = self.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        s.loads_waiting -= 1;
        s.load = true;
        Ok(LoadGuard(self))
    }

    /// Install for one step, unless a backup runs.
    pub(crate) fn try_step(&self) -> Option<InstallGuard<'_>> {
        let mut s = self.state();
        if s.backup {
            return None;
        }
        s.installs += 1;
        Some(InstallGuard(self))
    }

    /// Install for one step, waiting for the end of a backup that runs.
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] if `stopped` returns a reason first.
    pub(crate) fn step(&self, stopped: impl Fn() -> Option<Reason>) -> Result<InstallGuard<'_>> {
        let mut s = self.state();
        if s.backup {
            let came = s.ended;
            s.steps_waiting += 1;
            while s.ended == came {
                if let Some(r) = stopped() {
                    s.steps_waiting -= 1;
                    return Err(Error::Stopped(r));
                }
                s = self.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
            s.admitted -= 1;
        }
        s.installs += 1;
        Ok(InstallGuard(self))
    }

    /// Install for one release step of the build of tree `owner`; while a
    /// backup runs, `None`, and the backup releases the build at its end.
    pub(crate) fn step_or_defer(&self, owner: u64) -> Option<InstallGuard<'_>> {
        let mut s = self.state();
        if s.backup {
            s.deferred.push(owner);
            return None;
        }
        s.installs += 1;
        Some(InstallGuard(self))
    }

    /// Lets no new step start. The caller holds Load for a backup, and calls
    /// [`BulkLatches::end_backup`] in every case.
    pub(crate) fn begin_backup(&self) {
        self.state().backup = true;
    }

    /// Waits for the steps in progress and for those the last backup
    /// admitted, after [`BulkLatches::begin_backup`].
    ///
    /// # Errors
    ///
    /// [`Error::Stopped`] if `stopped` returns a reason first.
    pub(crate) fn no_step(&self, stopped: impl Fn() -> Option<Reason>) -> Result<()> {
        let mut s = self.state();
        while s.installs > 0 || s.admitted > 0 {
            if let Some(r) = stopped() {
                return Err(Error::Stopped(r));
            }
            s = self.cv.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        Ok(())
    }

    /// Lets steps start again, those that wait first, and returns the trees
    /// whose builds the caller releases before it gives Load back.
    pub(crate) fn end_backup(&self) -> Vec<u64> {
        let deferred = {
            let mut s = self.state();
            s.backup = false;
            s.ended += 1;
            s.admitted += std::mem::take(&mut s.steps_waiting);
            std::mem::take(&mut s.deferred)
        };
        self.cv.notify_all();
        deferred
    }

    /// Wakes the waiters so that each checks its status again.
    pub(crate) fn wake(&self) {
        // A waiter that has checked its status and not yet waited holds the
        // mutex, so this comes after its wait has begun.
        drop(self.state());
        self.cv.notify_all();
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use super::*;
    use crate::sync::Arc;
    use crate::sync::atomic::{AtomicBool, Ordering};
    use crate::tx::lock::LockTable;
    use crate::tx::status::Status;

    /// A stop racing a step that waits for a backup that never ends: the
    /// step ends stopped, in every interleaving (a lost wake-up is a
    /// deadlock, which loom reports).
    #[test]
    fn loom_a_stop_ends_the_wait_for_a_backup() {
        loom::model(|| {
            let locks: Arc<LockTable> = Arc::default();
            let status = Arc::new(Status::new(locks.clone()));
            locks.bulk.begin_backup();
            let (l, s) = (locks.clone(), status.clone());
            let step = loom::thread::spawn(move || l.bulk.step(|| s.reason()).is_err());
            assert!(status.stop(Reason::Cancelled));
            assert!(step.join().expect("the step's thread"));
        });
    }

    /// A build's release racing the end of a backup: the build is released
    /// by its own thread or by the backup, never by neither.
    #[test]
    fn loom_a_deferred_release_is_never_lost() {
        loom::model(|| {
            let latches: Arc<BulkLatches> = Arc::default();
            latches.begin_backup();
            let l = latches.clone();
            let build = loom::thread::spawn(move || l.step_or_defer(7).is_some());
            let deferred = latches.end_backup();
            let own = build.join().expect("the build's thread");
            assert_eq!(own, deferred.is_empty());
        });
    }

    /// A stop racing the end of the backup the step waits for: the step
    /// takes Install or ends stopped, and in both cases the next backup finds
    /// nobody admitted who never comes.
    #[test]
    fn loom_a_stop_racing_the_end_of_a_backup_leaves_no_admission() {
        loom::model(|| {
            let locks: Arc<LockTable> = Arc::default();
            let status = Arc::new(Status::new(locks.clone()));
            locks.bulk.begin_backup();
            let (l, s) = (locks.clone(), status.clone());
            let step = loom::thread::spawn(move || {
                drop(l.bulk.step(|| s.reason()));
            });
            let stop = loom::thread::spawn(move || status.stop(Reason::Cancelled));
            locks.bulk.end_backup();
            locks.bulk.begin_backup();
            locks.bulk.no_step(|| None).expect("nobody stops it");
            locks.bulk.end_backup();
            step.join().expect("the step's thread");
            assert!(stop.join().expect("the stop's thread"));
            let s = locks.bulk.state();
            assert_eq!((s.installs, s.steps_waiting, s.admitted), (0, 0, 0));
        });
    }

    /// Two backups one after the other with a step that waits for the first:
    /// the step runs before the second copies anything.
    #[test]
    fn loom_a_step_waits_for_one_backup_only() {
        loom::model(|| {
            let latches: Arc<BulkLatches> = Arc::default();
            let ran = Arc::new(AtomicBool::new(false));
            latches.begin_backup();
            let (l, r) = (latches.clone(), ran.clone());
            let step = loom::thread::spawn(move || {
                let _install = l.step(|| None).expect("nobody stops it");
                r.store(true, Ordering::Release);
            });
            latches.end_backup();
            let waited = latches.state().admitted > 0;
            latches.begin_backup();
            latches.no_step(|| None).expect("nobody stops it");
            if waited {
                assert!(ran.load(Ordering::Acquire), "it waits for both");
            }
            latches.end_backup();
            step.join().expect("the step's thread");
        });
    }
}

#[cfg(all(test, not(any(loom, shuttle))))]
mod tests {
    use super::*;
    use crate::test_support::wait_until;

    /// Backups made back to back let a waiting step and a waiting load have
    /// their turn.
    #[test]
    fn back_to_back_backups_do_not_starve_the_waiters() {
        let l = BulkLatches::default();
        std::thread::scope(|s| {
            let backup = l.try_load().unwrap();
            l.begin_backup();
            let step = s.spawn(|| drop(l.step(|| None).unwrap()));
            wait_until("the step waits", || l.state().steps_waiting == 1);
            l.end_backup();
            // The next backup, before the step has woken or after: it waits
            // for the step, which then does not wait for it.
            l.begin_backup();
            l.no_step(|| None).unwrap();
            step.join().unwrap();
            assert!(l.try_step().is_none(), "a later step waits");

            let load = s.spawn(|| l.load(|| None).unwrap());
            wait_until("the load waits", || l.state().loads_waiting == 1);
            l.end_backup();
            drop(backup);
            // It waits, or has it.
            assert!(l.try_load().is_none(), "a backup overtakes the load");
            drop(load.join().unwrap());
            assert!(l.try_load().is_some());
        });
    }

    #[test]
    fn a_backup_excludes_loads_and_steps_and_takes_their_releases() {
        let l = BulkLatches::default();
        let load = l.try_load().unwrap();
        assert!(l.try_load().is_none());
        assert!(matches!(
            l.load(|| Some(Reason::TimedOut)),
            Err(Error::Stopped(Reason::TimedOut))
        ));
        let step = l.step(|| None).unwrap();
        l.begin_backup();
        assert!(l.no_step(|| Some(Reason::Cancelled)).is_err());
        drop(step);
        l.no_step(|| None).unwrap();
        assert!(l.try_step().is_none());
        assert!(l.step(|| Some(Reason::Terminated)).is_err());
        assert!(l.step_or_defer(9).is_none());
        assert_eq!(l.end_backup(), [9]);
        assert!(l.step_or_defer(9).is_some());
        assert_eq!(l.end_backup(), [0u64; 0]);
        drop(load);
        drop(l.load(|| None).unwrap());
    }
}
