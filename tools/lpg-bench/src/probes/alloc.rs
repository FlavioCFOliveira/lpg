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
    }
}

/// Closes an interval.
#[must_use]
pub fn end(s: AllocStart) -> AllocDelta {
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
    AllocDelta {
        count: now.alloc_count.wrapping_sub(s.snap.alloc_count),
        bytes,
        freed_bytes,
        peak_bytes,
        peak_available,
        live_blocks,
    }
}

/// Why the deallocation count is not reported (Reporting honesty, rule 3).
pub const FREES_UNAVAILABLE: &str = "mod-alloc 1.1.0 counts no deallocation events (its live-block count nets frees against \
     allocations, and its event count includes reallocations)";

/// Why a peak is not reported.
pub const PEAK_UNAVAILABLE: &str =
    "more than 8 measurement windows were open at once (mod-alloc 1.1.0 WINDOW_SLOTS)";
