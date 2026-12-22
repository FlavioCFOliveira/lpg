//! Probe calibration at the start of a run (TS-30 Benchmark framework,
//! Measurement model, Probe overhead; rmp #115): the cost and resolution of
//! each probe, the elapsed time and resources an empty interval reports
//! with every probe in place (the residual overhead printed next to each
//! task's figures), and the threshold below which a task is flagged to be
//! batched as `{ X > : N`, Lucene's advice for a coarse timer
//! (`lucene/benchmark/.../byTask/package-info.java` @ `3d903e3`).

use std::hint::black_box;

use super::{Probes, mono_ns, procfs, rusage, thread_cpu_ns};

/// Repetitions of the cheap measurements (the clock, `getrusage`, an
/// allocation); costs are medians over them. They stay at 1001: a
/// `getrusage` costs about 680 or 850-950 ns depending on the machine's
/// state, which switches every few hundred µs, and 1001 rounds (about
/// 0.8 ms) span both, where 101 do not (rmp #261 FINDING).
pub const ROUNDS: usize = 1001;

/// Repetitions of the costly measurements (the `/proc/self` reads and
/// the empty interval with every probe); 101 since rmp #261 (from 1001,
/// which took most of the 92.6 ms calibration).
pub const PROBE_ROUNDS: usize = 101;

/// Samples per thread of the two-clock edge calibration (rmp #304): 31
/// with a pair of reads and 31 without, each after cache-evicting writes.
const EDGE_SAMPLES: usize = 31;
/// The thread counts the edge cost is calibrated at (rmp #304), up to the
/// available parallelism.
const EDGE_WIDTHS: [u64; 5] = [1, 2, 4, 8, 16];

/// A task shorter than this many empty intervals is flagged (spec: "a task
/// shorter than 100 times the probe cost").
pub const BATCH_FACTOR: u64 = 100;

/// The calibration of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    /// Median cost of two consecutive clock reads, ns.
    pub timer_pair_ns: u64,
    /// Smallest non-zero difference between consecutive clock reads, ns.
    pub timer_resolution_ns: u64,
    /// Median cost of one `getrusage` reading, ns, with the read of the
    /// other threads' CPU clocks before it (rmp #340).
    pub rusage_ns: u64,
    /// Median cost of one `/proc/self/status` read and parse, ns.
    pub status_ns: u64,
    /// Median cost of one `/proc/self/io` read and parse, ns.
    pub io_ns: u64,
    /// Median cost of one 64-byte allocation and its free through the
    /// counting allocator, ns.
    pub alloc_pair_ns: u64,
    /// The counting overhead ([`AllocOverhead`]), or why it was not
    /// measured.
    pub alloc_overhead: Result<AllocOverhead, String>,
    /// Median elapsed time of an empty interval with every probe, ns: the
    /// probe cost a task's elapsed time contains.
    pub empty_interval_ns: u64,
    /// Median cost of a whole start-and-end probe pair alone, ns. It is
    /// not the framework time between runs: that holds hooks, statistics,
    /// spool and the tasks' set-up and tear-down too, and is measured per
    /// run instead (rmp #272; the report header's "framework between
    /// runs" line).
    pub probe_pair_ns: u64,
    /// Median residual of an empty interval: user + system CPU, µs.
    pub residual_cpu_us: i64,
    /// Median residual: allocation events.
    pub residual_allocs: u64,
    /// Median residual: bytes allocated.
    pub residual_alloc_bytes: u64,
    /// Median residual: `rchar` bytes.
    pub residual_rchar: u64,
    /// Median residual: read system calls.
    pub residual_syscr: u64,
    /// Median residual of the hardware counters (user space): instructions
    /// and cycles, or why they are not counted (rmp #326). The counters
    /// are read next to the section clock ([`super`], Order); what remains
    /// between their two readings (the later counters' reads, the section
    /// clock, `getrusage`, the allocator window, the clock) is in every
    /// window's counts, printed beside them and never subtracted.
    pub residual_hw: Result<(u64, u64), String>,
    /// The CPU between the two clock reads of a window edge whose section
    /// clock is the thread's, ns, per number of threads doing it at once
    /// (rmp #304): such a window reads the thread's clock, then
    /// `getrusage`, at its start, and the reverse at its end, so that its
    /// two edges together leave one whole read of each in no section and no
    /// window. For `(w, ns)`, `w` threads sample at once, each pair of
    /// reads with cold caches, as at a window's edge ([`edge_ns`]); `ns` is
    /// half a pair. Shown with the edges a row holds
    /// ([`crate::probes::FrameworkWork::clock_edges`]), never subtracted.
    pub clock_edge_ns: Vec<(u64, u64)>,
    /// The CPU of a framework thread's exit after its last reading, ns
    /// (rmp #311, #312): std's thread exit and the kernel's, which run on
    /// a thread whose clock dies with it; in no section when the thread's
    /// joining section reads the joining thread's own clock (background
    /// tasks, parallel blocks started by a clone). Shown with the exits a
    /// row holds ([`crate::probes::FrameworkWork::thread_exits`]), never
    /// subtracted. Per thread count exiting at once, as
    /// [`Calibration::clock_edge_ns`]; empty when the run has no such
    /// thread.
    pub thread_exit_ns: Vec<(u64, u64)>,
}

