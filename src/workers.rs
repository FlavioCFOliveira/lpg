//! The process-wide worker pool (rmp #241; TS-25 Parallelism).
//!
//! One rayon-core `ThreadPool` (MIT OR Apache-2.0) of
//! `std::thread::available_parallelism()` OS threads, named
//! `lpg-worker-<i>`, created at its first use and kept for the life of
//! the process. Every parallel part of the crate that runs on it creates
//! no thread of its own: the algorithm scheduler's block tasks
//! (`crate::algo::sched`), the projection build's scans, sorts and merges
//! (`crate::algo::projection`, `crate::tx::parscan`,
//! `crate::storage::sort`) and the bulk import's sorts.
//! `available_parallelism` honours the process's CPU affinity mask and
//! cgroup CPU quota on Linux (Rust `std::thread::available_parallelism`
//! documentation), so the pool fits the hardware the process may use, not
//! a constant. If its threads cannot start, the callers run their work on
//! the calling thread, and a later call tries to start the pool again
//! (rmp #241 review: a transient failure must not disable parallelism for
//! the life of the process).
//!
//! **No task blocks on a thread outside the pool.** A task waits only for
//! the CPU, for I/O, for a lock held for a bounded step, or for the tasks
//! of a scope it opened (whose wait runs other tasks). A pipeline stage
//! that must wait for its consumer (a scan ahead of the statement that
//! delivers its chunks, a merge ahead of its reader) ends its task
//! instead, and its consumer starts the next task when it has room. A
//! task blocked on its consumer would hold a pool thread, and the
//! consumer, waiting in turn on tasks that find no free thread, would
//! never resume.
//!
//! **Task budgets** ([`Tasks`]). A request that runs several stages at
//! once (a projection build: scan chunks, sort parts, range writers,
//! merges ahead) shares one budget of tokens, as many as the tasks it may
//! run at once: every spawn takes a token first, and the task returns it
//! when it ends. Spawns come from the request's own thread, outside the
//! pool; a spawn that finds no token is deferred, and that thread does
//! the work itself or delivers what it already has. No pool task ever
//! waits for a token.
//!
//! **Caller runs** (rmp #241 round 2). A parallel call runs one share of
//! its work on the calling thread and spawns tasks for the rest only
//! ([`run_shared`]), so a call of one task touches the pool not at all,
//! and a call of `k` wakes at most `k - 1` pool threads through its
//! spawns: rayon-core lets an idle thread yield 32 rounds before it
//! sleeps, and wakes up to two sleepers each time a thread finds work
//! (rayon-core 1.13.0 `src/sleep/mod.rs:56-108`,
//! `src/sleep/counters.rs:165-168`), so every spawn that finds no work
//! costs a thread's spinning.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// The pool (module documentation); `None` if its threads could not
/// start now, in which case the callers run their work on the calling
/// thread and a later call tries again.
pub(crate) fn pool() -> Option<&'static rayon_core::ThreadPool> {
    static POOL: std::sync::OnceLock<rayon_core::ThreadPool> = std::sync::OnceLock::new();
    static START: Mutex<()> = Mutex::new(());
    #[cfg(test)]
    if NO_POOL.with(std::cell::Cell::get) {
        return None;
    }
    if let Some(p) = POOL.get() {
        return Some(p);
    }
    // One thread starts the pool at a time; a failed start leaves the
    // cell empty for the next call.
    let _one = START.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(p) = POOL.get() {
        return Some(p);
    }
    let build = || {
        rayon_core::ThreadPoolBuilder::new()
            .num_threads(
                std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            )
            .thread_name(|i| format!("lpg-worker-{i}"))
            .build()
            .ok()
    };
    // The pool lives as long as the process; counted on the first
    // caller's thread it would never be returned (the allocation counter
    // is per thread).
    #[cfg(test)]
    let built = {
        let mut out = None;
        allocation_counter::opt_out(|| out = build());
        if FAIL_STARTS.with(std::cell::Cell::get) > 0 {
            FAIL_STARTS.with(|c| c.set(c.get() - 1));
            out = None;
        }
        out
    };
    #[cfg(not(test))]
    let built = build();
    let p = built?;
    Some(POOL.get_or_init(|| p))
}

