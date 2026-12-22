//! Checkpoints (TS-11): steps 1–6, the triggers and the thread
//! `lpg-checkpoint`.
//!
//! 1. **Under the commit latch**: the statistics are written to the
//!    statistics tree as an internal batch of the open group
//!    ([`crate::catalog::stats::save`]); the checkpoint then waits until
//!    every earlier group is durable, closes the open group if a member has
//!    joined it, writes and syncs it itself ([`Wal::write_open_group`]), and
//!    sets the redo point R to its end, the WAL end, and the full-page
//!    horizon to R (TS-10). No member can join the group between the batch
//!    and the close, so the batch lies below R and every later record lies
//!    at or after R, made with the new horizon. R is a group boundary.
//!    Holding the latch over one group write is the cost of fixing R there:
//!    the large path does the same for its commit record (TS-16 L4). A
//!    statistics batch that fails with the database usable (ENOSPC, a
//!    refused memory reservation) is undone and ends the checkpoint without
//!    writing `CONTROL` (TS-11 Statistics batch failure). The open's
//!    checkpoint saves the statistics the same way: before its batch
//!    changes a page, it writes a `CONTROL` slot whose sequence number is
//!    the salt of the batch's frames, since the writer has not started yet
//!    (TS-09 Salt).
//! 2. R is durable once step 1 ends.
//! 3. Every dirty cache slot whose page LSN is durable is written. A slot
//!    whose page LSN is not yet durable was changed after R, and that change
//!    logged a full-page image (TS-10); the checkpoint still waits until the
//!    durable LSN reaches it and visits it again, because the batch that
//!    changed it may be undone and put an older image back, which then must
//!    be written. An undone commit gives its stream bytes back and puts
//!    pages back to older images, so the visits repeat until one wait and
//!    one visit see no undo.
//! 4. `sync_data` of the data file.
//! 5. The next `CONTROL` slot: R, the counters and the clean-shutdown flag.
//! 6. Segments below R are recycled or removed ([`Wal::recycle`]).
//!
//! Each checkpoint also sends the buffer pool's hit and miss counts to the
//! metrics sink ([`super::pool::Pool::publish_metrics`]).
//!
//! Checkpoints run one at a time. Triggers: every 15 minutes or every
//! 100 000 commits, whichever comes first, and when the WAL written since
//! R reaches [`super::engine::CHECKPOINT_WAL_BYTES`] (the thread, woken by
//! the WAL writer, [`Checkpoints::note_wal`]); at clean close and at open
//! (the engine); on request ([`super::engine::Engine::checkpoint`]); at the
//! start of a backup ([`run_held`]).
//!
//! The thread `lpg-checkpoint` also creates WAL segments ahead of use when
//! the WAL writer asks for it ([`Checkpoints::request_precreate`]), so the
//! zero fill of a new segment never runs on the writer thread (task #15,
//! D4).
//!
//! [`Wal::recycle`]: super::wal::Wal::recycle
//! [`Wal::write_open_group`]: super::wal::Wal::write_open_group

use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::control::Control;
use super::engine::{Core, Tuning};
use super::error::Result;
use super::page::PAGE_BYTES;
use crate::obs::names::checkpointing::{
    DURATION, EVENTS, FAILURES, FLUSHED_BYTES, PAGES_WRITTEN, SEGMENTS_RECYCLED, SEGMENTS_REMOVED,
};

/// Figures of one checkpoint.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Stats {
    /// The redo point recorded.
    pub(crate) redo: u64,
    /// The data file's page count at the redo point.
    pub(crate) page_count: u64,
    /// Pages written by step 3.
    pub(crate) pages_written: u64,
    /// Slots whose page LSN step 3 waited for instead of writing them.
    pub(crate) pages_waited: u64,
    /// Segments renamed by step 6.
    pub(crate) recycled: u64,
    /// Segments removed by step 6.
    pub(crate) removed: u64,
    /// Wall time.
    pub(crate) duration: Duration,
}