/// Pairs per batch of the overhead calibration on one thread, and batches
/// (rmp #261: 21 batches of 500 pairs, from 101 of 1000).
const OVH_PAIRS: u64 = 500;
const OVH_SAMPLES: usize = 21;
/// Pairs per thread per batch with several threads, and batches (rmp
/// #261: 5 batches of 800 pairs on threads started once, from 11 batches
/// of 5 000 on threads started per batch). The pairs are the
/// calibration's allocations: 2 x 5 x 850 x 16 threads (with the untimed
/// warm-up pairs of `alloc::pair_ns`) is 136 000, against 1.76 million.
const OVH_MT_PAIRS: u64 = 800;
const OVH_MT_SAMPLES: usize = 5;
/// The most threads of the contended calibration.
const OVH_MAX_THREADS: usize = 16;

/// What the counting allocator adds to an allocation and its free (rmp
/// #122 DECISION): the median time of a 64-byte allocation and its free
/// counted, minus the same uncounted (`mod_alloc::set_counting`), on one
/// thread and with `threads` threads allocating at once, the worst case of
/// a task whose threads allocate without pause. Each thread counts into
/// its own stripe and publishes its live bytes once per
/// `mod_alloc::PEAK_BATCH_BYTES` (rmp #217; `vendor/mod-alloc/VENDORED.md`
/// patch 3): before, every allocation wrote two shared counters, which cost
/// 455 ns per pair and thread with 8 threads (rmp #217 FINDING 1897).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AllocOverhead {
    /// Counted pair, one thread, ns.
    pub counted_ns: f64,
    /// Uncounted pair, one thread, ns.
    pub uncounted_ns: f64,
    /// Threads of the contended measurement.
    pub threads: u64,
    /// Counted pair per thread with `threads` threads at once, ns.
    pub counted_mt_ns: f64,
    /// Uncounted pair per thread with `threads` threads at once, ns.
    pub uncounted_mt_ns: f64,
}

impl AllocOverhead {
    /// The overhead per allocation on one thread, ns (≥ 0).
    #[must_use]
    pub fn per_alloc_ns(&self) -> f64 {
        (self.counted_ns - self.uncounted_ns).max(0.0)
    }

    /// The overhead per allocation with [`AllocOverhead::threads`] threads
    /// allocating at once, ns (≥ 0).
    #[must_use]
    pub fn per_alloc_mt_ns(&self) -> f64 {
        (self.counted_mt_ns - self.uncounted_mt_ns).max(0.0)
    }

