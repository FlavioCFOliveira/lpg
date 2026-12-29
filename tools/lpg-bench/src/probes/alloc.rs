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
//! The crate is vendored with eight patches (`vendor/mod-alloc/VENDORED.md`)
//! and built optimised (rmp #122 DECISION): its probe allocation survives
//! optimisation, counting can be turned off, live bytes are counted
//! per thread stripe, published to the shared totals once per
//! `mod_alloc::PEAK_BATCH_BYTES` (rmp #217; 4 KiB since rmp #277), a
//! thread can count its allocations aside (rmp #246), each window
//! reports the stripes that counted an allocation event inside it
//! (rmp #277): a window's peak is within one batch per such stripe of
//! the true peak, and exact with one; and every thread can count aside
//! at once (rmp #291).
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
//! **Framework work on lpg's threads** (rmp #291). A framework section
//! can make lpg work on threads the framework does not own: `GraphDigest`
//! exports the graph again in its tear-down, a micro benchmark's
//! `prepare` opens engines and loads them, closing a task releases its
//! database. While such a section runs and no measured code can run on
//! another thread (the executor's serial sections), every thread counts
//! aside ([`framework_all`], vendored patch 6) until the section ends,
//! which it does before any measured window opens. lpg's own background
//! threads that allocate during such a section are then counted as the
//! framework's too. When measured code can run on another thread
//! (parallel and background tasks), only the framework's own threads
//! count aside, and the rows whose windows held such a section say so.
//!
//! **Thread start-up** (rmp #302). std's start-up of a thread allocates
//! before the thread runs any code of the framework (a process-wide map of
//! thread stacks, `thread_info::set_current_info`). When the executor
//! starts a framework thread while no measured code can run elsewhere, it
//! holds every thread's counting aside from before the spawn until the new
//! thread counts its own aside; otherwise (the clones of a rate-paced
//! parallel block of several threads, threads started by a parallel or
//! background task's thread) those allocations count as the measured
//! code's.
//!
//! **Start-up counted as measured** (rmp #333). In the second case each
//! framework thread reads, at its first instruction, the allocations it
//! counted in the main counters so far (vendored patch 8): exactly its
//! std start-up's, since no code of the framework ran on it before
//! ([`note_start_up`]). They stay in the measured counts (so that the
//! counter and the heap profile agree), and each window states how many
//! of its measured allocations they are ([`AllocDelta::start_up_count`]).
//! The case also holds for a background task started by a serial sequence
//! while its earlier background tasks still run (rmp #330 FINDING 2915:
//! 4 allocations, 2 272 B, in 30 runs of a block with a rate-paced
//! background task beside foreground leaves, each a `BTreeMap` node of
//! std's map of thread stacks).
//!
//! **Which window holds a start-up** (rmp #337). The count is read at the
//! thread's first instruction, after std made the allocations, so a
//! window edge read between the two moments would put the allocations on
//! one side of the edge and the count on the other (#336 FINDING 2970: a
//! window that counted 0 allocations and 2 start-up allocations). The
//! executor announces each such thread before it spawns it
//! ([`announce_start_up`]) and the thread notes it at its first
//! instruction; an edge reads the start-up totals and the allocator in an
//! interval in which no announced thread had yet to note, or the run's
//! start-up figure is not given ([`START_UP_UNRESOLVED`]). In such an
//! interval every start-up allocation the allocator's reading holds was
//! already noted, and none noted later was made before it, so each
//! start-up is counted in the window that holds its allocations, and in
//! no window when it fell outside every window.
//!
//! The calibration measures
//! the counting overhead per allocation with it ([`pair_ns`]), and the
//! property `alloc.count=false` times a run without counting ([`stop_counting`]):
//! every allocation figure of such a run is unavailable, with the reason.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};

use mod_alloc::{AllocStats, Profiler};