#[derive(Default)]
struct Trigger {
    stop: bool,
    /// Set by the WAL writer: create the next segment ahead of use.
    precreate: bool,
    /// Set by the WAL writer: the WAL since the redo point reached the
    /// volume trigger.
    volume: bool,
}

/// The checkpoint state of one database.
pub(crate) struct Checkpoints {
    /// Held while a checkpoint runs; the redo point of the last one.
    run: Mutex<u64>,
    trigger: Mutex<Trigger>,
    cv: Condvar,
    /// Commits since the last checkpoint started.
    commits: AtomicU64,
    /// The redo point of the last checkpoint, read by the volume trigger.
    redo: AtomicU64,
    tuning: Tuning,
}

impl Checkpoints {
    /// The state after open, whose `CONTROL` holds redo point `redo`.
    pub(crate) fn new(redo: u64, tuning: Tuning) -> Checkpoints {
        Checkpoints {
            run: Mutex::new(redo),
            trigger: Mutex::new(Trigger::default()),
            cv: Condvar::new(),
            commits: AtomicU64::new(0),
            redo: AtomicU64::new(redo),
            tuning,
        }
    }

    fn trigger(&self) -> MutexGuard<'_, Trigger> {
        self.trigger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts one commit; the commit that reaches the trigger count wakes
    /// the thread.
    pub(crate) fn note_commit(&self) {
        if self.commits.fetch_add(1, Ordering::Relaxed) + 1 == self.tuning.checkpoint_commits {
            let _t = self.trigger();
            self.cv.notify_one();
        }
    }

    /// Called by the WAL writer after each durable group, with the WAL end
    /// `end`: wakes the thread once the WAL written since the redo point
    /// reaches the volume trigger (TS-11 Triggers).
    pub(crate) fn note_wal(&self, end: u64) {
        // Relaxed: a stale redo point only advances or delays one wake-up;
        // the trigger's own latch orders the flag.
        if end.saturating_sub(self.redo.load(Ordering::Relaxed)) >= self.tuning.checkpoint_wal_bytes
        {
            let mut t = self.trigger();
            if !t.volume {
                t.volume = true;
                self.cv.notify_one();
            }
        }
    }

    /// Asks the thread to create the next WAL segment ahead of use
    /// ([`super::wal::Wal::precreate`]).
    pub(crate) fn request_precreate(&self) {
        self.trigger().precreate = true;
        self.cv.notify_one();
    }

    /// Asks the thread to stop.
    pub(crate) fn stop(&self) {
        self.trigger().stop = true;
        self.cv.notify_all();
    }
}

/// Runs one checkpoint (TS-11 steps 1–6). With `clean`, its `CONTROL` slot
/// records a clean shutdown; only clean close passes it.
///
/// # Errors
///
/// [`super::error::Error::Unusable`]; an I/O error, which sets the unusable
/// latch; the WAL writer's failure while step 1 or 3 waits for it; ENOSPC
/// or [`super::error::Error::MemoryLimit`] of the statistics batch, undone,
/// with the database usable and no `CONTROL` written.
pub(crate) fn run(core: &Core, clean: bool) -> Result<Stats> {
    run_with(core, clean, false, false)
}

/// The checkpoint of TS-13 step 8, before the WAL writer runs. A
/// statistics batch first writes a `CONTROL` slot, whose sequence number
/// becomes the salt of its frames (TS-09 Salt).
///
/// # Errors
///
/// As [`run`].
pub(crate) fn run_open(core: &Core) -> Result<Stats> {
    run_with(core, false, false, true)
}

/// Runs one checkpoint at the start of a backup (TS-11 trigger, TS-26
/// backup step 1) and holds WAL recycling at its redo point R: the hold is
/// placed before step 6, under the checkpoint latch, so no checkpoint
/// recycles a segment that holds an LSN at or above R until
/// [`super::wal::Wal::release`]. Returns R in [`Stats::redo`].
///
/// # Errors
///
/// As [`run`]; no hold is left after an error.
pub(crate) fn run_held(core: &Core) -> Result<Stats> {
    run_with(core, false, true, false)
}