    /// The time `allocs` allocation events of a run add, ns: the one-thread
    /// figure for a run that had the process to itself, the contended one
    /// (an upper bound) for a `shared` run.
    #[must_use]
    pub fn of(&self, allocs: u64, shared: bool) -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let n = allocs as f64;
        n * if shared {
            self.per_alloc_mt_ns()
        } else {
            self.per_alloc_ns()
        }
    }

    /// Measures it (module documentation of [`super::alloc::pair_ns`]).
    #[must_use]
    pub fn measure() -> AllocOverhead {
        let threads = std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .clamp(1, OVH_MAX_THREADS);
        // Uncounted batches first, then counted ones: each figure is the
        // median of its own batches.
        let uncounted_ns = super::alloc::pair_ns(1, OVH_PAIRS, OVH_SAMPLES, false);
        let counted_ns = super::alloc::pair_ns(1, OVH_PAIRS, OVH_SAMPLES, true);
        let uncounted_mt_ns = super::alloc::pair_ns(threads, OVH_MT_PAIRS, OVH_MT_SAMPLES, false);
        let counted_mt_ns = super::alloc::pair_ns(threads, OVH_MT_PAIRS, OVH_MT_SAMPLES, true);
        AllocOverhead {
            counted_ns,
            uncounted_ns,
            threads: threads as u64,
            counted_mt_ns,
            uncounted_mt_ns,
        }
    }
}

