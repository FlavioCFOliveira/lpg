//! Heap allocations from the counting global allocator (TS-30 Benchmark
//! framework, Measurement model; rmp #115).
//!
//! The allocator is `mod_alloc::ModAlloc` (mod-alloc 1.1.0, Apache-2.0),
//! installed as the global allocator of `lpg-bench` (`lib.rs`), since
//! `unsafe` is forbidden here and a `GlobalAlloc` needs it (rmp #115
//! DECISION). It counts the whole process with striped relaxed atomics:
//! allocation events (`alloc`, `alloc_zeroed` and `realloc`), bytes
//! allocated (a `realloc` adds its growth), live bytes and live blocks, and
//! a peak of live bytes per measurement window (`Profiler`), at most 8
//! windows at once (mod-alloc `WINDOW_SLOTS`). The deallocation count is
//! not kept by the crate, so it is reported unavailable; the bytes freed
//! are exact: bytes allocated minus the change of live bytes.
//!
//! The crate is vendored with four patches (`vendor/mod-alloc/VENDORED.md`)
//! and built optimised (rmp #122 DECISION): its probe allocation survives
//! optimisation, counting can be turned off, live bytes are counted
//! per thread stripe, published to the shared totals once per
//! `mod_alloc::PEAK_BATCH_BYTES` (rmp #217): peaks are exact with one
//! allocating thread and low by less than one batch per thread allocating
//! at once otherwise; and a thread can count its allocations aside
//! (rmp #246).
//!
//! **Framework allocations** (rmp #246). The executor counts its own work
//! aside on its threads ([`framework`]): the probes, the hooks, the
//! statistics and spool, and the tasks' set-up and tear-down; only the
//! task logic counts in the main counters ([`measured`]). A window's
//! `count` and `bytes` are therefore the allocations of the measured code
//! (lpg, the task logic, and every thread they run), and the framework's
//! allocations inside the window are their own figure (`framework_count`,
//! `framework_bytes`), never subtracted from anything. Live bytes and
//! peaks count every block of the process, the framework's included.
//!
//! The calibration measures
//! the counting overhead per allocation with it ([`pair_ns`]), and the
//! property `alloc.count=false` times a run without counting ([`stop_counting`]):
//! every allocation figure of such a run is unavailable, with the reason.

use std::sync::atomic::{AtomicUsize, Ordering};

use mod_alloc::{AllocStats, Profiler};

/// The windows mod-alloc 1.1.0 keeps at once (`WINDOW_SLOTS`).
pub const WINDOWS: usize = 8;

/// Windows this process holds open; a ninth would silently report the
/// lifetime peak, so it is not opened and its peak is unavailable.
static OPEN_WINDOWS: AtomicUsize = AtomicUsize::new(0);

/// Restores the calling thread's previous counting mode when dropped
/// ([`framework`], [`measured`]).
#[must_use = "the mode holds until the scope is dropped"]
pub struct Scope {
    prev: bool,
}

impl Drop for Scope {
    fn drop(&mut self) {
        mod_alloc::set_aside(self.prev);
    }
}

/// Counts the calling thread's allocations as the framework's until the
/// scope ends (module documentation, Framework allocations).
pub fn framework() -> Scope {
    Scope {
        prev: mod_alloc::set_aside(true),
    }
}

/// Counts the calling thread's allocations as the measured code's until
/// the scope ends: the task logic inside a [`framework`] scope.
pub fn measured() -> Scope {
    Scope {
        prev: mod_alloc::set_aside(false),
    }
}

/// The allocator state at the start of an interval.
pub struct AllocStart {
    snap: AllocStats,
    window: Option<Profiler>,
    counting: bool,
}

/// The heap use of an interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocDelta {
    /// Allocation events of the measured code: `alloc`, `alloc_zeroed`
    /// and `realloc` (module documentation, Framework allocations).
    pub count: u64,
    /// Bytes the measured code allocated (a `realloc` counts its growth).
    pub bytes: u64,
    /// Allocation events of the framework inside the interval.
    pub framework_count: u64,
    /// Bytes the framework allocated inside the interval.
    pub framework_bytes: u64,
    /// Bytes freed in the interval by any code: `bytes` +
    /// `framework_bytes` minus the change of live bytes.
    pub freed_bytes: u64,
    /// Live bytes of the process at the start of the interval (rmp #275).
    pub start_bytes: u64,
    /// Peak live bytes of the process in the interval (absolute: it
    /// includes `start_bytes`); 0 when the window was unavailable (see
    /// `peak_available`).
    pub peak_bytes: u64,
    /// Whether `peak_bytes` was measured.
    pub peak_available: bool,
    /// Change of live blocks (allocations minus frees, `realloc` excluded).
    pub live_blocks: i64,
    /// Threads that could allocate in the window (rmp #275; the largest
    /// over aggregated runs), 0 when unknown: with more than one, the peak
    /// is exact only to [`PEAK_RESOLUTION_BYTES`] per thread.
    pub peak_threads: u64,
    /// Runs whose peak above their start is below their counting
    /// resolution, or whose thread count is unknown (rmp #275).
    pub peak_unresolved_runs: u64,
}

