//! Probe calibration at the start of a run (TS-30 Benchmark framework,
//! Measurement model, Probe overhead; rmp #115): the cost and resolution of
//! each probe, the elapsed time and resources an empty interval reports
//! with every probe in place (the residual overhead printed next to each
//! task's figures), and the threshold below which a task is flagged to be
//! batched as `{ X > : N`, Lucene's advice for a coarse timer
//! (`lucene/benchmark/.../byTask/package-info.java` @ `3d903e3`).

use std::hint::black_box;

use super::{Probes, mono_ns, procfs, rusage};

/// Repetitions of each measurement; costs are medians over them.
pub const ROUNDS: usize = 1001;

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
    /// Median cost of one `getrusage`, ns.
    pub rusage_ns: u64,
    /// Median cost of one `/proc/self/status` read and parse, ns.
    pub status_ns: u64,
    /// Median cost of one `/proc/self/io` read and parse, ns.
    pub io_ns: u64,
    /// Median cost of one 64-byte allocation and its free through the
    /// counting allocator, ns.
    pub alloc_pair_ns: u64,
    /// Median elapsed time of an empty interval with every probe, ns: the
    /// probe cost a task's elapsed time contains.
    pub empty_interval_ns: u64,
    /// Median cost of a whole start-and-end probe pair, ns (time between
    /// tasks, outside their elapsed time).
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
}

fn median(mut v: Vec<u64>) -> u64 {
    v.sort_unstable();
    v[v.len() / 2]
}

fn median_i(mut v: Vec<i64>) -> i64 {
    v.sort_unstable();
    v[v.len() / 2]
}

fn time(mut f: impl FnMut()) -> u64 {
    let mut v = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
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
        let rusage_ns = time(|| {
            black_box(rusage::read().ok());
        });
        let status_ns = time(|| {
            black_box(procfs::memory().ok());
        });
        let io_ns = time(|| {
            black_box(procfs::io().ok());
        });
        let alloc_pair_ns = time(|| {
            black_box(vec![0u8; 64]);
        });
        let mut empty = Vec::with_capacity(ROUNDS);
        let mut whole = Vec::with_capacity(ROUNDS);
        let (mut cpu, mut allocs, mut bytes, mut rchar, mut syscr) = (
            Vec::with_capacity(ROUNDS),
            Vec::with_capacity(ROUNDS),
            Vec::with_capacity(ROUNDS),
            Vec::with_capacity(ROUNDS),
            Vec::with_capacity(ROUNDS),
        );
        for _ in 0..ROUNDS {
            let w0 = mono_ns();
            let s = probes.start();
            let t0 = s.t0;
            let (t1, r) = probes.end(s);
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
            empty_interval_ns: median(empty),
            probe_pair_ns: median(whole),
            residual_cpu_us: if cpu.is_empty() { 0 } else { median_i(cpu) },
            residual_allocs: or0(allocs),
            residual_alloc_bytes: or0(bytes),
            residual_rchar: or0(rchar),
            residual_syscr: or0(syscr),
        }
    }

    /// Whether a run of `elapsed_ns` is shorter than [`BATCH_FACTOR`] empty
    /// intervals and should be batched as `{ X > : N`.
    #[must_use]
    pub fn needs_batching(&self, elapsed_ns: u64) -> bool {
        elapsed_ns < BATCH_FACTOR.saturating_mul(self.empty_interval_ns.max(1))
    }

    /// The calibration as printed at the start of a run.
    #[must_use]
    pub fn text(&self) -> String {
        format!(
            "------------> probe calibration ({ROUNDS} rounds, medians)\n\
             timer pair: {} ns; timer resolution: {} ns\n\
             getrusage: {} ns; /proc/self/status: {} ns; /proc/self/io: {} ns\n\
             allocation + free (64 B, counting allocator): {} ns\n\
             probe pair (start + end, between tasks): {} ns\n\
             empty interval (inside every elapsed time): {} ns; tasks shorter than {} ns are \
             flagged to be batched as {{ X > : N\n\
             residual per interval: CPU {} µs, {} allocations ({} B), rchar {} B, syscr {}",
            self.timer_pair_ns,
            self.timer_resolution_ns,
            self.rusage_ns,
            self.status_ns,
            self.io_ns,
            self.alloc_pair_ns,
            self.probe_pair_ns,
            self.empty_interval_ns,
            BATCH_FACTOR * self.empty_interval_ns,
            self.residual_cpu_us,
            self.residual_allocs,
            self.residual_alloc_bytes,
            self.residual_rchar,
            self.residual_syscr,
        )
    }

    /// The calibration as JSON for the results file.
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "rounds": ROUNDS,
            "timer_pair_ns": self.timer_pair_ns,
            "timer_resolution_ns": self.timer_resolution_ns,
            "getrusage_ns": self.rusage_ns,
            "proc_status_ns": self.status_ns,
            "proc_io_ns": self.io_ns,
            "alloc_pair_ns": self.alloc_pair_ns,
            "probe_pair_ns": self.probe_pair_ns,
            "empty_interval_ns": self.empty_interval_ns,
            "batch_below_ns": BATCH_FACTOR * self.empty_interval_ns,
            "residual": {
                "cpu_us": self.residual_cpu_us,
                "allocs": self.residual_allocs,
                "alloc_bytes": self.residual_alloc_bytes,
                "rchar": self.residual_rchar,
                "syscr": self.residual_syscr,
            },
        })
    }
}
