//! The shared latch alone (rmp #22, unverified point 5 of TS-30): one
//! shared acquisition and release of a `std::sync::RwLock`, the type of
//! the buffer pool's latches (TS-08).
//!
//! | Benchmark | Operation | Result check |
//! |---|---|---|
//! | `latch.read` | `read()`, a read of the guarded word, release, by `threads` threads that each do `batch` operations; `on:same`: one latch for all threads, as a hot page; `on:own`: one latch per thread, 128 bytes apart | the words read sum to the operations done |
//!
//! A pool hit takes two such latches: the page-table shard's and the
//! frame's (`src/storage/pool.rs` `read_map`, `Pinned::read`). Twice the
//! time of `latch.read` against the time of `pool.threads` at the same
//! `threads` is therefore the part of a hit that another latch type could
//! reduce, and no more than that part.

use std::hint::black_box;
use std::sync::{PoisonError, RwLock};

use super::{Bench, Cx, Done, Params, expect_eq};
use crate::task::TaskError;

/// A latch alone on its cache lines (two: adjacent-line prefetch).
#[repr(align(128))]
struct Padded(RwLock<u64>);

pub(super) fn make(name: &str, p: &mut Params) -> Option<Result<Box<dyn Bench>, String>> {
    (name == "latch.read").then(|| LatchBench::new(p).map(|b| Box::new(b) as Box<dyn Bench>))
}

struct LatchBench {
    threads: usize,
    latches: Vec<Padded>,
}

impl LatchBench {
    fn new(p: &mut Params) -> Result<LatchBench, String> {
        let threads = p.get("threads", 1usize)?;
        let same = p.choice("on", &["same", "own"], "same")? == "same";
        if threads == 0 {
            return Err("needs threads >= 1".to_owned());
        }
        let n = if same { 1 } else { threads };
        Ok(LatchBench {
            threads,
            latches: (0..n).map(|_| Padded(RwLock::new(1))).collect(),
        })
    }

    fn acquire(latch: &RwLock<u64>, batch: u64) -> u64 {
        let mut sum = 0u64;
        for _ in 0..batch {
            sum += *black_box(latch)
                .read()
                .unwrap_or_else(PoisonError::into_inner);
        }
        sum
    }
}

impl Bench for LatchBench {
    fn prepare(&mut self, cx: &Cx<'_>) -> Result<String, TaskError> {
        let d = self.run(cx, 1_000)?;
        self.after(cx, 1_000, d)?;
        Ok(format!(
            "1000 acquisitions by each of {} threads",
            self.threads
        ))
    }

    fn run(&mut self, _cx: &Cx<'_>, batch: u64) -> Result<Done, TaskError> {
        let latches = &self.latches;
        let sum = std::thread::scope(|s| {
            let hs: Vec<_> = (0..self.threads)
                .map(|t| {
                    let latch = &latches[t % latches.len()].0;
                    s.spawn(move || {
                        // rmp #308: the thread reports its off-CPU time when it ends.
                        let _life = crate::probes::offcpu::Life::start();
                        Self::acquire(latch, batch)
                    })
                })
                .collect();
            hs.into_iter().try_fold(0u64, |sum, h| {
                h.join()
                    .map(|n| sum + n)
                    .map_err(|_| TaskError::Fatal("a latch thread panicked".into()))
            })
        })?;
        Ok(Done {
            ops: batch * self.threads as u64,
            result: sum,
        })
    }

    fn after(&mut self, _cx: &Cx<'_>, batch: u64, done: Done) -> Result<(), TaskError> {
        expect_eq("words read", done.result, batch * self.threads as u64)
    }

    fn reusable(&self) -> bool {
        true
    }
}