/// The allocator's counting resolution per thread (rmp #275):
/// `mod_alloc::PEAK_BATCH_BYTES` (rmp #217). A thread publishes its live
/// bytes to the shared total once its unpublished change reaches this
/// much, so with several threads allocating or freeing at once a window's
/// peak is off by less than this much per thread.
pub const PEAK_RESOLUTION_BYTES: u64 = mod_alloc::PEAK_BATCH_BYTES;

impl AllocDelta {
    /// Adds `o`; peaks add up, to be averaged per run as Lucene averages
    /// its memory columns (`ReportTask.taskReportLine`).
    pub fn add(&mut self, o: &AllocDelta) {
        self.count += o.count;
        self.bytes += o.bytes;
        self.framework_count += o.framework_count;
        self.framework_bytes += o.framework_bytes;
        self.freed_bytes += o.freed_bytes;
        self.start_bytes += o.start_bytes;
        self.peak_bytes += o.peak_bytes;
        self.peak_available &= o.peak_available;
        self.live_blocks += o.live_blocks;
        self.peak_threads = self.peak_threads.max(o.peak_threads);
        self.peak_unresolved_runs += o.peak_unresolved_runs;
    }

    /// The counting resolution of the peak (rmp #275): 0 with one thread
    /// (the peak is exact), else [`PEAK_RESOLUTION_BYTES`] per thread.
    #[must_use]
    pub fn peak_resolution_bytes(&self) -> u64 {
        if self.peak_threads <= 1 {
            0
        } else {
            PEAK_RESOLUTION_BYTES.saturating_mul(self.peak_threads)
        }
    }

    /// Records the threads that could allocate in this run's window
    /// (`None`: unknown), and whether its peak above start is at or above
    /// the counting resolution they give (rmp #275).
    pub fn set_resolution(&mut self, threads: Option<u64>) {
        self.peak_threads = threads.unwrap_or(0);
        let resolved = match threads {
            None => false,
            Some(_) => self.peak_above_start() >= self.peak_resolution_bytes(),
        };
        self.peak_unresolved_runs = u64::from(self.peak_available && !resolved);
    }

    /// The peak above the start (summed over aggregated runs), or why it
    /// is not measured: no window ([`PEAK_UNAVAILABLE`]), or a run's peak
    /// below the allocator's counting resolution, which is never printed
    /// as a value (rmp #275: a `0` there is false).
    ///
    /// # Errors
    ///
    /// [`PEAK_UNAVAILABLE`], [`PEAK_BELOW_RESOLUTION`] or
    /// [`PEAK_THREADS_UNKNOWN`]: for an aggregate, when any of its runs is
    /// so.
    pub fn peak_above_start_measured(&self) -> Result<u64, String> {
        if !self.peak_available {
            return Err(PEAK_UNAVAILABLE.to_owned());
        }
        if self.peak_unresolved_runs > 0 {
            return Err(if self.peak_threads == 0 {
                PEAK_THREADS_UNKNOWN.to_owned()
            } else {
                PEAK_BELOW_RESOLUTION.to_owned()
            });
        }
        Ok(self.peak_above_start())
    }

    /// The peak above the live bytes at the start (rmp #275): what the
    /// interval added to the process's heap at its highest, measured as
    /// the window's peak minus its start level (both read by the
    /// allocator; summed over aggregated runs like the peak itself).
    #[must_use]
    pub fn peak_above_start(&self) -> u64 {
        self.peak_bytes.saturating_sub(self.start_bytes)
    }
}

/// Why every allocation figure of a run is unavailable when it does not
/// count (`alloc.count=false`).
pub const NOT_COUNTED: &str = "alloc.count=false: this run times without the counting allocator, so it counts \
     no allocation";

/// Whether allocation events are counted (they are unless
/// [`stop_counting`] ran).
#[must_use]
pub fn counting() -> bool {
    mod_alloc::counting()
}

/// Stops counting for the rest of the process (`alloc.count=false`): the
/// allocator then adds one relaxed load per call to the system allocator.
/// The installed allocator is found first, while counting is on, so that
/// the switch never hides it.
pub fn stop_counting() {
    drop(Profiler::start());
    mod_alloc::set_counting(false);
}

