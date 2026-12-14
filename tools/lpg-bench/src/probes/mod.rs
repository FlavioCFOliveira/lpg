//! The measurement probes of a task run (TS-30 Benchmark framework,
//! Measurement model; rmp #115).
//!
//! Every figure is process-wide (DECISION 1571 on rmp #113). A probe whose
//! source cannot give a figure yields `Err(reason)`, which reports print as
//! unavailable with that reason (Reporting honesty, rule 3).
//!
//! **Order.** Probe reads sit outside the measured interval where the
//! source allows. At the start: thread CPU (optional), `/proc/self/status`,
//! lpg metrics, `Storage` counters, hardware counters, `getrusage`,
//! `/proc/self/io`, the allocator window, then the clock. At the end the
//! reverse. What remains inside — the two clock reads, the allocator
//! window, and the parts of the `getrusage` and `/proc/self/io` reads that
//! fall between their own sampling points — is the residual overhead the
//! calibration measures on an empty interval ([`calibrate`]).

pub mod alloc;
pub mod calibrate;
pub mod hw;
pub mod metrics;
pub mod procfs;
pub mod rusage;
pub mod storage;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use self::alloc::{AllocDelta, AllocStart};
use self::hw::{HwCounters, HwDelta, HwValue};
use self::metrics::{MetricDelta, MetricsAggregator, MetricsSnapshot};
use self::procfs::{Io, Memory, ThreadCpu};
use self::rusage::Rusage;
use self::storage::{StorageCounters, StorageCounts};

/// A figure, or the exact reason its source cannot give it.
pub type Measure<T> = Result<T, String>;

/// `CLOCK_MONOTONIC` in nanoseconds: the clock of elapsed times and of the
/// task marks a profile is attributed with (std's `Instant` reads the same
/// clock on Linux, by its documentation).
#[must_use]
pub fn mono_ns() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    #[allow(clippy::cast_sign_loss)]
    let ns = t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64;
    ns
}

/// The resources of one task run, or their sum over aggregated runs.
#[derive(Debug, Clone, PartialEq)]
pub struct Resources {
    /// `getrusage` change.
    pub cpu: Measure<Rusage>,
    /// Heap change.
    pub alloc: Measure<AllocDelta>,
    /// `VmRSS` at the end and the peak resident set size of the run
    /// ([`procfs::peak_close`]), summed over aggregated runs.
    pub memory: Measure<Memory>,
    /// `/proc/self/io` change.
    pub io: Measure<Io>,
    /// Counting `Storage` change.
    pub storage: Measure<StorageCounts>,
    /// Bytes of the work directory at the end (summed over aggregated
    /// runs).
    pub space: Measure<u64>,
    /// lpg metric changes.
    pub metrics: BTreeMap<String, MetricDelta>,
    /// Hardware counter changes.
    pub hw: Measure<HwDelta>,
    /// CPU ticks per thread name (user, system); empty unless
    /// `probe.threads` is on.
    pub threads: Vec<(String, u64, u64)>,
}

impl Default for Resources {
    fn default() -> Resources {
        fn none<T>() -> Measure<T> {
            Err("not measured".to_owned())
        }
        Resources {
            cpu: none(),
            alloc: none(),
            memory: none(),
            io: none(),
            storage: none(),
            space: none(),
            metrics: BTreeMap::new(),
            hw: none(),
            threads: Vec::new(),
        }
    }
}

fn add_measure<T: Clone>(a: &mut Measure<T>, b: &Measure<T>, f: impl FnOnce(&mut T, &T)) {
    match (a.as_mut(), b) {
        (Ok(x), Ok(y)) => f(x, y),
        (Ok(_), Err(e)) => *a = Err(e.clone()),
        (Err(_), _) => {}
    }
}

impl Resources {
    /// Adds `o` (Lucene `TaskStats.add`): changes add up; end gauges add up
    /// too, to be averaged per run. A figure unavailable in either side is
    /// unavailable in the sum.
    pub fn add(&mut self, o: &Resources) {
        add_measure(&mut self.cpu, &o.cpu, Rusage::add);
        add_measure(&mut self.alloc, &o.alloc, AllocDelta::add);
        add_measure(&mut self.memory, &o.memory, |a, b| {
            a.rss_kib += b.rss_kib;
            a.hwm_kib += b.hwm_kib;
        });
        add_measure(&mut self.io, &o.io, Io::add);
        add_measure(&mut self.storage, &o.storage, StorageCounts::add);
        add_measure(&mut self.space, &o.space, |a, b| *a += b);
        for (k, v) in &o.metrics {
            match self.metrics.get_mut(k) {
                Some(m) => m.add(v),
                None => {
                    self.metrics.insert(k.clone(), v.clone());
                }
            }
        }
        add_measure(&mut self.hw, &o.hw, HwDelta::add);
        for (n, u, s) in &o.threads {
            match self.threads.iter_mut().find(|t| &t.0 == n) {
                Some(t) => {
                    t.1 += u;
                    t.2 += s;
                }
                None => self.threads.push((n.clone(), *u, *s)),
            }
        }
    }
}

