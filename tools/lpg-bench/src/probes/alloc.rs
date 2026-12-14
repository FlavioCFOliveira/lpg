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
//! The crate is vendored with three patches (`vendor/mod-alloc/VENDORED.md`)
//! and built optimised (rmp #122 DECISION): its probe allocation survives
//! optimisation, counting can be turned off, and live bytes are counted
//! per thread stripe, published to the shared totals once per
//! `mod_alloc::PEAK_BATCH_BYTES` (rmp #217): peaks are exact with one
//! allocating thread and low by less than one batch per thread allocating
//! at once otherwise. The calibration measures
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

/// The allocator state at the start of an interval.
pub struct AllocStart {
    snap: AllocStats,
    window: Option<Profiler>,
    counting: bool,
}

/// The heap use of an interval.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocDelta {
    /// Allocation events: `alloc`, `alloc_zeroed` and `realloc`.
    pub count: u64,
    /// Bytes allocated (a `realloc` counts its growth).
    pub bytes: u64,
    /// Bytes freed: `bytes` minus the change of live bytes.
    pub freed_bytes: u64,
    /// Peak live bytes of the process in the interval; 0 when the window
    /// was unavailable (see `peak_available`).
    pub peak_bytes: u64,
    /// Whether `peak_bytes` was measured.
    pub peak_available: bool,
    /// Change of live blocks (allocations minus frees, `realloc` excluded).
    pub live_blocks: i64,
}

impl AllocDelta {
    /// Adds `o`; peaks add up, to be averaged per run as Lucene averages
    /// its memory columns (`ReportTask.taskReportLine`).
    pub fn add(&mut self, o: &AllocDelta) {
        self.count += o.count;
        self.bytes += o.bytes;
        self.freed_bytes += o.freed_bytes;
        self.peak_bytes += o.peak_bytes;
        self.peak_available &= o.peak_available;
        self.live_blocks += o.live_blocks;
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
    #[allow(clippy::cast_possible_wrap)]
    let live_change = now.current_bytes as i64 - s.snap.current_bytes as i64;
    #[allow(clippy::cast_possible_wrap)]
    let live_blocks = now.live_count as i64 - s.snap.live_count as i64;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    let freed_bytes = (bytes as i64 - live_change).max(0) as u64;
    Ok(AllocDelta {
        count: now.alloc_count.wrapping_sub(s.snap.alloc_count),
        bytes,
        freed_bytes,
        peak_bytes,
        peak_available,
        live_blocks,
    })
}

/// Why the deallocation count is not reported (Reporting honesty, rule 3).
pub const FREES_UNAVAILABLE: &str = "mod-alloc 1.1.0 counts no deallocation events (its live-block count nets frees against \
     allocations, and its event count includes reallocations)";

/// Why a peak is not reported.
pub const PEAK_UNAVAILABLE: &str =
    "more than 8 measurement windows were open at once (mod-alloc 1.1.0 WINDOW_SLOTS)";