/// The time of one 64-byte allocation and its free, ns: the median of
/// `samples` batches of `pairs` pairs, counted or not. With `threads` > 1,
/// each batch runs `pairs` pairs on each of `threads` threads started
/// together (a barrier), each timing its own loop, and the batch's figure
/// is their mean: the threads allocate at once, as a parallel task's do.
/// Counting is switched off only around the uncounted batches, whose
/// blocks (the pairs', the threads' own) are all freed before it is
/// switched back, so the live counters do not drift; the caller runs it
/// while no other thread of the process allocates (the calibration,
/// before any task).
#[must_use]
pub fn pair_ns(threads: usize, pairs: u64, samples: usize, counted: bool) -> f64 {
    fn batch(pairs: u64) -> u64 {
        let t0 = super::mono_ns();
        for _ in 0..pairs {
            let v: Vec<u8> = Vec::with_capacity(std::hint::black_box(64));
            std::hint::black_box(&v);
            drop(v);
        }
        super::mono_ns() - t0
    }
    let was = mod_alloc::counting();
    let mut v = Vec::with_capacity(samples);
    for _ in 0..samples {
        if !counted {
            mod_alloc::set_counting(false);
        }
        let ns = if threads <= 1 {
            batch(pairs)
        } else {
            let start = std::sync::Barrier::new(threads);
            let total: u64 = std::thread::scope(|s| {
                let hs: Vec<_> = (0..threads)
                    .map(|_| {
                        s.spawn(|| {
                            start.wait();
                            batch(pairs)
                        })
                    })
                    .collect();
                hs.into_iter().map(|h| h.join().unwrap_or(0)).sum()
            });
            total / threads as u64
        };
        mod_alloc::set_counting(was);
        #[allow(clippy::cast_precision_loss)]
        v.push(ns as f64 / pairs.max(1) as f64);
    }
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// Opens an interval.
#[must_use]
pub fn start() -> AllocStart {
    let window = if OPEN_WINDOWS.fetch_add(1, Ordering::Relaxed) < WINDOWS {
        Some(Profiler::start())
    } else {
        OPEN_WINDOWS.fetch_sub(1, Ordering::Relaxed);
        None
    };
    AllocStart {
        snap: crate::ALLOCATOR.snapshot(),
        window,
        counting: counting(),
    }
}

/// Closes an interval; [`NOT_COUNTED`] when counting was off at its start
/// or its end.
///
/// # Errors
///
/// [`NOT_COUNTED`].
pub fn end(s: AllocStart) -> Result<AllocDelta, String> {
    if !s.counting || !counting() {
        if s.window.is_some() {
            OPEN_WINDOWS.fetch_sub(1, Ordering::Relaxed);
        }
        return Err(NOT_COUNTED.to_owned());
    }
    let (peak_bytes, peak_available) = match s.window {
        Some(w) => {
            let p = w.stop().peak_bytes;
            OPEN_WINDOWS.fetch_sub(1, Ordering::Relaxed);
            (p, true)
        }
        None => (0, false),
    };
    let now = crate::ALLOCATOR.snapshot();
    let bytes = now.total_bytes.wrapping_sub(s.snap.total_bytes);
    let framework_bytes = now.aside_total_bytes.wrapping_sub(s.snap.aside_total_bytes);
    #[allow(clippy::cast_possible_wrap)]
    let live_change = now.current_bytes as i64 - s.snap.current_bytes as i64;
    #[allow(clippy::cast_possible_wrap)]
    let live_blocks = now.live_count as i64 - s.snap.live_count as i64;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    let freed_bytes = (bytes.wrapping_add(framework_bytes) as i64 - live_change).max(0) as u64;
    Ok(AllocDelta {
        count: now.alloc_count.wrapping_sub(s.snap.alloc_count),
        bytes,
        framework_count: now.aside_alloc_count.wrapping_sub(s.snap.aside_alloc_count),
        framework_bytes,
        freed_bytes,
        start_bytes: s.snap.current_bytes,
        peak_bytes,
        peak_available,
        live_blocks,
        // Set by the probes from the window's threads (`set_resolution`);
        // until then, unknown.
        peak_threads: 0,
        peak_unresolved_runs: u64::from(peak_available),
    })
}

/// Why the deallocation count is not reported (Reporting honesty, rule 3).
pub const FREES_UNAVAILABLE: &str = "mod-alloc 1.1.0 counts no deallocation events (its live-block count nets frees against \
     allocations, and its event count includes reallocations)";

/// Why a peak above start below the counting resolution is not reported
/// (rmp #275, FINDING 2388).
pub const PEAK_BELOW_RESOLUTION: &str = "below the allocator's counting resolution (64 KiB x N threads, N the threads alive \
     in the run's window): each thread publishes its live bytes every 64 KiB \
     (mod_alloc::PEAK_BATCH_BYTES, rmp #217), so a smaller rise is not measured, and it is not \
     printed as 0";

/// Why a peak above start is not reported when the window's threads are
/// unknown (rmp #275).
pub const PEAK_THREADS_UNKNOWN: &str = "the process's threads could not be read (/proc/self/status), so the allocator's \
     counting resolution (64 KiB x N threads) of the peak is unknown";

/// Why a peak is not reported.
pub const PEAK_UNAVAILABLE: &str =
    "more than 8 measurement windows were open at once (mod-alloc 1.1.0 WINDOW_SLOTS)";