/// Tests: the next task [`run_shared`] spawns panics.
#[cfg(test)]
pub(crate) static PANIC_ONE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
std::thread_local! {
    /// Tests: the next this many pool starts on this thread fail, as a
    /// start whose threads cannot be created does (only before the pool
    /// exists).
    pub(crate) static FAIL_STARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Tests: while set, this thread sees no pool, as when its threads
    /// cannot start.
    pub(crate) static NO_POOL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Checks, in debug builds, that the calling thread is not a pool
/// thread. A caller that blocks on a channel for the results of pool
/// tasks (`ParScan::run`, `projection::ordered`, `Prefetched`) must not
/// run on the pool: rayon-core queues a task spawned from a pool thread on
/// that thread's own deque, so a blocked pool thread would hold the task
/// it waits for (with one thread, at once).
pub(crate) fn debug_assert_outside_pool() {
    debug_assert!(
        rayon_core::current_thread_index().is_none(),
        "a consumer of pool tasks must not run on a pool thread (src/workers.rs)"
    );
}

/// The most tasks of one request that run at once: `requested`, at most
/// the pool's threads (1 without a pool), at least one. A request above
/// the pool's size would only queue tasks and hold their buffers.
pub(crate) fn cap(requested: usize) -> usize {
    let threads = pool().map_or(1, rayon_core::ThreadPool::current_num_threads);
    requested.clamp(1, threads)
}

/// A budget of tasks shared by the stages of one request (module
/// documentation, Task budgets): at most [`Tasks::limit`] tokens are out
/// at once.
#[derive(Clone, Debug)]
pub(crate) struct Tasks(Arc<TaskState>);

#[derive(Debug)]
struct TaskState {
    limit: usize,
    out: Mutex<usize>,
    freed: Condvar,
    /// The most tokens out at once.
    peak: AtomicUsize,
}

/// A task's token ([`Tasks`]): returned when dropped.
#[derive(Debug)]
pub(crate) struct Token(Arc<TaskState>);

impl Tasks {
    /// A budget of `limit` tasks at once (0 is taken as 1).
    pub(crate) fn new(limit: usize) -> Tasks {
        Tasks(Arc::new(TaskState {
            limit: limit.max(1),
            out: Mutex::new(0),
            freed: Condvar::new(),
            peak: AtomicUsize::new(0),
        }))
    }

    /// The most tasks at once.
    pub(crate) fn limit(&self) -> usize {
        self.0.limit
    }

    /// A token if fewer than [`Tasks::limit`] are out; `None` otherwise.
    pub(crate) fn try_take(&self) -> Option<Token> {
        let mut out = self.0.out.lock().unwrap_or_else(PoisonError::into_inner);
        if *out >= self.0.limit {
            return None;
        }
        *out += 1;
        // Relaxed: a statistic, read after the tasks ended.
        self.0.peak.fetch_max(*out, Ordering::Relaxed);
        Some(Token(Arc::clone(&self.0)))
    }

    /// A token, waiting until one is returned. Only for a thread outside
    /// the pool whose budget's tokens are all held by tasks that end
    /// without it (module documentation).
    pub(crate) fn take(&self) -> Token {
        debug_assert_outside_pool();
        let mut out = self.0.out.lock().unwrap_or_else(PoisonError::into_inner);
        while *out >= self.0.limit {
            out = self
                .0
                .freed
                .wait(out)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *out += 1;
        self.0.peak.fetch_max(*out, Ordering::Relaxed);
        Token(Arc::clone(&self.0))
    }

    /// The most tokens that were out at once (tests: the build probe).
    #[cfg(test)]
    pub(crate) fn peak(&self) -> usize {
        self.0.peak.load(Ordering::Relaxed)
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        let mut out = self.0.out.lock().unwrap_or_else(PoisonError::into_inner);
        *out -= 1;
        drop(out);
        self.0.freed.notify_one();
    }
}

/// Runs `body(w)` for workers `w` in `0..k`: worker 0 on the calling
/// thread, the others as tasks of the pool, each spawned only with a
/// token of `tasks` (every worker when `tasks` is `None`), and waits for
/// them (module documentation, Caller runs). Workers that find no token,
/// or no pool, are not started: `body` must share its work through a
/// counter, so that the workers that run do all of it. Returns the
/// number of workers that ran. Each task enters the calling thread's
/// statement (TS-08 Reuse accounting) and holds its token until it ends.
///
/// # Panics
///
/// A panic of `body` is resumed on this thread once every task ended.
pub(crate) fn run_shared(k: usize, tasks: Option<&Tasks>, body: impl Fn(usize) + Sync) -> usize {
    let k = k.max(1);
    let pool = match k {
        1 => None,
        _ => pool(),
    };
    let Some(pool) = pool else {
        body(0);
        return 1;
    };
    let statement = crate::storage::counters::statement();
    let body = &body;
    pool.in_place_scope(|s| {
        let mut ran = 1;
        for w in 1..k {
            let token = match tasks {
                Some(t) => match t.try_take() {
                    Some(tok) => Some(tok),
                    None => break,
                },
                None => None,
            };
            let task = move |_: &rayon_core::Scope<'_>| {
                let _statement = crate::storage::counters::enter_statement(statement);
                #[cfg(test)]
                assert!(
                    !PANIC_ONE.swap(false, Ordering::SeqCst),
                    "a test panic in a worker"
                );
                body(w);
                drop(token);
            };
            // The allocation counter is per thread. What `spawn` allocates
            // here, a box and at times a block of the pool's queue, is freed
            // on a pool thread and would stay on this thread's count for ever
            // (rmp #416). The task runs, and is counted, on the pool's thread.
            #[cfg(test)]
            allocation_counter::opt_out(|| s.spawn(task));
            #[cfg(not(test))]
            s.spawn(task);
            ran += 1;
        }
        body(0);
        ran
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A budget hands out at most its limit of tokens; a returned token
    /// can be taken again; the peak is the most out at once.
    #[test]
    fn a_budget_bounds_its_tokens() {
        let t = Tasks::new(2);
        let a = t.try_take().expect("one");
        let b = t.try_take().expect("two");
        assert!(t.try_take().is_none());
        drop(a);
        let c = t.take();
        assert!(t.try_take().is_none());
        drop((b, c));
        assert_eq!(t.peak(), 2);
        assert_eq!(Tasks::new(0).limit(), 1);
    }

    /// `run_shared` runs worker 0 on the calling thread, never more tasks
    /// at once than its budget's tokens, and every unit of shared work
    /// once.
    #[test]
    fn shared_runs_bound_their_tasks() {
        for limit in [1, 2, 4] {
            let t = Tasks::new(limit);
            let held = t.try_take();
            let next = AtomicUsize::new(0);
            let done = AtomicUsize::new(0);
            let caller = std::thread::current().id();
            let on_caller = AtomicUsize::new(0);
            let ran = run_shared(8, Some(&t), |w| {
                if w == 0 {
                    assert_eq!(std::thread::current().id(), caller);
                    on_caller.fetch_add(1, Ordering::Relaxed);
                }
                while next.fetch_add(1, Ordering::Relaxed) < 100 {
                    done.fetch_add(1, Ordering::Relaxed);
                }
            });
            assert_eq!(done.into_inner(), 100);
            assert_eq!(on_caller.into_inner(), 1);
            // One token is held here, so `limit - 1` tasks at once at most
            // (a token a task returned may start another).
            assert!((1..=8).contains(&ran), "{ran} workers");
            assert!(t.peak() <= limit, "peak {}, limit {limit}", t.peak());
            drop(held);
        }
    }

    /// A failed start does not stay cached: the next call starts the
    /// pool (rmp #241 review). Only observable before the pool exists,
    /// so the test checks the retry only on a fresh process's first use.
    #[test]
    fn a_failed_start_is_tried_again() {
        FAIL_STARTS.with(|c| c.set(1));
        let first = pool();
        FAIL_STARTS.with(|c| c.set(0));
        // Either the pool already existed (another test started it) or
        // the first start failed; the next call returns it.
        assert!(pool().is_some(), "the pool starts on a later call");
        if first.is_none() {
            assert_eq!(cap(4), 4.min(pool().unwrap().current_num_threads()));
        }
    }
}