/// How the peak resident set size of a run is measured.
fn peak_rss_text() -> String {
    match super::procfs::peak_per_interval() {
        Ok(()) => "peak RSS (VmHWM column): per run, VmHWM reset through /proc/self/clear_refs at \
                   each run's start"
            .to_owned(),
        Err(e) => format!(
            "peak RSS (VmHWM column): the process's peak since it started, not per run: {e}"
        ),
    }
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

fn median_i(mut v: Vec<i64>) -> i64 {
    v.sort_unstable();
    v[v.len() / 2]
}

/// Bytes written between two samples of the edge calibration, so that
/// each pair of reads runs with cold caches, as at a window's edge after
/// the window's code (rmp #304).
const EDGE_EVICT_BYTES: usize = 512 << 10;

/// The CPU of a window edge read with two clocks with `width` threads
/// reading at once, ns (rmp #304, [`Calibration::clock_edge_ns`]): per
/// thread and sample, after writing [`EDGE_EVICT_BYTES`], the thread CPU
/// of a bracket around a thread-clock read and a `getrusage`, minus that
/// of an empty bracket after the same writes; half the median difference.
/// The buffers are allocated before the timed brackets, which allocate
/// nothing.
fn edge_ns(width: u64) -> u64 {
    let n = usize::try_from(width).unwrap_or(1).max(1);
    let barrier = std::sync::Barrier::new(n);
    let per: Vec<(Vec<u64>, Vec<u64>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..n)
            .map(|_| {
                super::offcpu::spawn_helper(sc, || {
                    let mut buf = vec![0u8; EDGE_EVICT_BYTES];
                    let mut pairs = Vec::with_capacity(EDGE_SAMPLES);
                    let mut empty = Vec::with_capacity(EDGE_SAMPLES);
                    for i in 0..2 * EDGE_SAMPLES {
                        barrier.wait();
                        for (j, b) in buf.iter_mut().enumerate().step_by(64) {
                            *b = b.wrapping_add(u8::try_from((i + j) & 0xff).unwrap_or(0));
                        }
                        black_box(&buf);
                        let c0 = thread_cpu_ns();
                        if i % 2 == 0 {
                            black_box(thread_cpu_ns());
                            black_box(rusage::read().ok());
                        }
                        let c1 = thread_cpu_ns();
                        if i % 2 == 0 {
                            pairs.push(c1.saturating_sub(c0));
                        } else {
                            empty.push(c1.saturating_sub(c0));
                        }
                    }
                    (pairs, empty)
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let (pairs, empty): (Vec<u64>, Vec<u64>) =
        per.into_iter()
            .fold((Vec::new(), Vec::new()), |(mut a, mut b), (x, y)| {
                a.extend(x);
                b.extend(y);
                (a, b)
            });
    if pairs.is_empty() || empty.is_empty() {
        return 0;
    }
    median(pairs).saturating_sub(median(empty)) / 2
}

/// The CPU of one framework thread's exit after its last reading with
/// `width` threads exiting at once, ns (rmp #311, #312;
/// [`Calibration::thread_exit_ns`]). Per sample: the process's and this
/// thread's clocks are read; `width` threads start, wait for the go, and
/// read their own clock as their last reading; this thread lets them go,
/// joins them and sleeps [`EXIT_SETTLE`], so that every exit has ended,
/// and reads both clocks again. The exits are the process's CPU over the
/// sample less this thread's own and less each thread's CPU up to its
/// last reading (its start-up included), divided by `width`. The median
/// of [`EXIT_SAMPLES`] samples.
fn exit_ns(width: u64) -> u64 {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let n = usize::try_from(width).unwrap_or(1).max(1);
    let mut v = Vec::with_capacity(EXIT_SAMPLES);
    for _ in 0..EXIT_SAMPLES {
        let go = AtomicBool::new(false);
        let last = AtomicU64::new(0);
        let p0 = super::process_cpu_ns();
        let t0 = thread_cpu_ns();
        let ok = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..n)
                .map(|_| {
                    super::offcpu::spawn_helper(sc, || {
                        while !go.load(Ordering::Acquire) {
                            std::hint::spin_loop();
                        }
                        last.fetch_add(thread_cpu_ns(), Ordering::AcqRel);
                    })
                })
                .collect();
            go.store(true, Ordering::Release);
            hs.into_iter().all(|h| h.join().is_ok())
        });
        if !ok {
            continue;
        }
        std::thread::sleep(EXIT_SETTLE);
        let ps = super::process_cpu_ns();
        let ts = thread_cpu_ns();
        let tails = ps
            .saturating_sub(p0)
            .saturating_sub(ts.saturating_sub(t0))
            .saturating_sub(last.load(Ordering::Acquire));
        v.push(tails / width.max(1));
    }
    if v.is_empty() { 0 } else { median(v) }
}

/// Samples per width of the exit calibration (rmp #311).
const EXIT_SAMPLES: usize = 9;

/// How long the exit calibration waits after the joins for the exiting
/// threads' last CPU (rmp #311): the exit tails measured on `bgk.alg` ended
/// within 300 µs of the join (rmp #312 TEST); with 50 µs the calibrated
/// exits were 20-25 % lower, the exits not yet ended (rmp #311 TEST).
const EXIT_SETTLE: std::time::Duration = std::time::Duration::from_micros(300);

fn time(rounds: usize, mut f: impl FnMut()) -> u64 {
    let mut v = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let a = mono_ns();
        f();
        let b = mono_ns();
        v.push(b - a);
    }
    median(v)
}

impl Calibration {
    /// Measures every probe of `probes`.
    #[must_use]
    pub fn measure(probes: &Probes) -> Calibration {
        let mut pair = Vec::with_capacity(ROUNDS);
        let mut resolution = u64::MAX;
        for _ in 0..ROUNDS {
            let a = mono_ns();
            let b = mono_ns();
            pair.push(b - a);
            if b > a {
                resolution = resolution.min(b - a);
            }
        }
        let timer_pair_ns = median(pair);
        let rusage_ns = time(ROUNDS, || {
            black_box(rusage::read().ok());
        });
        let status_ns = time(PROBE_ROUNDS, || {
            black_box(procfs::memory().ok());
        });
        let io_ns = time(PROBE_ROUNDS, || {
            black_box(procfs::io().ok());
        });
        let alloc_pair_ns = time(ROUNDS, || {
            black_box(vec![0u8; 64]);
        });
        let alloc_overhead = if super::alloc::counting() {
            Ok(AllocOverhead::measure())
        } else {
            Err(super::alloc::NOT_COUNTED.to_owned())
        };
        let mut empty = Vec::with_capacity(PROBE_ROUNDS);
        let mut whole = Vec::with_capacity(PROBE_ROUNDS);
        let mut hw: (Vec<u64>, Vec<u64>, Option<String>) = (Vec::new(), Vec::new(), None);
        let (mut cpu, mut allocs, mut bytes, mut rchar, mut syscr) = (
            Vec::with_capacity(PROBE_ROUNDS),
            Vec::with_capacity(PROBE_ROUNDS),
            Vec::with_capacity(PROBE_ROUNDS),
            Vec::with_capacity(PROBE_ROUNDS),
            Vec::with_capacity(PROBE_ROUNDS),
        );
        for _ in 0..PROBE_ROUNDS {
            let w0 = mono_ns();
            let s = probes.start();
            let t0 = s.t0;
            let e = probes.end(s);
            let (t1, r) = (e.t1, e.resources);
            whole.push(mono_ns() - w0);
            empty.push(t1 - t0);
            if let Ok(c) = &r.cpu {
                cpu.push(c.user_us + c.sys_us);
            }
            if let Ok(a) = &r.alloc {
                allocs.push(a.count);
                bytes.push(a.bytes);
            }
            if let Ok(i) = &r.io {
                rchar.push(i.rchar);
                syscr.push(i.syscr);
            }
            match &r.hw {
                Ok(h) => {
                    hw.0.push(h.values[1].count);
                    hw.1.push(h.values[0].count);
                }
                Err(e) => {
                    hw.2.get_or_insert_with(|| e.clone());
                }
            }
        }
        let or0 = |v: Vec<u64>| if v.is_empty() { 0 } else { median(v) };
        Calibration {
            timer_pair_ns,
            timer_resolution_ns: if resolution == u64::MAX {
                0
            } else {
                resolution
            },
            rusage_ns,
            status_ns,
            io_ns,
            alloc_pair_ns,
            alloc_overhead,
            empty_interval_ns: median(empty),
            probe_pair_ns: median(whole),
            residual_cpu_us: if cpu.is_empty() { 0 } else { median_i(cpu) },
            residual_allocs: or0(allocs),
            residual_alloc_bytes: or0(bytes),
            residual_rchar: or0(rchar),
            residual_syscr: or0(syscr),
            residual_hw: match hw {
                (i, c, None) if !i.is_empty() => Ok((median(i), median(c))),
                (_, _, e) => Err(e.unwrap_or_else(|| "no empty interval measured".to_owned())),
            },
            clock_edge_ns: Vec::new(),
            thread_exit_ns: Vec::new(),
        }
    }

    /// Calibrates [`Calibration::thread_exit_ns`] when `needed` (the run
    /// has background tasks or parallel blocks started by a clone), at the
    /// powers of two up to `max_width` (at most the available parallelism
    /// and 16).
    pub fn calibrate_exits(&mut self, needed: bool, max_width: u64) {
        let most = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let top = max_width.min(most).next_power_of_two();
        self.thread_exit_ns = if needed {
            EDGE_WIDTHS
                .iter()
                .filter(|&&w| w <= top)
                .map(|&w| (w, exit_ns(w)))
                .collect()
        } else {
            Vec::new()
        };
    }

    /// The calibrated CPU of one thread's exit when `width` threads can
    /// exit at once, ns (rmp #311): as [`Calibration::clock_edge_ns_at`].
    #[must_use]
    pub fn thread_exit_ns_at(&self, width: u64) -> u64 {
        self.thread_exit_ns
            .iter()
            .find(|(w, _)| *w >= width)
            .or_else(|| self.thread_exit_ns.last())
            .map_or(0, |(_, ns)| *ns)
    }

    /// Calibrates the CPU of a window edge read with two clocks
    /// ([`Calibration::clock_edge_ns`]) at the thread counts a run can use:
    /// the powers of two up to `max_width` (at most the available
    /// parallelism and 16); none when `max_width` is 1, since such a run
    /// has no window with the thread's clock (rmp #304).
    pub fn calibrate_edges(&mut self, max_width: u64) {
        let most = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let top = max_width.min(most).next_power_of_two();
        self.clock_edge_ns = if max_width <= 1 {
            Vec::new()
        } else {
            EDGE_WIDTHS
                .iter()
                .filter(|&&w| w <= top)
                .map(|&w| (w, edge_ns(w)))
                .collect()
        };
    }

    /// The calibrated CPU per window edge read with two clocks when
    /// `width` threads can be in a window at once, ns (rmp #304): the
    /// calibration at the smallest width not below `width`, or at the
    /// largest width calibrated.
    #[must_use]
    pub fn clock_edge_ns_at(&self, width: u64) -> u64 {
        self.clock_edge_ns
            .iter()
            .find(|(w, _)| *w >= width)
            .or_else(|| self.clock_edge_ns.last())
            .map_or(0, |(_, ns)| *ns)
    }

    /// The hardware counters' residual per interval as text (rmp #326).
    #[must_use]
    pub fn hw_residual_text(&self) -> String {
        match &self.residual_hw {
            Ok((i, c)) => format!("{i} instructions, {c} cycles"),
            Err(e) => format!("n/a ({e})"),
        }
    }

    /// The edge calibration as text: `width: ns` pairs.
    fn clock_edge_text(&self) -> String {
        if self.clock_edge_ns.is_empty() {
            return "not calibrated: the algorithm runs no framework threads at once".to_owned();
        }
        self.clock_edge_ns
            .iter()
            .map(|(w, ns)| format!("{w} thread{}: {ns} ns", if *w == 1 { "" } else { "s" }))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Whether a run of `elapsed_ns` is shorter than [`BATCH_FACTOR`] empty
    /// intervals and should be batched as `{ X > : N`.
    #[must_use]
    pub fn needs_batching(&self, elapsed_ns: u64) -> bool {
        elapsed_ns < BATCH_FACTOR.saturating_mul(self.empty_interval_ns.max(1))
    }

    /// The time the counting allocator added to a run of `allocs`
    /// allocation events, ns ([`AllocOverhead::of`]), or why it is
    /// unavailable.
    ///
    /// # Errors
    ///
    /// The overhead was not measured (`alloc.count=false`).
    pub fn alloc_overhead_of(&self, allocs: u64, shared: bool) -> Result<f64, String> {
        self.alloc_overhead
            .as_ref()
            .map(|o| o.of(allocs, shared))
            .map_err(Clone::clone)
    }

    /// The counting overhead as one line of a report.
    #[must_use]
    pub fn alloc_overhead_text(&self) -> String {
        match &self.alloc_overhead {
            Ok(o) => format!(
                "counting allocator overhead: {:.1} ns per allocation and its free on one thread \
                 ({:.1} counted − {:.1} uncounted), {:.1} ns per thread with {} threads allocating \
                 at once ({:.1} − {:.1}); allocation-sensitive figures (elapsed time, time per \
                 operation) contain it: allocProbe = allocations × the one-thread figure, × the \
                 contended figure (an upper bound) for a shared run; heap peaks are exact when \
                 one allocator stripe counted events in the window and within {} KiB per such \
                 stripe otherwise (at most one stripe per thread that allocated or freed)\n{}",
                o.per_alloc_ns(),
                o.counted_ns,
                o.uncounted_ns,
                o.per_alloc_mt_ns(),
                o.threads,
                o.counted_mt_ns,
                o.uncounted_mt_ns,
                mod_alloc::PEAK_BATCH_BYTES >> 10,
                peak_rss_text(),
            ),
            Err(e) => format!(
                "counting allocator overhead: none: {e}\n{}",
                peak_rss_text()
            ),
        }
    }

    /// The calibration as printed at the start of a run.
    #[must_use]
    pub fn text(&self) -> String {
        format!(
            "------------> probe calibration (medians of {ROUNDS} rounds for the clock, getrusage \
             and the allocation, of {PROBE_ROUNDS} for the /proc reads and the empty interval)\n\
             timer pair: {} ns; timer resolution: {} ns\n\
             getrusage (with the other threads' clock reads before it, rmp #340): {} ns; \
             /proc/self/status: {} ns; /proc/self/io: {} ns\n\
             allocation + free (64 B, counting allocator): {} ns\n\
             empty interval (inside every elapsed time): {} ns; tasks shorter than {} ns are \
             flagged to be batched as {{ X > : N\n\
             residual per interval: CPU {} µs, {} allocations ({} B), rchar {} B, syscr {}; \
             hardware counters (user space, rmp #326): {}\n\
             window edge with two clock reads (thread-clock windows: clones of parallel blocks of \
             several threads, background tasks), framework CPU in no section per edge with that \
             many threads at once: {} (per thread, {EDGE_SAMPLES} cold pairs of reads against \
             {EDGE_SAMPLES} cold empty brackets)\n\
             framework thread exit after its last reading, in no section when the thread is \
             joined in a section of the joining thread's clock (background tasks, parallel blocks \
             started by a clone), per thread with that many threads exiting at once: {} (median \
             of {EXIT_SAMPLES} samples)\n\
             {}",
            self.timer_pair_ns,
            self.timer_resolution_ns,
            self.rusage_ns,
            self.status_ns,
            self.io_ns,
            self.alloc_pair_ns,
            self.empty_interval_ns,
            BATCH_FACTOR * self.empty_interval_ns,
            self.residual_cpu_us,
            self.residual_allocs,
            self.residual_alloc_bytes,
            self.residual_rchar,
            self.residual_syscr,
            self.hw_residual_text(),
            self.clock_edge_text(),
            if self.thread_exit_ns.is_empty() {
                "not calibrated: the algorithm joins no thread so".to_owned()
            } else {
                self.thread_exit_ns
                    .iter()
                    .map(|(w, ns)| format!("{w} thread{}: {ns} ns", if *w == 1 { "" } else { "s" }))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            self.alloc_overhead_text(),
        )
    }

    /// The calibration as JSON for the results file.
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "rounds": ROUNDS,
            "probe_rounds": PROBE_ROUNDS,
            "timer_pair_ns": self.timer_pair_ns,
            "timer_resolution_ns": self.timer_resolution_ns,
            "getrusage_ns": self.rusage_ns,
            "proc_status_ns": self.status_ns,
            "proc_io_ns": self.io_ns,
            "alloc_pair_ns": self.alloc_pair_ns,
            "alloc_overhead": match &self.alloc_overhead {
                Ok(o) => serde_json::json!({
                    "per_alloc_ns": o.per_alloc_ns(),
                    "counted_ns": o.counted_ns,
                    "uncounted_ns": o.uncounted_ns,
                    "threads": o.threads,
                    "per_alloc_mt_ns": o.per_alloc_mt_ns(),
                    "counted_mt_ns": o.counted_mt_ns,
                    "uncounted_mt_ns": o.uncounted_mt_ns,
                }),
                Err(e) => serde_json::json!({ "unavailable": e }),
            },
            "probe_pair_ns": self.probe_pair_ns,
            "empty_interval_ns": self.empty_interval_ns,
            "batch_below_ns": BATCH_FACTOR * self.empty_interval_ns,
            "clock_edge_ns": self
                .clock_edge_ns
                .iter()
                .map(|(w, ns)| (w.to_string(), serde_json::json!(ns)))
                .collect::<serde_json::Map<_, _>>(),
            "thread_exit_ns": self
                .thread_exit_ns
                .iter()
                .map(|(w, ns)| (w.to_string(), serde_json::json!(ns)))
                .collect::<serde_json::Map<_, _>>(),
            "residual": {
                "cpu_us": self.residual_cpu_us,
                "allocs": self.residual_allocs,
                "alloc_bytes": self.residual_alloc_bytes,
                "rchar": self.residual_rchar,
                "syscr": self.residual_syscr,
                "hw": match &self.residual_hw {
                    Ok((i, c)) => serde_json::json!({ "instructions": i, "cycles": c }),
                    Err(e) => serde_json::json!({ "unavailable": e }),
                },
            },
        })
    }
}