/// `f(after, before)` when both readings exist, else the first reason.
fn diff<T, U>(before: &Measure<T>, after: Measure<T>, f: impl FnOnce(&T, &T) -> U) -> Measure<U> {
    match (before, after) {
        (Ok(b), Ok(a)) => Ok(f(&a, b)),
        (Err(e), _) => Err(e.clone()),
        (_, Err(e)) => Err(e),
    }
}

/// The probes of a run.
pub struct Probes {
    storage: Arc<StorageCounters>,
    metrics: Arc<MetricsAggregator>,
    hw: Mutex<Measure<HwCounters>>,
    work_dir: Option<PathBuf>,
    threads: bool,
}

/// The probe readings at the start of an interval.
pub struct Start {
    threads: Option<Measure<Vec<ThreadCpu>>>,
    metrics: MetricsSnapshot,
    storage: StorageCounts,
    hw: Measure<[HwValue; 5]>,
    cpu: Measure<Rusage>,
    io: Measure<Io>,
    alloc: AllocStart,
    peak: procfs::PeakWindow,
    /// `CLOCK_MONOTONIC` at the start, ns.
    pub t0: u64,
}

impl Probes {
    /// The probes. `hw` is the result of opening the hardware counters
    /// (done before any thread is created), or why they are not open.
    #[must_use]
    pub fn new(hw: Measure<HwCounters>, work_dir: Option<PathBuf>, threads: bool) -> Probes {
        Probes {
            storage: Arc::new(StorageCounters::default()),
            metrics: Arc::new(MetricsAggregator::default()),
            hw: Mutex::new(hw),
            work_dir,
            threads,
        }
    }

    /// The counters every database storage of the run counts into.
    #[must_use]
    pub fn storage_counters(&self) -> Arc<StorageCounters> {
        Arc::clone(&self.storage)
    }

    /// The metrics sink of the run's databases.
    #[must_use]
    pub fn metrics(&self) -> Arc<MetricsAggregator> {
        Arc::clone(&self.metrics)
    }

    /// Whether the hardware counters are open, or why not.
    pub fn hw_status(&self) -> Measure<()> {
        self.hw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|_| ())
            .map_err(Clone::clone)
    }

    fn read_hw(&self) -> Measure<[HwValue; 5]> {
        match self
            .hw
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            Ok(c) => c.read(),
            Err(e) => Err(e.clone()),
        }
    }

    /// Opens an interval (module documentation, Order).
    #[must_use]
    pub fn start(&self) -> Start {
        let threads = self.threads.then(procfs::threads);
        let peak = procfs::peak_open();
        let metrics = self.metrics.snapshot(true);
        let storage = self.storage.snapshot();
        let hw = self.read_hw();
        let cpu = rusage::read();
        let io = procfs::io();
        let alloc = alloc::start();
        let t0 = mono_ns();
        Start {
            threads,
            metrics,
            storage,
            hw,
            cpu,
            io,
            alloc,
            peak,
            t0,
        }
    }

    /// Closes an interval: the end time (`CLOCK_MONOTONIC`, ns) and the
    /// resources.
    #[must_use]
    pub fn end(&self, s: Start) -> (u64, Resources) {
        self.end_with(s, || {})
    }

    /// [`Probes::end`], running `before_metrics` after every other probe
    /// is read and before the metrics snapshot: outside the elapsed time,
    /// the CPU, allocation, I/O and storage figures. The executor publishes
    /// the buffer pool's counters there (rmp #192).
    #[must_use]
    pub fn end_with(&self, s: Start, before_metrics: impl FnOnce()) -> (u64, Resources) {
        let t1 = mono_ns();
        let alloc = alloc::end(s.alloc);
        let io = procfs::io();
        let cpu = rusage::read();
        let hw = self.read_hw();
        let storage = self.storage.snapshot();
        before_metrics();
        let metrics = self.metrics.snapshot(true);
        let memory = procfs::peak_close(s.peak);
        let threads = match (s.threads, self.threads.then(procfs::threads)) {
            (Some(Ok(b)), Some(Ok(a))) => procfs::thread_delta(&b, &a),
            _ => Vec::new(),
        };
        let space = match &self.work_dir {
            Some(d) => storage::space(d).map_err(|e| format!("size of {}: {e}", d.display())),
            None => Err("no work directory (LPG_BENCH_WORK_DIR) in this run".to_owned()),
        };
        let res = Resources {
            cpu: diff(&s.cpu, cpu, |a, b| a.since(b)),
            alloc,
            memory,
            io: diff(&s.io, io, |a, b| a.since(b)),
            storage: Ok(storage.since(&s.storage)),
            space,
            metrics: metrics.since(&s.metrics),
            hw: diff(&s.hw, hw, |a, b| hw::delta(b, a)),
            threads,
        };
        (t1, res)
    }
}