/// Gives this open its salt before a group is written: a `CONTROL` slot
/// written now has a sequence number above the salt of every frame on disk
/// (TS-09 Salt). Its redo point is unchanged and it records no clean
/// shutdown. Called before the WAL writer starts.
///
/// SQLite likewise makes new salts durable in a header before the first
/// frame that carries them (R-SQLITE @ `7e4e637` `src/wal.c`,
/// `walRestartHdr` and `sqlite3WalFrames`).
///
/// # Errors
///
/// A failed write or sync of `CONTROL`, which sets the unusable latch.
pub(crate) fn claim_salt(core: &Core) -> Result<()> {
    let mut control = core.control();
    let c = *control.current();
    control.write(Control {
        clean_shutdown: false,
        ..c
    })?;
    core.wal.set_salt(control.sequence());
    Ok(())
}

/// What step 1 fixes.
struct Fixed {
    /// The redo point R.
    redo: u64,
    /// The counters of the last commit below R.
    counters: super::wal::Counters,
    /// The page count at R.
    pages: u64,
}

/// Step 1, under the commit latch: the statistics batch, the close and
/// write of the open group, and the redo point and full-page horizon.
fn fix_redo_point(core: &Core, open: bool) -> Result<Fixed> {
    crate::catalog::stats::reserve(core)?;
    let mut st = core.store().lock();
    core.health.check()?;
    crate::catalog::stats::save(core, &mut st, || {
        if open {
            // The writer has not started, so this open may have no salt yet.
            claim_salt(core)?;
        }
        Ok(())
    })?;
    let log = st.log();
    core.wal.write_open_group(&mut log.group)?;
    let redo = log.group.start();
    log.horizon = redo;
    Ok(Fixed {
        redo,
        counters: log.counters,
        pages: core.data.page_count(),
    })
}