/// The std start-up allocations of framework threads counted as the
/// measured code's (module documentation, Start-up counted as measured):
/// events and bytes, added by each such thread at its first instruction
/// and read at both edges of every window. Relaxed: [`NOTED`]'s increment
/// after them publishes them to an edge that reads it.
static START_UP_COUNT: AtomicU64 = AtomicU64::new(0);
static START_UP_BYTES: AtomicU64 = AtomicU64::new(0);

/// Framework threads announced before their spawn ([`announce_start_up`])
/// and those of them that noted their start-up ([`note_start_up`]); equal
/// when no announced thread has yet to reach its first instruction (module
/// documentation, Which window holds a start-up). `SeqCst`, so that an
/// edge orders its reads of both with its reading of the allocator.
static ANNOUNCED: AtomicU64 = AtomicU64::new(0);
static NOTED: AtomicU64 = AtomicU64::new(0);

/// Announces a framework thread whose first instruction will call
/// [`note_start_up`]. Call it immediately before the spawn, once per
/// thread: a thread announced and never noted leaves every later window
/// without a start-up figure.
pub fn announce_start_up() {
    ANNOUNCED.fetch_add(1, Ordering::SeqCst);
}

/// Adds the allocations the calling thread counted as the measured code's
/// before its first instruction to the start-up totals (module
/// documentation, Start-up counted as measured), and notes that it reached
/// that instruction. Call it at the first instruction of a thread
/// announced with [`announce_start_up`]; it allocates nothing.
pub fn note_start_up() {
    let (n, b) = mod_alloc::thread_counted();
    if n > 0 {
        START_UP_COUNT.fetch_add(n, Ordering::Relaxed);
        START_UP_BYTES.fetch_add(b, Ordering::Relaxed);
    }
    NOTED.fetch_add(1, Ordering::SeqCst);
}

/// One edge's reading of the allocator and of the start-up totals, and
/// whether no announced framework thread had yet to note its start-up
/// while it was taken (module documentation, Which window holds a
/// start-up): `NOTED` before the readings equal to `ANNOUNCED` after them
/// means both were constant, and equal, in between, since `NOTED` never
/// exceeds `ANNOUNCED` and neither decreases.
fn edge() -> (AllocStats, (u64, u64), bool) {
    let noted = NOTED.load(Ordering::SeqCst);
    let start_up = (
        START_UP_COUNT.load(Ordering::Relaxed),
        START_UP_BYTES.load(Ordering::Relaxed),
    );
    let snap = crate::ALLOCATOR.snapshot();
    // The allocator's counters are relaxed: the fence keeps the reading
    // above before the load below.
    fence(Ordering::SeqCst);
    let clean = ANNOUNCED.load(Ordering::SeqCst) == noted;
    (snap, start_up, clean)
}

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

/// Restores the process-wide counting mode when dropped
/// ([`framework_all`]).
#[must_use = "the mode holds until the scope is dropped"]
pub struct AllScope {
    prev: bool,
}

impl Drop for AllScope {
    fn drop(&mut self) {
        // rmp #309: the end of the outermost scope, for the heap profile.
        if !self.prev && crate::ext::heap_profiled() {
            marker(crate::ext::MARKER_ASIDE_END);
        }
        mod_alloc::set_aside_all(self.prev);
    }
}

/// Counts every thread's allocations as the framework's until the scope
/// ends (module documentation, Framework work on lpg's threads). Only a
/// thread that runs while no measured code can run on another thread
/// opens it, and it closes it before a measured window opens, so the
/// scopes nest in time and every window counts with it off.
///
/// In a heap-profiled run the outermost scope is enclosed by two markers
/// ([`crate::ext::MARKER_ASIDE_START`], [`crate::ext::MARKER_ASIDE_END`];
/// rmp #309), so that the allocation-site attribution counts every
/// thread's allocations between them as the framework's, as the counter
/// does: heaptrack's stacks of lpg's threads hold no frame that tells
/// them apart.
pub fn framework_all() -> AllScope {
    let prev = mod_alloc::set_aside_all(true);
    if !prev && crate::ext::heap_profiled() {
        marker(crate::ext::MARKER_ASIDE_START);
    }
    AllScope { prev }
}

