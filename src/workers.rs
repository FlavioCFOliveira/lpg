//! The process-wide worker pool (rmp #241; TS-25 Parallelism).
//!
//! One rayon-core `ThreadPool` (MIT OR Apache-2.0) of
//! `std::thread::available_parallelism()` OS threads, named
//! `lpg-algo-<i>`, created at its first use and kept for the life of the
//! process. Every parallel part of the crate that runs on it creates no
//! thread of its own: the algorithm scheduler's block tasks
//! (`crate::algo::sched`), and the projection build's scans, sorts and
//! merges (`crate::algo::projection`, `crate::tx::parscan`,
//! `crate::storage::sort`). `available_parallelism` honours the
//! process's CPU affinity mask and cgroup CPU quota on Linux (Rust
//! `std::thread::available_parallelism` documentation), so the pool fits
//! the hardware the process may use, not a constant.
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

/// The pool (module documentation); `None` if its threads could not
/// start, in which case the callers run their work on the calling thread.
pub(crate) fn pool() -> Option<&'static rayon_core::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon_core::ThreadPool>> = std::sync::OnceLock::new();
    let build = || {
        rayon_core::ThreadPoolBuilder::new()
            .num_threads(
                std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
            )
            .thread_name(|i| format!("lpg-algo-{i}"))
            .build()
            .ok()
    };
    POOL.get_or_init(|| {
        // The pool lives as long as the process; counted on the first
        // caller's thread it would never be returned (the allocation
        // counter is per thread).
        #[cfg(test)]
        {
            let mut out = None;
            allocation_counter::opt_out(|| out = Some(build()));
            out.expect("the build ran")
        }
        #[cfg(not(test))]
        build()
    })
    .as_ref()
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
