//! Ordered parallel work over the batches of an import (TS-26 Workers;
//! rmp #216).
//!
//! [`ordered`] runs a function over batches on worker threads and hands
//! the results back in the order the batches were read, so whatever
//! consumes them sees exactly the sequence a single thread would produce:
//! the fast load assigns ordinals, tokens and identifiers in that order.
//! A result is lent to the consumer and then dropped on a worker, the
//! threads that allocated it, not on the consumer's thread: freeing on the
//! consumer cost it 11 % of its samples at 16 workers (rmp #216 FINDING
//! 1891). At most `window` batches are read and not yet dropped, which
//! bounds the memory the caller reserves for them. DuckDB's parallel CSV
//! reader also hands each thread a range of the file and keeps a batch
//! index to restore the order of the results (R-DUCKDB @ `7d751a9`
//! `src/execution/operator/csv_scanner/table_function/global_csv_state.cpp`,
//! `batch_index`; MIT, studied, nothing copied).

use std::collections::BTreeMap;
// `std` directly, not `crate::sync`: no model checker runs these scoped
// threads.
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};

/// Work for a worker: a batch to run, or a result to drop.
enum Job<I, O> {
    Run(u64, I),
    Drop(O),
}

/// What a worker reports: a batch's result, or that a result was dropped.
enum Done<O> {
    Ran(u64, std::thread::Result<O>),
    Dropped,
}

/// Calls `deliver` with `work(batch)` for every batch `next` returns, in
/// the order `next` returns them, `work` running on `workers` threads with
/// at most `window` batches read and not yet dropped; each result is
/// dropped on a worker after `deliver` returns. An error of `next` is
/// returned after the batches read before it are delivered, as a single
/// thread would meet it; at the first error of `deliver` the batches in
/// flight are dropped. A panic of `work` is resumed on the calling thread.
///
/// # Errors
///
/// The first error of `next` or `deliver`.
pub(crate) fn ordered<I, O, E>(
    workers: usize,
    window: usize,
    mut next: impl FnMut() -> Result<Option<I>, E>,
    work: impl Fn(I) -> O + Sync,
    mut deliver: impl FnMut(&mut O) -> Result<(), E>,
) -> Result<(), E>
where
    I: Send,
    O: Send,
{
    let window = window.max(1) as u64;
    let (jobs, job_rx) = channel::<Job<I, O>>();
    let job_rx = Mutex::new(job_rx);
    let (out_tx, results) = channel::<Done<O>>();
    std::thread::scope(|s| {
        for _ in 0..workers.max(1) {
            let out_tx = out_tx.clone();
            let job_rx = &job_rx;
            let work = &work;
            s.spawn(move || {
                loop {
                    let job = job_rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let done = match job {
                        Err(_) => return,
                        // A panic is sent on, so the reader never waits for
                        // a result that will not come.
                        Ok(Job::Run(seq, batch)) => Done::Ran(
                            seq,
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(batch))),
                        ),
                        Ok(Job::Drop(o)) => {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(o);
                            }));
                            Done::Dropped
                        }
                    };
                    if out_tx.send(done).is_err() {
                        return;
                    }
                }
            });
        }
        drop(out_tx);
        let mut sent = 0u64;
        let mut delivered = 0u64;
        let mut dropped = 0u64;
        let mut done = false;
        let mut failed: Option<E> = None;
        let mut early: BTreeMap<u64, O> = BTreeMap::new();
        let r = 'run: loop {
            while !done && sent - dropped < window {
                match next() {
                    Ok(Some(batch)) => {
                        // The workers hold the receiver until `jobs` drops.
                        let _ = jobs.send(Job::Run(sent, batch));
                        sent += 1;
                    }
                    Ok(None) => done = true,
                    Err(e) => {
                        done = true;
                        failed = Some(e);
                    }
                }
            }
            if delivered == sent {
                if done {
                    break Ok(());
                }
                // The window holds only results waiting to be dropped.
                match results.recv() {
                    Ok(Done::Dropped) => dropped += 1,
                    Ok(Done::Ran(seq, Ok(o))) => {
                        early.insert(seq, o);
                    }
                    Ok(Done::Ran(_, Err(p))) => {
                        drop(jobs);
                        std::panic::resume_unwind(p);
                    }
                    Err(_) => unreachable!("the workers live while `jobs` does"),
                }
                continue;
            }
            let mut out = loop {
                if let Some(o) = early.remove(&delivered) {
                    break o;
                }
                match results.recv() {
                    Ok(Done::Ran(seq, Ok(o))) => {
                        early.insert(seq, o);
                    }
                    Ok(Done::Dropped) => dropped += 1,
                    Ok(Done::Ran(_, Err(p))) => {
                        drop(jobs);
                        std::panic::resume_unwind(p);
                    }
                    Err(_) => unreachable!("the workers live while `jobs` does"),
                }
            };
            delivered += 1;
            let r = deliver(&mut out);
            let _ = jobs.send(Job::Drop(out));
            if let Err(e) = r {
                break 'run Err(e);
            }
        };
        drop(jobs);
        r?;
        failed.map_or(Ok(()), Err)
    })
}
