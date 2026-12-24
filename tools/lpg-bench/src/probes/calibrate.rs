//! Probe calibration at the start of a run (TS-30 Benchmark framework,
//! Measurement model, Probe overhead; rmp #115): the cost and resolution of
//! each probe, the elapsed time and resources an empty interval reports
//! with every probe in place (the residual overhead printed next to each
//! task's figures), and the threshold below which a task is flagged to be
//! batched as `{ X > : N`, Lucene's advice for a coarse timer
//! (`lucene/benchmark/.../byTask/package-info.java` @ `3d903e3`).

use std::hint::black_box;

use super::{Probes, SectionClock, mono_ns, procfs, rusage};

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
    /// Residual of the hardware counters (user space), or why they are not
    /// counted (rmp #326). What lies between their two readings (the later
    /// counters' reads, `getrusage`, the allocator window, the clocks;
    /// [`super`], Order) is in every window's counts, whatever the number
    /// of threads alive (rmp #348), printed beside them and never
    /// subtracted.
    pub residual_hw: Result<HwResidual, String>,
}

/// The median and the spread of a figure over the empty intervals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spread {
    /// 10th percentile.
    pub p10: u64,
    /// Median.
    pub p50: u64,
    /// 90th percentile.
    pub p90: u64,
}

impl Spread {
    /// Of `v`, which is not empty.
    fn of(mut v: Vec<u64>) -> Spread {
        v.sort_unstable();
        let at = |tenths: usize| v[(v.len() - 1) * tenths / 10];
        Spread {
            p10: at(1),
            p50: at(5),
            p90: at(9),
        }
    }

    fn json(&self) -> serde_json::Value {
        serde_json::json!({ "p10": self.p10, "p50": self.p50, "p90": self.p90 })
    }
}

/// The hardware counters of an empty interval, user space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HwResidual {
    /// Instructions.
    pub instructions: Spread,
    /// Cycles.
    pub cycles: Spread,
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
            // The process's clock, as the serial windows whose CPU this
            // residual guards: a window of the thread's clock reads that
            // clock once more after its start `getrusage` (rmp #346; +0.5 µs
            // in its own CPU), and its process CPU is shared, never guarded.
            let s = probes.start_with(SectionClock::Process);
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
                (i, c, None) if !i.is_empty() => Ok(HwResidual {
                    instructions: Spread::of(i),
                    cycles: Spread::of(c),
                }),
                (_, _, e) => Err(e.unwrap_or_else(|| "no empty interval measured".to_owned())),
            },
        }
    }

    /// The hardware counters' residual per interval as text (rmp #326).
    #[must_use]
    pub fn hw_residual_text(&self) -> String {
        match &self.residual_hw {
            Ok(HwResidual {
                instructions: i,
                cycles: c,
            }) => format!(
                "{} instructions (p10 {}, p90 {}), {} cycles (p10 {}, p90 {})",
                i.p50, i.p10, i.p90, c.p50, c.p10, c.p90
            ),
            Err(e) => format!("n/a ({e})"),
        }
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
            "residual": {
                "cpu_us": self.residual_cpu_us,
                "allocs": self.residual_allocs,
                "alloc_bytes": self.residual_alloc_bytes,
                "rchar": self.residual_rchar,
                "syscr": self.residual_syscr,
                "hw": match &self.residual_hw {
                    Ok(h) => serde_json::json!({
                        "instructions": h.instructions.p50,
                        "cycles": h.cycles.p50,
                        "instructions_spread": h.instructions.json(),
                        "cycles_spread": h.cycles.json(),
                    }),
                    Err(e) => serde_json::json!({ "unavailable": e }),
                },
            },
        })
    }
}