/// Whether the calling thread counts its allocations as the measured
/// code's: inside a task's logic, not in a [`framework`] or
/// [`framework_all`] scope.
#[must_use]
pub fn measuring() -> bool {
    !mod_alloc::aside() && !mod_alloc::aside_all()
}

/// The allocator state at the start of an interval.
pub struct AllocStart {
    snap: AllocStats,
    start_up: (u64, u64),
    start_up_clean: bool,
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
    /// The allocator's counter stripes that counted an allocation event
    /// inside the window (rmp #277; the largest over aggregated runs): with
    /// more than one, the peak is exact only to [`PEAK_RESOLUTION_BYTES`]
    /// per stripe. A thread counts into one stripe (threads share one only
    /// past 64), so it is at most the threads that allocated or freed in
    /// the window. Before rmp #277 it was the threads alive in the window
    /// (rmp #275); 0 also when the window was unavailable.
    pub peak_stripes: u64,
    /// Runs whose peak above their start is below their counting
    /// resolution, or whose thread count is unknown (rmp #275).
    pub peak_unresolved_runs: u64,
    /// Of `count` and `bytes`: the allocations std made starting framework
    /// threads, counted as the measured code's (module documentation,
    /// Start-up counted as measured; rmp #333); 0 in a run whose start-up
    /// figure is not given (`start_up_unresolved_runs`).
    pub start_up_count: u64,
    /// See [`AllocDelta::start_up_count`].
    pub start_up_bytes: u64,
    /// Runs with no start-up figure: at an edge of the window a framework
    /// thread was between its spawn and its first instruction, so its
    /// start-up allocations may lie on either side of the edge (module
    /// documentation, Which window holds a start-up; rmp #337).
    pub start_up_unresolved_runs: u32,
}