fn run_with(core: &Core, clean: bool, hold: bool, open: bool) -> Result<Stats> {
    let mut prev_redo = core
        .checkpoints
        .run
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    core.health.check()?;
    let started = Instant::now();
    core.checkpoints.commits.store(0, Ordering::Relaxed);
    // Cleared first, so that a checkpoint that fails with the database
    // usable is retried at the writer's next group, not at once; and again
    // once R moved, for a group that saw the old R meanwhile.
    core.checkpoints.trigger().volume = false;
    // Steps 1 and 2.
    let Fixed {
        redo,
        counters,
        pages,
    } = fix_redo_point(core, open)?;
    core.checkpoints.redo.store(redo, Ordering::Relaxed);
    core.checkpoints.trigger().volume = false;
    #[cfg(test)]
    super::wal::TestPoints::run(&core.wal.points.checkpoint_fixed);
    // Step 3. Every slot dirty at the start is written, as PostgreSQL's
    // `BufferSync` writes every buffer dirty when the checkpoint began
    // (R-PG `src/backend/storage/buffer/bufmgr.c:3598-3640`), except a slot
    // whose page LSN is not durable: it was changed after R, which logged
    // its full-page image (TS-10). The skipped slots are visited again once
    // their groups are durable, and written if their page LSN now is: an
    // undo puts pages back to older images and page LSNs, which may be at
    // or below R. So the undo epoch is read before each pass, and the loop
    // ends only after a wait and a revisit during which no commit was
    // undone.
    let mut epoch = core.wal.undo_epoch();
    let mut skipped = Vec::new();
    let mut written = core.pool.checkpoint_pass(None, &mut skipped)?;
    let waited = skipped.len() as u64;
    while let Some(target) = skipped.iter().map(|&(_, lsn)| lsn).max() {
        #[cfg(test)]
        super::wal::TestPoints::run(&core.wal.points.checkpoint_revisit);
        let undone = !core.wal.wait_lsn(target, epoch)?;
        epoch = core.wal.undo_epoch();
        let pages = std::mem::take(&mut skipped);
        written += core.pool.checkpoint_pass(Some(&pages), &mut skipped)?;
        if !undone && core.wal.undo_epoch() == epoch {
            break;
        }
    }
    // Step 4.
    core.data.sync()?;
    // Step 5.
    {
        let mut control = core.control();
        let c = *control.current();
        control.write(Control {
            clean_shutdown: clean,
            redo_point: redo,
            commit_ts: c.commit_ts.max(counters.commit_ts),
            next_element_id: c.next_element_id.max(counters.next_element_id),
            next_catalog_id: c.next_catalog_id.max(counters.next_catalog_id),
            next_token_id: c.next_token_id.max(counters.next_token_id),
            ..c
        })?;
    }
    // Step 6.
    if hold {
        core.wal.hold(redo);
    }
    let used = redo - *prev_redo;
    let recycled = match core.wal.recycle(redo, core.wal.durable_lsn(), used) {
        Ok(r) => r,
        Err(e) => {
            if hold {
                core.wal.release(redo);
            }
            return Err(e);
        }
    };
    *prev_redo = redo;
    let stats = Stats {
        redo,
        page_count: pages,
        pages_written: written,
        pages_waited: waited,
        recycled: recycled.renamed,
        removed: recycled.removed,
        duration: started.elapsed(),
    };
    let sink = &core.sink;
    sink.counter(EVENTS, 1);
    sink.histogram(DURATION, stats.duration.as_nanos() as u64);
    sink.counter(PAGES_WRITTEN, written);
    sink.counter(FLUSHED_BYTES, written * PAGE_BYTES);
    sink.counter(SEGMENTS_RECYCLED, recycled.renamed);
    sink.counter(SEGMENTS_REMOVED, recycled.removed);
    // The pool counts hits and misses without a sink call per access; each
    // checkpoint sends what it counted since the last one (FR-OBS-001), as
    // PostgreSQL's checkpointer reports its pending statistics on each
    // cycle (R-PG `src/backend/postmaster/checkpointer.c:575-577`).
    core.pool.publish_metrics();
    Ok(stats)
}

/// The loop of thread `lpg-checkpoint`: a checkpoint every
/// `checkpoint_interval`, as soon as `checkpoint_commits` commits have been
/// counted, or once the WAL since the redo point reaches
/// `checkpoint_wal_bytes`, until [`Checkpoints::stop`]. After a checkpoint
/// that left the database unusable, the thread only waits for the stop; a
/// checkpoint that failed with the database usable (its statistics batch,
/// undone) is retried at the next trigger.
pub(crate) fn run_thread(core: &Core) {
    let cp = &core.checkpoints;
    let mut last = Instant::now();
    let mut broken = false;
    loop {
        {
            let mut t = cp.trigger();
            loop {
                if t.stop {
                    return;
                }
                if t.precreate && !broken {
                    t.precreate = false;
                    drop(t);
                    core.wal.precreate();
                    t = cp.trigger();
                    continue;
                }
                if !broken {
                    if t.volume
                        || cp.commits.load(Ordering::Relaxed) >= cp.tuning.checkpoint_commits
                    {
                        break;
                    }
                    let elapsed = last.elapsed();
                    if elapsed >= cp.tuning.checkpoint_interval {
                        break;
                    }
                    t = cp
                        .cv
                        .wait_timeout(t, cp.tuning.checkpoint_interval - elapsed)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                } else {
                    t = cp.cv.wait(t).unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
        broken = false;
        if let Err(e) = run(core, false) {
            broken = core.health.is_unusable();
            core.sink.counter(FAILURES, 1);
            tracing::error!(
                target: "lpg::background",
                thread = "lpg-checkpoint",
                error = %e,
                unusable = broken,
                "a checkpoint failed"
            );
        }
        last = Instant::now();
    }
}

#[cfg(test)]
mod tests;
