//! Ordered parallel conversion of import records (TS-26 Workers; rmp
//! #216).
//!
//! [`ordered`] runs a conversion over batches on worker threads and hands
//! the results back in the order the batches were read, so whatever
//! consumes them sees exactly the sequence a single thread would produce:
//! the fast load assigns ordinals, tokens and identifiers in that order.
//! At most `window` batches are read and not yet consumed, which bounds
//! the memory the caller reserves for them. Kùzu's `COPY FROM` scans its
//! input in morsels on several threads (R-KUZU @ `89f0263`
//! `src/processor/operator/partitioner.cpp`, thread-local partitioning
//! buffers merged afterwards); DuckDB's parallel CSV reader splits a file
//! into ranges scanned by separate threads (R-DUCKDB @ `7d751a9`
//! `src/execution/operator/csv_scanner/`). Both let the output order
//! depend on scheduling where the order does not matter to them; a load
//! needs the input order, so the records are read on one thread, whose
//! CSV tokenizer is the cheap part, and only their conversion runs on
//! the workers.

use std::collections::BTreeMap;
// `std` directly, not `crate::sync`: no model checker runs these scoped
// threads.
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};

/// Calls `deliver` with `work(batch)` for every batch `next` returns, in
/// the order `next` returns them, `work` running on `workers` threads with
/// at most `window` batches read and not yet delivered. Stops at the first
/// error of `next` or `deliver`; the batches in flight are then dropped. A
/// panic of `work` is resumed on the calling thread.
///
/// # Errors
///
/// The first error of `next` or `deliver`.
pub(crate) fn ordered<I, O, E>(
    workers: usize,
    window: usize,
    mut next: impl FnMut() -> Result<Option<I>, E>,
    work: impl Fn(I) -> O + Sync,
    mut deliver: impl FnMut(O) -> Result<(), E>,
) -> Result<(), E>
where
    I: Send,
    O: Send,
{
    let window = window.max(1) as u64;
    let (jobs, job_rx) = channel::<(u64, I)>();
    let job_rx = Mutex::new(job_rx);
    let (out_tx, results) = channel::<(u64, std::thread::Result<O>)>();
    std::thread::scope(|s| {
        for _ in 0..workers.max(1) {
            let out_tx = out_tx.clone();
            let job_rx = &job_rx;
            let work = &work;
            s.spawn(move || {
                loop {
                    let job = job_rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((seq, batch)) = job else {
                        return;
                    };
                    // A panic is sent on, so the reader never waits for a
                    // result that will not come.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(batch)));
                    if out_tx.send((seq, r)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(out_tx);
        let mut sent = 0u64;
        let mut delivered = 0u64;
        let mut done = false;
        let mut early: BTreeMap<u64, O> = BTreeMap::new();
        let r = 'run: loop {
            while !done && sent - delivered < window {
                match next() {
                    Ok(Some(batch)) => {
                        // The workers hold the receiver until `jobs` drops.
                        let _ = jobs.send((sent, batch));
                        sent += 1;
                    }
                    Ok(None) => done = true,
                    Err(e) => break 'run Err(e),
                }
            }
            if delivered == sent {
                break Ok(());
            }
            let out = loop {
                if let Some(o) = early.remove(&delivered) {
                    break o;
                }
                match results.recv() {
                    Ok((seq, Ok(o))) => {
                        early.insert(seq, o);
                    }
                    Ok((_, Err(p))) => {
                        drop(jobs);
                        std::panic::resume_unwind(p);
                    }
                    Err(_) => unreachable!("the workers live while `jobs` does"),
                }
            };
            delivered += 1;
            if let Err(e) = deliver(out) {
                break Err(e);
            }
        };
        drop(jobs);
        r
    })
}