/// The allocator's counting resolution per stripe (rmp #275, #277):
/// `mod_alloc::PEAK_BATCH_BYTES`, 4 KiB. A stripe publishes its live
/// bytes to the shared total once its unpublished change reaches this
/// much, so a window's peak is off by less than this much per stripe
/// that counted an event in the window (`vendor/mod-alloc/VENDORED.md`,
/// patch 5, for the proof), and exact when one stripe did.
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
        self.peak_stripes = self.peak_stripes.max(o.peak_stripes);
        self.peak_unresolved_runs += o.peak_unresolved_runs;
        self.start_up_count += o.start_up_count;
        self.start_up_bytes += o.start_up_bytes;
        self.start_up_unresolved_runs += o.start_up_unresolved_runs;
    }

    /// The start-up allocations held in `count` and `bytes` (rmp #333),
    /// or why they are not known.
    ///
    /// # Errors
    ///
    /// [`START_UP_UNRESOLVED`]: for an aggregate, when any of its runs is
    /// so.
    pub fn start_up(&self) -> Result<(u64, u64), String> {
        if self.start_up_unresolved_runs > 0 {
            return Err(START_UP_UNRESOLVED.to_owned());
        }
        Ok((self.start_up_count, self.start_up_bytes))
    }

    /// The counting resolution of the peak (rmp #275, #277): 0 with at
    /// most one stripe (the peak is exact), else [`PEAK_RESOLUTION_BYTES`]
    /// per stripe.
    #[must_use]
    pub fn peak_resolution_bytes(&self) -> u64 {
        if self.peak_stripes <= 1 {
            0
        } else {
            PEAK_RESOLUTION_BYTES.saturating_mul(self.peak_stripes)
        }
    }

    /// Records the stripes that counted an allocation event in this run's
    /// window (`None`: unknown), and whether its peak above start is at or
    /// above the counting resolution they give (rmp #275, #277).
    pub fn set_resolution(&mut self, threads: Option<u64>) {
        self.peak_stripes = threads.unwrap_or(0);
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
    /// [`PEAK_STRIPES_UNKNOWN`]: for an aggregate, when any of its runs is
    /// so.
    pub fn peak_above_start_measured(&self) -> Result<u64, String> {
        if !self.peak_available {
            return Err(PEAK_UNAVAILABLE.to_owned());
        }
        if self.peak_unresolved_runs > 0 {
            return Err(if self.peak_stripes == 0 {
                PEAK_STRIPES_UNKNOWN.to_owned()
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

/// Why a run's start-up allocations are not given (rmp #337).
pub const START_UP_UNRESOLVED: &str = "at an edge of the run's window a framework thread was between its spawn and its first \
     instruction, where it reads how many allocations std's start-up of it counted as measured, \
     so they may lie on either side of the edge (rmp #337); they are in the allocation figures \
     if the window holds them";

/// Why every allocation figure of a run is unavailable when it does not
/// count (`alloc.count=false`).
pub const NOT_COUNTED: &str = "alloc.count=false: this run times without the counting allocator, so it counts \
     no allocation";

/// A heap-profiling marker (rmp #309): a block of `size` bytes allocated
/// from the System allocator and freed at once, outside every counter of
/// the counting allocator (vendored mod-alloc patch 7), so that no window
/// counts it, as an allocation, in `fwkAlloc[B]` or in a heap peak, while
/// heaptrack, which intercepts `malloc`, records it.
pub fn marker(size: usize) {
    mod_alloc::system_block(size);
}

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
/// each batch runs `pairs` pairs on each of `threads` threads released
/// together (a barrier), each timing its own loop, and the batch's figure
/// is their mean: the threads allocate at once, as a parallel task's do.
/// The threads are started once for all the batches (rmp #261: a start
/// per batch cost 16 thread creations and their allocations per batch),
/// and each runs 50 untimed pairs after the barrier before it times its
/// batch.
/// Counting is switched off only around the uncounted batches, whose
/// blocks (the pairs', the threads' own) are all freed before it is
/// switched back, so the live counters do not drift; the caller runs it
/// while no other thread of the process allocates (the calibration,
/// before any task).
#[must_use]
pub fn pair_ns(threads: usize, pairs: u64, samples: usize, counted: bool) -> f64 {
    // Untimed pairs after each barrier with several threads (rmp #261).
    const WARM_PAIRS: u64 = 50;
    fn batch(pairs: u64) -> u64 {
        let t0 = super::mono_ns();
        for _ in 0..pairs {
            let v: Vec<u8> = Vec::with_capacity(std::hint::black_box(64));
            std::hint::black_box(&v);
            drop(v);
        }
        super::mono_ns() - t0
    }
    let samples = samples.max(1);
    // ns per batch, summed over the threads; allocated before counting
    // is switched off, and every block allocated while it is off is freed
    // before it is switched back.
    let mut sums = vec![0u64; samples];
    let was = mod_alloc::counting();
    if !counted {
        mod_alloc::set_counting(false);
    }
    if threads <= 1 {
        for s in &mut sums {
            *s = batch(pairs);
        }
    } else {
        let start = std::sync::Barrier::new(threads);
        let per: Vec<Vec<u64>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads)
                .map(|_| {
                    super::offcpu::spawn_helper(sc, || {
                        let mut out = Vec::with_capacity(samples);
                        for _ in 0..samples {
                            start.wait();
                            // Untimed, so that the batch starts on a thread
                            // already running after the barrier's wake-up.
                            for _ in 0..WARM_PAIRS {
                                std::hint::black_box(Vec::<u8>::with_capacity(
                                    std::hint::black_box(64),
                                ));
                            }
                            out.push(batch(pairs));
                        }
                        out
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        for p in &per {
            for (s, ns) in sums.iter_mut().zip(p) {
                *s += ns;
            }
        }
        drop(per);
    }
    mod_alloc::set_counting(was);
    // The median batch; dividing by the same threads and pairs keeps the
    // order, so the sums are sorted in place.
    sums.sort_unstable();
    #[allow(clippy::cast_precision_loss)]
    {
        sums[sums.len() / 2] as f64 / threads.max(1) as f64 / pairs.max(1) as f64
    }
}

/// The live heap bytes of the process now, to [`PEAK_RESOLUTION_BYTES`] per
/// thread that allocated.
#[must_use]
pub fn live_bytes() -> u64 {
    edge().0.current_bytes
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
    let (snap, start_up, start_up_clean) = edge();
    AllocStart {
        start_up,
        start_up_clean,
        snap,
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
    let (peak_bytes, peak_available, stripes) = match s.window {
        Some(w) => {
            let st = w.stop();
            OPEN_WINDOWS.fetch_sub(1, Ordering::Relaxed);
            (st.peak_bytes, true, Some(st.window_stripes))
        }
        None => (0, false, None),
    };
    let (now, start_up, clean) = edge();
    let resolved = s.start_up_clean && clean;
    let bytes = now.total_bytes.wrapping_sub(s.snap.total_bytes);
    let framework_bytes = now.aside_total_bytes.wrapping_sub(s.snap.aside_total_bytes);
    #[allow(clippy::cast_possible_wrap)]
    let live_change = now.current_bytes as i64 - s.snap.current_bytes as i64;
    #[allow(clippy::cast_possible_wrap)]
    let live_blocks = now.live_count as i64 - s.snap.live_count as i64;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_wrap)]
    let freed_bytes = (bytes.wrapping_add(framework_bytes) as i64 - live_change).max(0) as u64;
    let mut d = AllocDelta {
        count: now.alloc_count.wrapping_sub(s.snap.alloc_count),
        bytes,
        framework_count: now.aside_alloc_count.wrapping_sub(s.snap.aside_alloc_count),
        framework_bytes,
        freed_bytes,
        start_bytes: s.snap.current_bytes,
        peak_bytes,
        peak_available,
        live_blocks,
        peak_stripes: 0,
        peak_unresolved_runs: 0,
        start_up_count: if resolved {
            start_up.0.wrapping_sub(s.start_up.0)
        } else {
            0
        },
        start_up_bytes: if resolved {
            start_up.1.wrapping_sub(s.start_up.1)
        } else {
            0
        },
        start_up_unresolved_runs: u32::from(!resolved),
    };
    // rmp #277: the stripes that counted an event in the window give the
    // counting resolution of its peak.
    d.set_resolution(stripes);
    Ok(d)
}

/// Why the deallocation count is not reported (Reporting honesty, rule 3).
pub const FREES_UNAVAILABLE: &str = "mod-alloc 1.1.0 counts no deallocation events (its live-block count nets frees against \
     allocations, and its event count includes reallocations)";

/// Why a peak above start below the counting resolution is not reported
/// (rmp #275, FINDING 2388).
pub const PEAK_BELOW_RESOLUTION: &str = "below the allocator's counting resolution (4 KiB x N, N the allocator stripes \
     that counted an allocation or free in the run's window, at most the threads that did): \
     each stripe publishes its live bytes every 4 KiB (mod_alloc::PEAK_BATCH_BYTES, rmp #217, \
     #277), so the peak is off by less than 4 KiB x N; a smaller rise is not measured, and it \
     is not printed as 0";

/// Why a peak above start is not reported when the window's stripes are
/// unknown (rmp #275, #277; the allocator always reports them for a
/// window, so only a caller of [`AllocDelta::set_resolution`] with `None`
/// meets it).
pub const PEAK_STRIPES_UNKNOWN: &str = "the allocator stripes that counted an event in the run's window are unknown, so the \
     allocator's counting resolution (4 KiB x N) of the peak is unknown";

/// Why a peak is not reported.
pub const PEAK_UNAVAILABLE: &str =
    "more than 8 measurement windows were open at once (mod-alloc 1.1.0 WINDOW_SLOTS)";
